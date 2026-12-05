use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::volume::linear_to_cubic;

pub type NodeId = u32;
pub type PortId = u32;
pub type LinkId = u32;
pub type ObjectSerial = u64;

/// Node name prefix used for virtual sinks created and managed by pipeflow.
pub const VIRTUAL_BUS_PREFIX: &str = "pipeflow.bus.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    Sink,
    VirtualSink,
    Source,
    PlaybackStream,
    CaptureStream,
}

impl NodeKind {
    pub fn from_media_class(media_class: &str, is_pipeflow_bus: bool) -> Option<Self> {
        match media_class {
            "Audio/Sink" if is_pipeflow_bus => Some(Self::VirtualSink),
            "Audio/Sink" => Some(Self::Sink),
            "Audio/Source" | "Audio/Source/Virtual" => Some(Self::Source),
            "Stream/Output/Audio" => Some(Self::PlaybackStream),
            "Stream/Input/Audio" => Some(Self::CaptureStream),
            _ => None,
        }
    }

    pub fn is_sink_like(self) -> bool {
        matches!(self, Self::Sink | Self::VirtualSink)
    }

    pub fn is_stream(self) -> bool {
        matches!(self, Self::PlaybackStream | Self::CaptureStream)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeState {
    Creating,
    #[default]
    Suspended,
    Idle,
    Running,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioNode {
    pub id: NodeId,
    pub serial: ObjectSerial,
    pub kind: NodeKind,
    pub state: NodeState,
    pub name: String,
    pub description: String,
    pub app_name: Option<String>,
    pub app_icon: Option<String>,
    pub media_name: Option<String>,
    pub device_id: Option<u32>,
    /// Perceptual cubic volume (`0.0..=1.5`).
    pub volume: f32,
    /// Raw linear channel volumes reported by PipeWire.
    pub channel_volumes_linear: Vec<f32>,
    pub channels: usize,
    pub muted: bool,
    pub is_pipeflow_bus: bool,
    pub bus_name: Option<String>,
    /// Optional WirePlumber `target.object` / `target.node` metadata value.
    pub target_object: Option<String>,
}

impl AudioNode {
    /// Human-friendly display title for UI and CLI output.
    pub fn display_name(&self) -> &str {
        if self.kind.is_stream()
            && let Some(app) = self.app_name.as_deref().filter(|s| !s.is_empty())
        {
            return app;
        }
        if !self.description.is_empty() {
            &self.description
        } else {
            &self.name
        }
    }

    /// Update linear channel volumes and recompute the perceptual cubic average.
    pub fn set_linear_volumes(&mut self, volumes: Vec<f32>) {
        if !volumes.is_empty() {
            let avg_linear = volumes.iter().copied().sum::<f32>() / volumes.len() as f32;
            self.volume = linear_to_cubic(avg_linear);
            self.channels = volumes.len();
            self.channel_volumes_linear = volumes;
        }
    }

    pub fn bus_slug_from_node_name(node_name: &str) -> Option<String> {
        node_name
            .strip_prefix(VIRTUAL_BUS_PREFIX)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    }

    pub fn node_name_for_bus(bus_name: &str) -> String {
        format!("{VIRTUAL_BUS_PREFIX}{bus_name}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioPort {
    pub id: PortId,
    pub node_id: NodeId,
    pub name: String,
    pub channel: String,
    pub is_input: bool,
    pub is_monitor: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioLink {
    pub id: LinkId,
    pub output_node_id: NodeId,
    pub output_port_id: PortId,
    pub input_node_id: NodeId,
    pub input_port_id: PortId,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockSettings {
    pub rate: u32,
    pub quantum: u32,
    pub min_quantum: u32,
    pub max_quantum: u32,
    pub force_quantum: u32,
    pub force_rate: u32,
}

impl Default for ClockSettings {
    fn default() -> Self {
        Self {
            rate: 48_000,
            quantum: 1024,
            min_quantum: 32,
            max_quantum: 2048,
            force_quantum: 0,
            force_rate: 0,
        }
    }
}

impl ClockSettings {
    pub fn effective_quantum(&self) -> u32 {
        if self.force_quantum > 0 {
            self.force_quantum
        } else {
            self.quantum
        }
    }

    pub fn effective_rate(&self) -> u32 {
        if self.force_rate > 0 {
            self.force_rate
        } else {
            self.rate
        }
    }

    /// One-way buffer latency in milliseconds (`quantum / rate * 1000`).
    pub fn latency_ms(&self) -> f32 {
        let rate = self.effective_rate().max(1) as f32;
        (self.effective_quantum() as f32 / rate) * 1000.0
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct MeterReading {
    pub peak_l: f32,
    pub peak_r: f32,
    pub rms_l: f32,
    pub rms_r: f32,
}

impl MeterReading {
    pub fn mono_peak(&self) -> f32 {
        self.peak_l.max(self.peak_r)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioGraph {
    pub nodes: BTreeMap<NodeId, AudioNode>,
    pub ports: BTreeMap<PortId, AudioPort>,
    pub links: BTreeMap<LinkId, AudioLink>,
    pub default_sink_name: Option<String>,
    pub default_source_name: Option<String>,
    pub clock: ClockSettings,
}

impl AudioGraph {
    pub fn sinks(&self) -> Vec<&AudioNode> {
        self.nodes
            .values()
            .filter(|n| n.kind.is_sink_like())
            .collect()
    }

    pub fn physical_sinks(&self) -> Vec<&AudioNode> {
        self.nodes
            .values()
            .filter(|n| n.kind == NodeKind::Sink)
            .collect()
    }

    pub fn virtual_buses(&self) -> Vec<&AudioNode> {
        self.nodes
            .values()
            .filter(|n| n.kind == NodeKind::VirtualSink)
            .collect()
    }

    pub fn sources(&self) -> Vec<&AudioNode> {
        self.nodes
            .values()
            .filter(|n| n.kind == NodeKind::Source)
            .collect()
    }

    pub fn playback_streams(&self) -> Vec<&AudioNode> {
        self.nodes
            .values()
            .filter(|n| n.kind == NodeKind::PlaybackStream)
            .collect()
    }

    pub fn capture_streams(&self) -> Vec<&AudioNode> {
        self.nodes
            .values()
            .filter(|n| n.kind == NodeKind::CaptureStream)
            .collect()
    }

    pub fn default_sink(&self) -> Option<&AudioNode> {
        let name = self.default_sink_name.as_deref()?;
        self.node_by_name(name)
    }

    pub fn default_source(&self) -> Option<&AudioNode> {
        let name = self.default_source_name.as_deref()?;
        self.node_by_name(name)
    }

    pub fn node_by_name(&self, name: &str) -> Option<&AudioNode> {
        self.nodes.values().find(|n| n.name == name)
    }

    pub fn node_by_serial(&self, serial: ObjectSerial) -> Option<&AudioNode> {
        self.nodes.values().find(|n| n.serial == serial)
    }

    pub fn bus_by_name(&self, bus_name: &str) -> Option<&AudioNode> {
        let full = AudioNode::node_name_for_bus(bus_name);
        self.nodes.values().find(|n| {
            n.kind == NodeKind::VirtualSink
                && (n.name == full || n.bus_name.as_deref() == Some(bus_name))
        })
    }

    /// Resolve which sink (physical or virtual bus) a playback stream is currently connected to.
    pub fn stream_output_sink(&self, stream_id: NodeId) -> Option<&AudioNode> {
        // Prefer actual live PipeWire links.
        for link in self.links.values() {
            if link.output_node_id == stream_id
                && let Some(target) = self.nodes.get(&link.input_node_id)
                && target.kind.is_sink_like()
            {
                return Some(target);
            }
        }

        // Fall back to WirePlumber target metadata if stream is idle/paused.
        let stream = self.nodes.get(&stream_id)?;
        if let Some(target_ref) = stream.target_object.as_deref() {
            if let Ok(serial) = target_ref.parse::<u64>()
                && let Some(n) = self.node_by_serial(serial)
                && n.kind.is_sink_like()
            {
                return Some(n);
            }
            if let Some(n) = self.node_by_name(target_ref)
                && n.kind.is_sink_like()
            {
                return Some(n);
            }
        }

        self.default_sink()
    }

    /// Resolve which physical sink a virtual bus's monitor ports are currently routed to.
    pub fn virtual_bus_target(&self, bus_node_id: NodeId) -> Option<&AudioNode> {
        for link in self.links.values() {
            if link.output_node_id == bus_node_id
                && let Some(target) = self.nodes.get(&link.input_node_id)
                && target.kind == NodeKind::Sink
            {
                return Some(target);
            }
        }
        None
    }

    pub fn is_default_sink(&self, node: &AudioNode) -> bool {
        self.default_sink_name.as_deref() == Some(node.name.as_str())
    }

    pub fn is_default_source(&self, node: &AudioNode) -> bool {
        self.default_source_name.as_deref() == Some(node.name.as_str())
    }
}
