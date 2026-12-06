use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use crate::config::{PipeflowConfig, VirtualBusConfig};
use crate::error::{CoreError, CoreResult};
use crate::graph::{AudioGraph, AudioNode, NodeId, ObjectSerial};
use crate::matcher::{
    node_matches, resolve_physical_sink, resolve_playback_streams, resolve_sink,
    resolve_sink_fallback, resolve_source_fallback,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum GraphAction {
    SetDefaultSink {
        node_name: String,
    },
    SetDefaultSource {
        node_name: String,
    },
    SetNodeVolume {
        node_id: NodeId,
        node_name: String,
        volume_cubic: f32,
    },
    SetNodeMute {
        node_id: NodeId,
        node_name: String,
        muted: bool,
    },
    RouteStream {
        stream_id: NodeId,
        stream_name: String,
        target_sink_id: Option<NodeId>,
        target_sink_name: String,
        target_sink_serial: Option<ObjectSerial>,
    },
    EnsureVirtualBus {
        name: String,
        description: String,
        target_sink_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        volume_cubic: Option<f32>,
    },
    ConnectVirtualBus {
        bus_node_name: String,
        target_sink_name: String,
    },
    RemoveVirtualBus {
        name: String,
        node_id: NodeId,
    },
    SetClockQuantum {
        quantum: u32,
    },
    SetClockRate {
        rate: u32,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ActionPlan {
    pub actions: Vec<GraphAction>,
    pub warnings: Vec<String>,
}

impl ActionPlan {
    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }
}

pub struct ProfilePlanner;

impl ProfilePlanner {
    /// Compute the exact deterministic list of PipeWire graph mutations needed
    /// to transition `graph` into `profile_key` (including virtual bus re-targeting
    /// and active stream routing rules).
    pub fn plan_profile(
        graph: &AudioGraph,
        config: &PipeflowConfig,
        profile_key: &str,
    ) -> CoreResult<ActionPlan> {
        let profile = config
            .profiles
            .get(profile_key)
            .ok_or_else(|| CoreError::ProfileNotFound(profile_key.to_string()))?;

        let mut plan = ActionPlan::default();

        // 1. Default sink (ordered fallback chain)
        let effective_sink_name = if !profile.default_sink.is_empty() {
            if let Some(sink) = resolve_sink_fallback(graph, &profile.default_sink) {
                if !graph.is_default_sink(sink) {
                    plan.actions.push(GraphAction::SetDefaultSink {
                        node_name: sink.name.clone(),
                    });
                }
                if let Some(vol) = profile.sink_volume
                    && (sink.volume - vol).abs() > 0.005
                {
                    plan.actions.push(GraphAction::SetNodeVolume {
                        node_id: sink.id,
                        node_name: sink.name.clone(),
                        volume_cubic: vol,
                    });
                }
                if let Some(muted) = profile.sink_mute
                    && sink.muted != muted
                {
                    plan.actions.push(GraphAction::SetNodeMute {
                        node_id: sink.id,
                        node_name: sink.name.clone(),
                        muted,
                    });
                }
                Some(sink.name.clone())
            } else {
                plan.warnings.push(format!(
                    "Profile '{profile_key}': no available sink matched {:?}",
                    profile.default_sink
                ));
                graph.default_sink_name.clone()
            }
        } else {
            graph.default_sink_name.clone()
        };

        // 2. Default source (ordered fallback chain)
        if !profile.default_source.is_empty() {
            if let Some(source) = resolve_source_fallback(graph, &profile.default_source) {
                if !graph.is_default_source(source) {
                    plan.actions.push(GraphAction::SetDefaultSource {
                        node_name: source.name.clone(),
                    });
                }
                if let Some(vol) = profile.source_volume
                    && (source.volume - vol).abs() > 0.005
                {
                    plan.actions.push(GraphAction::SetNodeVolume {
                        node_id: source.id,
                        node_name: source.name.clone(),
                        volume_cubic: vol,
                    });
                }
                if let Some(muted) = profile.source_mute
                    && source.muted != muted
                {
                    plan.actions.push(GraphAction::SetNodeMute {
                        node_id: source.id,
                        node_name: source.name.clone(),
                        muted,
                    });
                }
            } else {
                plan.warnings.push(format!(
                    "Profile '{profile_key}': no available source matched {:?}",
                    profile.default_source
                ));
            }
        }

        // 3. PipeWire clock settings (e.g., low-latency quantum for DAW profiles)
        if let Some(quantum) = profile.clock_quantum
            && graph.clock.force_quantum != quantum
        {
            plan.actions.push(GraphAction::SetClockQuantum { quantum });
        }
        if let Some(rate) = profile.clock_rate
            && graph.clock.force_rate != rate
        {
            plan.actions.push(GraphAction::SetClockRate { rate });
        }

        // 4. Reconcile virtual buses so `@default` buses follow the new profile sink
        Self::append_bus_reconciliation(
            graph,
            &config.virtual_buses,
            effective_sink_name.as_deref(),
            &mut plan,
        );

        // 5. Per-app mutes, unmutes, and volumes
        for pattern in &profile.mute_apps {
            for stream in resolve_playback_streams(graph, pattern) {
                if !stream.muted {
                    plan.actions.push(GraphAction::SetNodeMute {
                        node_id: stream.id,
                        node_name: stream.display_name().to_string(),
                        muted: true,
                    });
                }
            }
        }
        for pattern in &profile.unmute_apps {
            for stream in resolve_playback_streams(graph, pattern) {
                if stream.muted {
                    plan.actions.push(GraphAction::SetNodeMute {
                        node_id: stream.id,
                        node_name: stream.display_name().to_string(),
                        muted: false,
                    });
                }
            }
        }
        for (pattern, &vol) in &profile.app_volumes {
            for stream in resolve_playback_streams(graph, pattern) {
                if (stream.volume - vol).abs() > 0.005 {
                    plan.actions.push(GraphAction::SetNodeVolume {
                        node_id: stream.id,
                        node_name: stream.display_name().to_string(),
                        volume_cubic: vol,
                    });
                }
            }
        }

        // 6. Routing: profile-specific overrides first, then persistent global routing rules
        let mut routed_stream_ids = BTreeSet::new();
        for (pattern, target_spec) in &profile.app_routes {
            Self::plan_route_for_pattern(
                graph,
                config,
                pattern,
                target_spec,
                effective_sink_name.as_deref(),
                &mut routed_stream_ids,
                &mut plan,
            );
        }

        for rule in config.routing_rules.iter().filter(|r| r.enabled) {
            Self::plan_route_for_pattern(
                graph,
                config,
                &rule.app,
                &rule.target,
                effective_sink_name.as_deref(),
                &mut routed_stream_ids,
                &mut plan,
            );
        }

        Ok(plan)
    }

    /// Reconcile configured virtual buses and apply all enabled persistent routing rules.
    pub fn plan_routing_rules(graph: &AudioGraph, config: &PipeflowConfig) -> ActionPlan {
        let mut plan = ActionPlan::default();
        let default_sink_name = graph.default_sink_name.as_deref();

        Self::append_bus_reconciliation(graph, &config.virtual_buses, default_sink_name, &mut plan);

        let mut routed_stream_ids = BTreeSet::new();
        for rule in config.routing_rules.iter().filter(|r| r.enabled) {
            Self::plan_route_for_pattern(
                graph,
                config,
                &rule.app,
                &rule.target,
                default_sink_name,
                &mut routed_stream_ids,
                &mut plan,
            );
        }

        plan
    }

    /// Reconcile only virtual buses (ensure missing ones exist and target links match).
    pub fn plan_bus_sync(graph: &AudioGraph, config: &PipeflowConfig) -> ActionPlan {
        let mut plan = ActionPlan::default();
        Self::append_bus_reconciliation(
            graph,
            &config.virtual_buses,
            graph.default_sink_name.as_deref(),
            &mut plan,
        );
        plan
    }

    fn append_bus_reconciliation(
        graph: &AudioGraph,
        buses: &[VirtualBusConfig],
        preferred_default_sink: Option<&str>,
        plan: &mut ActionPlan,
    ) {
        for bus_cfg in buses {
            let Some(target_sink) =
                resolve_physical_sink(graph, &bus_cfg.target_sink, preferred_default_sink)
            else {
                plan.warnings.push(format!(
                    "Virtual bus '{}': no physical sink matched '{}'",
                    bus_cfg.name, bus_cfg.target_sink
                ));
                continue;
            };

            if let Some(existing) = graph.bus_by_name(&bus_cfg.name) {
                let current_target = graph.virtual_bus_target(existing.id);
                if current_target.map(|n| n.name.as_str()) != Some(target_sink.name.as_str()) {
                    plan.actions.push(GraphAction::ConnectVirtualBus {
                        bus_node_name: existing.name.clone(),
                        target_sink_name: target_sink.name.clone(),
                    });
                }
                if let Some(vol) = bus_cfg.volume
                    && (existing.volume - vol).abs() > 0.005
                {
                    plan.actions.push(GraphAction::SetNodeVolume {
                        node_id: existing.id,
                        node_name: existing.name.clone(),
                        volume_cubic: vol,
                    });
                }
            } else {
                plan.actions.push(GraphAction::EnsureVirtualBus {
                    name: bus_cfg.name.clone(),
                    description: bus_cfg.description.clone(),
                    target_sink_name: target_sink.name.clone(),
                    volume_cubic: bus_cfg.volume,
                });
            }
        }
    }

    fn plan_route_for_pattern(
        graph: &AudioGraph,
        config: &PipeflowConfig,
        app_pattern: &str,
        target_spec: &str,
        effective_default_sink: Option<&str>,
        routed_stream_ids: &mut BTreeSet<NodeId>,
        plan: &mut ActionPlan,
    ) {
        let matching_streams: Vec<&AudioNode> = graph
            .playback_streams()
            .into_iter()
            .filter(|s| !routed_stream_ids.contains(&s.id) && node_matches(s, app_pattern))
            .collect();

        if matching_streams.is_empty() {
            return;
        }

        // Target can be an existing sink/bus OR a virtual bus scheduled for creation in this plan.
        let resolved_target: Option<(Option<NodeId>, String, Option<ObjectSerial>)> =
            if target_spec.eq_ignore_ascii_case("@default") {
                effective_default_sink
                    .and_then(|name| graph.node_by_name(name))
                    .or_else(|| graph.default_sink())
                    .map(|n| (Some(n.id), n.name.clone(), Some(n.serial)))
            } else if let Some(sink) = resolve_sink(graph, target_spec) {
                Some((Some(sink.id), sink.name.clone(), Some(sink.serial)))
            } else if let Some(bus_slug) = target_spec.strip_prefix("bus:") {
                config
                    .virtual_buses
                    .iter()
                    .find(|b| b.name == bus_slug)
                    .map(|b| (None, AudioNode::node_name_for_bus(&b.name), None))
            } else {
                None
            };

        let Some((target_id, target_name, target_serial)) = resolved_target else {
            plan.warnings.push(format!(
                "Routing rule '{app_pattern}' -> '{target_spec}': target sink not found"
            ));
            return;
        };

        for stream in matching_streams {
            routed_stream_ids.insert(stream.id);
            let already_there = graph
                .stream_output_sink(stream.id)
                .is_some_and(|current| current.name == target_name);
            if !already_there {
                plan.actions.push(GraphAction::RouteStream {
                    stream_id: stream.id,
                    stream_name: stream.display_name().to_string(),
                    target_sink_id: target_id,
                    target_sink_name: target_name.clone(),
                    target_sink_serial: target_serial,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{AudioBackend, MockAudioBackend};
    use crate::config::{AudioProfile, PipeflowConfig, RoutingRule, VirtualBusConfig};
    use std::collections::BTreeMap;

    #[test]
    fn profile_apply_switches_sink_quantum_mutes_and_retargets_buses() {
        let mut backend = MockAudioBackend::demo_fixture();
        let config = PipeflowConfig::starter_from_graph(backend.graph());

        let plan = ProfilePlanner::plan_profile(backend.graph(), &config, "studio").unwrap();
        assert!(plan.warnings.is_empty(), "warnings: {:?}", plan.warnings);
        assert!(
            plan.actions
                .iter()
                .any(|a| matches!(a, GraphAction::SetClockQuantum { quantum: 128 }))
        );
        assert!(plan.actions.iter().any(
            |a| matches!(a, GraphAction::SetDefaultSink { node_name } if node_name.contains("usb"))
        ));

        backend.apply_plan(&plan).unwrap();

        // Applying the same profile again should be completely idempotent!
        let second_plan = ProfilePlanner::plan_profile(backend.graph(), &config, "studio").unwrap();
        assert!(
            second_plan.is_empty(),
            "expected idempotent plan, got: {:?}",
            second_plan.actions
        );

        // Verify Discord was muted and clock quantum updated
        let discord = backend
            .graph()
            .playback_streams()
            .into_iter()
            .find(|s| s.display_name() == "Discord")
            .unwrap();
        assert!(discord.muted);
        assert_eq!(backend.graph().clock.effective_quantum(), 128);
    }

    #[test]
    fn fallback_sink_used_when_primary_disconnected() {
        let mut backend = MockAudioBackend::demo_fixture();
        // Disconnect the Bluetooth headset
        let bt_id = backend
            .graph()
            .physical_sinks()
            .into_iter()
            .find(|n| n.name.starts_with("bluez_"))
            .unwrap()
            .id;
        backend.remove_node(bt_id);

        let mut profiles = BTreeMap::new();
        profiles.insert(
            "desk".to_string(),
            AudioProfile {
                label: "Desk".to_string(),
                default_sink: vec![
                    "bluez_output.30_53_*".to_string(),
                    "alsa_output.pci-*hdmi*".to_string(),
                ],
                ..Default::default()
            },
        );
        let config = PipeflowConfig {
            profiles,
            ..Default::default()
        };

        let plan = ProfilePlanner::plan_profile(backend.graph(), &config, "desk").unwrap();
        backend.apply_plan(&plan).unwrap();
        assert!(
            backend
                .graph()
                .default_sink()
                .unwrap()
                .name
                .contains("hdmi")
        );
    }

    #[test]
    fn routing_rules_create_missing_bus_and_route_matching_streams() {
        let mut backend = MockAudioBackend::demo_fixture();
        // Remove existing virtual buses to test creation from scratch
        let bus_ids: Vec<NodeId> = backend
            .graph()
            .virtual_buses()
            .iter()
            .map(|b| b.id)
            .collect();
        for id in bus_ids {
            backend.remove_node(id);
        }

        let config = PipeflowConfig {
            virtual_buses: vec![VirtualBusConfig {
                name: "game".to_string(),
                description: "PipeFlow: Game".to_string(),
                target_sink: "@default".to_string(),
                volume: Some(0.9),
            }],
            routing_rules: vec![RoutingRule {
                app: "Spotify".to_string(),
                target: "bus:game".to_string(),
                enabled: true,
            }],
            ..Default::default()
        };

        let plan = ProfilePlanner::plan_routing_rules(backend.graph(), &config);
        assert!(plan.actions.iter().any(|a| matches!(
            a,
            GraphAction::EnsureVirtualBus {
                name,
                volume_cubic: Some(vol),
                ..
            } if name == "game" && (*vol - 0.9).abs() < 1e-5
        )));
        assert!(plan.actions.iter().any(|a| matches!(
            a,
            GraphAction::RouteStream { stream_name, target_sink_name, .. }
            if stream_name == "Spotify" && target_sink_name == "pipeflow.bus.game"
        )));

        backend.apply_plan(&plan).unwrap();

        let game_bus = backend.graph().bus_by_name("game").unwrap();
        assert!((game_bus.volume - 0.9).abs() < 1e-4);

        let spotify = backend
            .graph()
            .playback_streams()
            .into_iter()
            .find(|s| s.display_name() == "Spotify")
            .unwrap();
        let target = backend.graph().stream_output_sink(spotify.id).unwrap();
        assert_eq!(target.name, "pipeflow.bus.game");

        // Second reconciliation should be completely idempotent (no deferred volume fixup).
        let second_plan = ProfilePlanner::plan_routing_rules(backend.graph(), &config);
        assert!(
            second_plan.is_empty(),
            "expected idempotent plan after initial bus creation, got: {:?}",
            second_plan.actions
        );
    }

    #[test]
    fn initial_virtual_bus_creation_applies_configured_volume() {
        let mut backend = MockAudioBackend::demo_fixture();
        let bus_ids: Vec<NodeId> = backend
            .graph()
            .virtual_buses()
            .iter()
            .map(|b| b.id)
            .collect();
        for id in bus_ids {
            backend.remove_node(id);
        }

        let config = PipeflowConfig {
            virtual_buses: vec![
                VirtualBusConfig {
                    name: "media".to_string(),
                    description: "PipeFlow: Media".to_string(),
                    target_sink: "@default".to_string(),
                    volume: Some(0.65),
                },
                VirtualBusConfig {
                    name: "comms".to_string(),
                    description: "PipeFlow: Comms".to_string(),
                    target_sink: "@default".to_string(),
                    volume: None,
                },
            ],
            ..Default::default()
        };

        let plan = ProfilePlanner::plan_bus_sync(backend.graph(), &config);
        backend.apply_plan(&plan).unwrap();

        let media = backend.graph().bus_by_name("media").unwrap();
        assert!((media.volume - 0.65).abs() < 1e-4);

        let comms = backend.graph().bus_by_name("comms").unwrap();
        assert!((comms.volume - 1.0).abs() < 1e-4);

        let followup = ProfilePlanner::plan_bus_sync(backend.graph(), &config);
        assert!(followup.is_empty());
    }
}
