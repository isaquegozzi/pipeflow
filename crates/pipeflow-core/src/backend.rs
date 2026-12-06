use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::error::{CoreError, CoreResult};
use crate::graph::{
    AudioGraph, AudioLink, AudioNode, AudioPort, ClockSettings, LinkId, MeterReading, NodeId,
    NodeKind, NodeState, ObjectSerial, PortId,
};
use crate::planner::{ActionPlan, GraphAction};
use crate::volume::cubic_to_linear;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ApplyReport {
    pub applied: usize,
    pub warnings: Vec<String>,
}

/// Abstract audio graph controller implemented by both the live PipeWire engine
/// (`pipeflow-pw`) and the in-memory `MockAudioBackend` used in CI tests and `--demo` mode.
pub trait AudioBackend {
    fn snapshot(&self) -> CoreResult<AudioGraph>;
    fn apply_action(&mut self, action: &GraphAction) -> CoreResult<()>;

    fn apply_plan(&mut self, plan: &ActionPlan) -> CoreResult<ApplyReport> {
        let mut applied = 0;
        for action in &plan.actions {
            self.apply_action(action)?;
            applied += 1;
        }
        Ok(ApplyReport {
            applied,
            warnings: plan.warnings.clone(),
        })
    }

    fn meters(&self) -> BTreeMap<NodeId, MeterReading> {
        BTreeMap::new()
    }
}

/// Deterministic in-memory PipeWire graph simulator for unit/integration tests and demo UI mode.
#[derive(Debug, Clone)]
pub struct MockAudioBackend {
    graph: AudioGraph,
    next_id: u32,
    next_serial: ObjectSerial,
    meters: BTreeMap<NodeId, MeterReading>,
    applied_actions: Vec<GraphAction>,
}

impl MockAudioBackend {
    pub fn new(graph: AudioGraph) -> Self {
        let max_node = graph.nodes.keys().copied().max().unwrap_or(100);
        let max_port = graph.ports.keys().copied().max().unwrap_or(200);
        let max_link = graph.links.keys().copied().max().unwrap_or(300);
        let max_serial = graph.nodes.values().map(|n| n.serial).max().unwrap_or(500);
        Self {
            graph,
            next_id: max_node.max(max_port).max(max_link) + 1,
            next_serial: max_serial + 1,
            meters: BTreeMap::new(),
            applied_actions: Vec::new(),
        }
    }

    /// Realistic Linux/Wayland studio + creator audio topology used in tests and `--demo` mode.
    pub fn demo_fixture() -> Self {
        let mut graph = AudioGraph {
            default_sink_name: Some("bluez_output.30_53_C1_D8_6B_1B.1".to_string()),
            default_source_name: Some("alsa_input.usb-Studio_Mic_Pro-00.analog-stereo".to_string()),
            clock: ClockSettings {
                rate: 48_000,
                quantum: 1024,
                min_quantum: 32,
                max_quantum: 2048,
                force_quantum: 0,
                force_rate: 0,
            },
            ..Default::default()
        };

        let mut backend = Self::new(graph.clone());
        let mut add_node = |id: NodeId,
                            serial: ObjectSerial,
                            kind: NodeKind,
                            state: NodeState,
                            name: &str,
                            description: &str,
                            app_name: Option<&str>,
                            volume_cubic: f32,
                            muted: bool| {
            let lin = cubic_to_linear(volume_cubic);
            let bus_name = if kind == NodeKind::VirtualSink {
                AudioNode::bus_slug_from_node_name(name)
            } else {
                None
            };
            graph.nodes.insert(
                id,
                AudioNode {
                    id,
                    serial,
                    kind,
                    state,
                    name: name.to_string(),
                    description: description.to_string(),
                    app_name: app_name.map(ToOwned::to_owned),
                    app_icon: None,
                    media_name: None,
                    device_id: None,
                    volume: volume_cubic,
                    channel_volumes_linear: vec![lin, lin],
                    channels: 2,
                    muted,
                    is_pipeflow_bus: kind == NodeKind::VirtualSink,
                    bus_name,
                    target_object: None,
                },
            );
        };

        // Physical sinks
        add_node(
            34,
            101,
            NodeKind::Sink,
            NodeState::Idle,
            "alsa_output.usb-Focusrite_Scarlett_2i2-00.analog-stereo",
            "Focusrite Scarlett 2i2",
            None,
            0.85,
            false,
        );
        add_node(
            61,
            102,
            NodeKind::Sink,
            NodeState::Idle,
            "alsa_output.pci-0000_01_00.1.hdmi-stereo",
            "HDMI Monitor [ED320QR]",
            None,
            0.45,
            false,
        );
        add_node(
            94,
            103,
            NodeKind::Sink,
            NodeState::Running,
            "bluez_output.30_53_C1_D8_6B_1B.1",
            "WH-CH520",
            None,
            0.81,
            false,
        );

        // Sources
        add_node(
            46,
            104,
            NodeKind::Source,
            NodeState::Running,
            "alsa_input.usb-Studio_Mic_Pro-00.analog-stereo",
            "Studio USB Microphone",
            None,
            0.96,
            false,
        );
        add_node(
            43,
            105,
            NodeKind::Source,
            NodeState::Suspended,
            "alsa_input.pci-0000_08_00.6.analog-stereo",
            "Built-in Analog Mic",
            None,
            0.80,
            false,
        );

        // Virtual buses
        add_node(
            120,
            201,
            NodeKind::VirtualSink,
            NodeState::Running,
            "pipeflow.bus.music",
            "PipeFlow: Music",
            None,
            0.85,
            false,
        );
        add_node(
            121,
            202,
            NodeKind::VirtualSink,
            NodeState::Running,
            "pipeflow.bus.voice",
            "PipeFlow: Voice",
            None,
            1.00,
            false,
        );

        // Active application streams
        add_node(
            86,
            301,
            NodeKind::PlaybackStream,
            NodeState::Running,
            "spotify",
            "Spotify",
            Some("Spotify"),
            0.90,
            false,
        );
        add_node(
            87,
            302,
            NodeKind::PlaybackStream,
            NodeState::Running,
            "discord-voice",
            "Discord Voice",
            Some("Discord"),
            1.00,
            false,
        );
        add_node(
            88,
            303,
            NodeKind::PlaybackStream,
            NodeState::Running,
            "reaper",
            "REAPER Master",
            Some("REAPER"),
            0.95,
            false,
        );
        add_node(
            89,
            304,
            NodeKind::PlaybackStream,
            NodeState::Idle,
            "firefox",
            "Firefox Audio",
            Some("Firefox"),
            0.75,
            false,
        );

        // Create links: Spotify -> bus:music -> WH-CH520; Discord -> bus:voice -> WH-CH520;
        // REAPER -> Scarlett; Firefox -> WH-CH520
        backend.graph = graph;
        backend.next_id = 400;
        backend.next_serial = 600;

        backend.link_nodes(120, 94);
        backend.link_nodes(121, 94);
        backend.link_nodes(86, 120);
        backend.link_nodes(87, 121);
        backend.link_nodes(88, 34);
        backend.link_nodes(89, 94);

        backend.advance_demo_meters(0.0);
        backend
    }

    pub fn graph(&self) -> &AudioGraph {
        &self.graph
    }

    pub fn graph_mut(&mut self) -> &mut AudioGraph {
        &mut self.graph
    }

    pub fn applied_actions(&self) -> &[GraphAction] {
        &self.applied_actions
    }

    pub fn remove_node(&mut self, node_id: NodeId) {
        self.graph.nodes.remove(&node_id);
        self.graph.ports.retain(|_, p| p.node_id != node_id);
        self.graph
            .links
            .retain(|_, l| l.output_node_id != node_id && l.input_node_id != node_id);
        self.meters.remove(&node_id);
    }

    pub fn add_stream(&mut self, app_name: &str, node_name: &str) -> NodeId {
        let id = self.alloc_id();
        let serial = self.alloc_serial();
        let lin = cubic_to_linear(1.0);
        self.graph.nodes.insert(
            id,
            AudioNode {
                id,
                serial,
                kind: NodeKind::PlaybackStream,
                state: NodeState::Running,
                name: node_name.to_string(),
                description: app_name.to_string(),
                app_name: Some(app_name.to_string()),
                app_icon: None,
                media_name: None,
                device_id: None,
                volume: 1.0,
                channel_volumes_linear: vec![lin, lin],
                channels: 2,
                muted: false,
                is_pipeflow_bus: false,
                bus_name: None,
                target_object: None,
            },
        );
        if let Some(def_id) = self.graph.default_sink().map(|n| n.id) {
            self.link_nodes(id, def_id);
        }
        id
    }

    /// Generate lively, volume-responsive synthetic stereo VU readings for `--demo` mode.
    pub fn advance_demo_meters(&mut self, t: f64) {
        let mut out = BTreeMap::new();
        for (&id, node) in &self.graph.nodes {
            if node.muted || matches!(node.state, NodeState::Suspended | NodeState::Error) {
                out.insert(id, MeterReading::default());
                continue;
            }
            let phase = (id as f64) * 1.37;
            let base = match node.kind {
                NodeKind::PlaybackStream if node.state == NodeState::Running => 0.58,
                NodeKind::VirtualSink => 0.50,
                NodeKind::Sink if self.graph.is_default_sink(node) => 0.64,
                NodeKind::Sink if node.state == NodeState::Running => 0.45,
                NodeKind::Source if self.graph.is_default_source(node) => 0.38,
                _ => 0.08,
            };
            let wave_l = ((t * 3.1 + phase).sin() * 0.5 + 0.5) as f32;
            let wave_r = ((t * 3.4 + phase + 0.6).sin() * 0.5 + 0.5) as f32;
            let transient = ((t * 7.3 + phase * 0.5).sin().abs().powf(3.0)) as f32 * 0.22;
            let gain = node.volume.clamp(0.0, 1.2);
            let peak_l = ((base * (0.55 + 0.45 * wave_l) + transient) * gain).clamp(0.0, 0.98);
            let peak_r =
                ((base * (0.55 + 0.45 * wave_r) + transient * 0.9) * gain).clamp(0.0, 0.98);
            out.insert(
                id,
                MeterReading {
                    peak_l,
                    peak_r,
                    rms_l: peak_l * 0.72,
                    rms_r: peak_r * 0.72,
                },
            );
        }
        self.meters = out;
    }

    fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn alloc_serial(&mut self) -> ObjectSerial {
        let s = self.next_serial;
        self.next_serial += 1;
        s
    }

    fn link_nodes(&mut self, output_node_id: NodeId, input_node_id: NodeId) {
        self.graph
            .links
            .retain(|_, l| l.output_node_id != output_node_id);

        for (idx, ch) in ["FL", "FR"].iter().enumerate() {
            let out_port: PortId = self.alloc_id();
            let in_port: PortId = self.alloc_id();
            let link_id: LinkId = self.alloc_id();
            self.graph.ports.insert(
                out_port,
                AudioPort {
                    id: out_port,
                    node_id: output_node_id,
                    name: format!("output_{ch}"),
                    channel: (*ch).to_string(),
                    is_input: false,
                    is_monitor: idx < 2,
                },
            );
            self.graph.ports.insert(
                in_port,
                AudioPort {
                    id: in_port,
                    node_id: input_node_id,
                    name: format!("input_{ch}"),
                    channel: (*ch).to_string(),
                    is_input: true,
                    is_monitor: false,
                },
            );
            self.graph.links.insert(
                link_id,
                AudioLink {
                    id: link_id,
                    output_node_id,
                    output_port_id: out_port,
                    input_node_id,
                    input_port_id: in_port,
                    active: true,
                },
            );
        }
    }
}

impl AudioBackend for MockAudioBackend {
    fn snapshot(&self) -> CoreResult<AudioGraph> {
        Ok(self.graph.clone())
    }

    fn apply_action(&mut self, action: &GraphAction) -> CoreResult<()> {
        self.applied_actions.push(action.clone());
        match action {
            GraphAction::SetDefaultSink { node_name } => {
                if self.graph.node_by_name(node_name).is_none() {
                    return Err(CoreError::NodeNotFound(node_name.clone()));
                }
                self.graph.default_sink_name = Some(node_name.clone());
            }
            GraphAction::SetDefaultSource { node_name } => {
                if self.graph.node_by_name(node_name).is_none() {
                    return Err(CoreError::NodeNotFound(node_name.clone()));
                }
                self.graph.default_source_name = Some(node_name.clone());
            }
            GraphAction::SetNodeVolume {
                node_id,
                volume_cubic,
                ..
            } => {
                let node = self
                    .graph
                    .nodes
                    .get_mut(node_id)
                    .ok_or_else(|| CoreError::NodeNotFound(node_id.to_string()))?;
                let linear = cubic_to_linear(*volume_cubic);
                let channels = node.channels.max(1);
                node.set_linear_volumes(vec![linear; channels]);
            }
            GraphAction::SetNodeMute { node_id, muted, .. } => {
                let node = self
                    .graph
                    .nodes
                    .get_mut(node_id)
                    .ok_or_else(|| CoreError::NodeNotFound(node_id.to_string()))?;
                node.muted = *muted;
            }
            GraphAction::RouteStream {
                stream_id,
                target_sink_name,
                ..
            } => {
                let target_id = self
                    .graph
                    .node_by_name(target_sink_name)
                    .ok_or_else(|| CoreError::NodeNotFound(target_sink_name.clone()))?
                    .id;
                let target_serial = self.graph.nodes[&target_id].serial;
                if let Some(stream) = self.graph.nodes.get_mut(stream_id) {
                    stream.target_object = Some(target_serial.to_string());
                } else {
                    return Err(CoreError::NodeNotFound(stream_id.to_string()));
                }
                self.link_nodes(*stream_id, target_id);
            }
            GraphAction::EnsureVirtualBus {
                name,
                description,
                target_sink_name,
                volume_cubic,
            } => {
                let full_name = AudioNode::node_name_for_bus(name);
                let bus_id = if let Some(existing) = self.graph.node_by_name(&full_name) {
                    existing.id
                } else {
                    let id = self.alloc_id();
                    let serial = self.alloc_serial();
                    let lin = cubic_to_linear(1.0);
                    self.graph.nodes.insert(
                        id,
                        AudioNode {
                            id,
                            serial,
                            kind: NodeKind::VirtualSink,
                            state: NodeState::Running,
                            name: full_name,
                            description: description.clone(),
                            app_name: None,
                            app_icon: None,
                            media_name: None,
                            device_id: None,
                            volume: 1.0,
                            channel_volumes_linear: vec![lin, lin],
                            channels: 2,
                            muted: false,
                            is_pipeflow_bus: true,
                            bus_name: Some(name.clone()),
                            target_object: None,
                        },
                    );
                    id
                };
                if let Some(vol) = volume_cubic
                    && let Some(node) = self.graph.nodes.get_mut(&bus_id)
                {
                    let linear = cubic_to_linear(*vol);
                    let channels = node.channels.max(1);
                    node.set_linear_volumes(vec![linear; channels]);
                }
                if let Some(target_id) = self.graph.node_by_name(target_sink_name).map(|n| n.id) {
                    self.link_nodes(bus_id, target_id);
                }
            }
            GraphAction::ConnectVirtualBus {
                bus_node_name,
                target_sink_name,
            } => {
                let bus_id = self
                    .graph
                    .node_by_name(bus_node_name)
                    .ok_or_else(|| CoreError::NodeNotFound(bus_node_name.clone()))?
                    .id;
                let target_id = self
                    .graph
                    .node_by_name(target_sink_name)
                    .ok_or_else(|| CoreError::NodeNotFound(target_sink_name.clone()))?
                    .id;
                self.link_nodes(bus_id, target_id);
            }
            GraphAction::RemoveVirtualBus { node_id, .. } => {
                self.remove_node(*node_id);
            }
            GraphAction::SetClockQuantum { quantum } => {
                self.graph.clock.force_quantum = *quantum;
            }
            GraphAction::SetClockRate { rate } => {
                self.graph.clock.force_rate = *rate;
            }
        }
        Ok(())
    }

    fn meters(&self) -> BTreeMap<NodeId, MeterReading> {
        self.meters.clone()
    }
}
