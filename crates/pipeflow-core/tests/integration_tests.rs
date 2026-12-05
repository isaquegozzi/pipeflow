use pipeflow_core::{
    AudioBackend, GraphAction, MockAudioBackend, PipeflowConfig, ProfilePlanner, RoutingRule,
    VirtualBusConfig,
};

#[test]
fn end_to_end_studio_call_monitor_workflow() {
    let mut backend = MockAudioBackend::demo_fixture();
    let config = PipeflowConfig::starter_from_graph(backend.graph());

    // 1. Switch to Studio / REAPER: selects USB interface, drops quantum to 128, mutes Discord,
    //    and re-targets `@default` virtual buses to the USB interface.
    let studio_plan = ProfilePlanner::plan_profile(backend.graph(), &config, "studio").unwrap();
    let report = backend.apply_plan(&studio_plan).unwrap();
    assert!(report.applied > 0);
    assert!(report.warnings.is_empty());
    assert_eq!(backend.graph().clock.effective_quantum(), 128);
    assert!(backend.graph().clock.latency_ms() < 3.0);

    let music_bus = backend.graph().bus_by_name("music").unwrap();
    let music_target = backend.graph().virtual_bus_target(music_bus.id).unwrap();
    assert_eq!(music_target.description, "Focusrite Scarlett 2i2");

    // 2. Switch to Call: returns to Bluetooth headset, resets force-quantum to 0 (auto),
    //    mutes Spotify, unmutes Discord, and moves virtual buses to WH-CH520.
    let call_plan = ProfilePlanner::plan_profile(backend.graph(), &config, "call").unwrap();
    backend.apply_plan(&call_plan).unwrap();
    assert_eq!(backend.graph().clock.force_quantum, 0);
    assert_eq!(
        backend.graph().default_sink().unwrap().description,
        "WH-CH520"
    );

    let spotify = backend
        .graph()
        .playback_streams()
        .into_iter()
        .find(|s| s.display_name() == "Spotify")
        .unwrap();
    assert!(spotify.muted);

    let discord = backend
        .graph()
        .playback_streams()
        .into_iter()
        .find(|s| s.display_name() == "Discord")
        .unwrap();
    assert!(!discord.muted);

    // 3. New stream appears (simulating daemon reactivity when an app starts)
    let webrtc_id = backend.add_stream("WebRTC VoiceEngine", "webrtc-call");
    let rule_plan = ProfilePlanner::plan_routing_rules(backend.graph(), &config);
    assert!(rule_plan.actions.iter().any(|a| matches!(
        a,
        GraphAction::RouteStream { stream_id, target_sink_name, .. }
        if *stream_id == webrtc_id && target_sink_name == "pipeflow.bus.voice"
    )));
    backend.apply_plan(&rule_plan).unwrap();

    let webrtc_target = backend.graph().stream_output_sink(webrtc_id).unwrap();
    assert_eq!(webrtc_target.name, "pipeflow.bus.voice");
}

#[test]
fn snapshot_save_reload_and_reapply() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("profiles.toml");

    let mut backend = MockAudioBackend::demo_fixture();
    // Manually configure an HDMI setup
    backend
        .apply_action(&GraphAction::SetDefaultSink {
            node_name: "alsa_output.pci-0000_01_00.1.hdmi-stereo".to_string(),
        })
        .unwrap();
    backend
        .apply_action(&GraphAction::SetClockQuantum { quantum: 256 })
        .unwrap();

    let snap = PipeflowConfig::snapshot_profile_from_graph(
        "My Mix",
        Some("sliders".to_string()),
        backend.graph(),
    );
    let mut cfg = PipeflowConfig::default();
    cfg.profiles.insert("my-mix".to_string(), snap);
    cfg.virtual_buses.push(VirtualBusConfig {
        name: "music".to_string(),
        description: "PipeFlow: Music".to_string(),
        target_sink: "@default".to_string(),
        volume: None,
    });
    cfg.routing_rules.push(RoutingRule {
        app: "Spotify".to_string(),
        target: "bus:music".to_string(),
        enabled: true,
    });
    cfg.save_to(&path).unwrap();

    // Start from a fresh graph with different default sink and apply saved profile
    let mut fresh = MockAudioBackend::demo_fixture();
    let loaded = PipeflowConfig::load_from(&path).unwrap();
    let plan = ProfilePlanner::plan_profile(fresh.graph(), &loaded, "my-mix").unwrap();
    fresh.apply_plan(&plan).unwrap();

    assert_eq!(
        fresh.graph().default_sink().unwrap().name,
        "alsa_output.pci-0000_01_00.1.hdmi-stereo"
    );
    assert_eq!(fresh.graph().clock.effective_quantum(), 256);
}
