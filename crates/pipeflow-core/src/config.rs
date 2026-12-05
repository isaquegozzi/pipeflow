use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::{CoreError, CoreResult};
use crate::graph::{AudioGraph, NodeKind};

const CONFIG_VERSION: u32 = 1;

fn default_version() -> u32 {
    CONFIG_VERSION
}

fn default_true() -> bool {
    true
}

fn default_target_sink() -> String {
    "@default".to_string()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PipeflowConfig {
    #[serde(default = "default_version")]
    pub version: u32,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile: Option<String>,

    #[serde(default)]
    pub profiles: BTreeMap<String, AudioProfile>,

    #[serde(default)]
    pub virtual_buses: Vec<VirtualBusConfig>,

    #[serde(default)]
    pub routing_rules: Vec<RoutingRule>,
}

impl Default for PipeflowConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            active_profile: None,
            profiles: BTreeMap::new(),
            virtual_buses: Vec::new(),
            routing_rules: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioProfile {
    pub label: String,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,

    /// Ordered fallback list of sink names/patterns.
    #[serde(default)]
    pub default_sink: Vec<String>,

    /// Ordered fallback list of source names/patterns.
    #[serde(default)]
    pub default_source: Vec<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sink_volume: Option<f32>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sink_mute: Option<bool>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_volume: Option<f32>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_mute: Option<bool>,

    /// Optional PipeWire clock.force-quantum (e.g. 128 for low-latency DAW work, 0 for auto).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock_quantum: Option<u32>,

    /// Optional PipeWire clock.force-rate (e.g. 48000, 0 for auto).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock_rate: Option<u32>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mute_apps: Vec<String>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmute_apps: Vec<String>,

    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub app_volumes: BTreeMap<String, f32>,

    /// Profile-specific stream routes (app pattern -> sink or `bus:<name>`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub app_routes: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VirtualBusConfig {
    /// Short slug identifier (e.g. `"music"`, `"voice"` -> `pipeflow.bus.music`).
    pub name: String,

    /// Human-readable sink description shown in mixers and apps.
    pub description: String,

    /// Physical output sink pattern or `"@default"` to follow the active sink/profile.
    #[serde(default = "default_target_sink")]
    pub target_sink: String,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingRule {
    /// App/stream match pattern (supports `*`, `?`, `|`, e.g. `"Discord|WebRTC*"`).
    pub app: String,

    /// Target sink (`"bus:music"`, `"@default"`, or sink name/glob).
    pub target: String,

    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl PipeflowConfig {
    /// Resolve `~/.config/pipeflow/profiles.toml` (honoring `$XDG_CONFIG_HOME`).
    pub fn default_path() -> PathBuf {
        if let Ok(explicit) = std::env::var("PIPEFLOW_CONFIG")
            && !explicit.trim().is_empty()
        {
            return PathBuf::from(explicit);
        }
        if let Some(proj) = ProjectDirs::from("io.github", "isaquegozzi", "pipeflow") {
            return proj.config_dir().join("profiles.toml");
        }
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
        PathBuf::from(home).join(".config/pipeflow/profiles.toml")
    }

    pub fn load_from(path: &Path) -> CoreResult<Self> {
        let raw = fs::read_to_string(path).map_err(|source| CoreError::ConfigRead {
            path: path.to_path_buf(),
            source,
        })?;
        toml::from_str(&raw).map_err(|source| CoreError::ConfigParse {
            path: path.to_path_buf(),
            source,
        })
    }

    pub fn load_or_default(path: &Path) -> CoreResult<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        Self::load_from(path)
    }

    /// Atomically write the configuration file (temp file + sync + rename) so
    /// partial writes or power loss never corrupt `profiles.toml`.
    pub fn save_to(&self, path: &Path) -> CoreResult<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|source| CoreError::ConfigWrite {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let serialized = toml::to_string_pretty(self)?;
        let tmp_name = format!(
            ".{}.tmp.{}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("profiles.toml"),
            std::process::id()
        );
        let tmp_path = path.with_file_name(tmp_name);

        let write_res = (|| -> std::io::Result<()> {
            let mut file = fs::File::create(&tmp_path)?;
            file.write_all(serialized.as_bytes())?;
            file.sync_all()?;
            fs::rename(&tmp_path, path)?;
            Ok(())
        })();

        if let Err(source) = write_res {
            let _ = fs::remove_file(&tmp_path);
            return Err(CoreError::ConfigWrite {
                path: path.to_path_buf(),
                source,
            });
        }
        Ok(())
    }

    /// Validate a virtual bus slug (`[a-z0-9_-]+`).
    pub fn validate_bus_name(name: &str) -> CoreResult<()> {
        let valid = !name.is_empty()
            && name.len() <= 32
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
        if valid {
            Ok(())
        } else {
            Err(CoreError::InvalidBusName(name.to_string()))
        }
    }

    /// Snapshot the live audio graph into a reusable `AudioProfile`.
    pub fn snapshot_profile_from_graph(
        label: impl Into<String>,
        icon: Option<String>,
        graph: &AudioGraph,
    ) -> AudioProfile {
        let default_sink = graph
            .default_sink()
            .map(|n| vec![n.name.clone()])
            .unwrap_or_default();
        let default_source = graph
            .default_source()
            .map(|n| vec![n.name.clone()])
            .unwrap_or_default();

        let sink_volume = graph
            .default_sink()
            .map(|n| (n.volume * 100.0).round() / 100.0);
        let sink_mute = graph.default_sink().map(|n| n.muted);
        let source_volume = graph
            .default_source()
            .map(|n| (n.volume * 100.0).round() / 100.0);
        let source_mute = graph.default_source().map(|n| n.muted);

        let clock_quantum = (graph.clock.force_quantum > 0).then_some(graph.clock.force_quantum);
        let clock_rate = (graph.clock.force_rate > 0).then_some(graph.clock.force_rate);

        let mut app_routes = BTreeMap::new();
        for stream in graph.playback_streams() {
            if let Some(target) = graph.stream_output_sink(stream.id)
                && !graph.is_default_sink(target)
            {
                let target_spec = if target.kind == NodeKind::VirtualSink {
                    target
                        .bus_name
                        .as_deref()
                        .map(|b| format!("bus:{b}"))
                        .unwrap_or_else(|| target.name.clone())
                } else {
                    target.name.clone()
                };
                app_routes.insert(stream.display_name().to_string(), target_spec);
            }
        }

        AudioProfile {
            label: label.into(),
            icon,
            default_sink,
            default_source,
            sink_volume,
            sink_mute,
            source_volume,
            source_mute,
            clock_quantum,
            clock_rate,
            mute_apps: Vec::new(),
            unmute_apps: Vec::new(),
            app_volumes: BTreeMap::new(),
            app_routes,
        }
    }

    /// Generate a sensible starter configuration pre-populated from discovered devices.
    pub fn starter_from_graph(graph: &AudioGraph) -> Self {
        let mut profiles = BTreeMap::new();

        let bt_sink = graph
            .physical_sinks()
            .into_iter()
            .find(|n| n.name.starts_with("bluez_"))
            .map(|n| n.name.clone());
        let hdmi_sink = graph
            .physical_sinks()
            .into_iter()
            .find(|n| n.name.contains("hdmi") || n.description.to_lowercase().contains("hdmi"))
            .map(|n| n.name.clone());
        let usb_or_analog_sink = graph
            .physical_sinks()
            .into_iter()
            .find(|n| n.name.contains("usb") || n.name.contains("analog"))
            .map(|n| n.name.clone());
        let fallback_sink = graph
            .default_sink()
            .or_else(|| graph.physical_sinks().into_iter().next())
            .map(|n| n.name.clone());
        let primary_source = graph
            .default_source()
            .or_else(|| graph.sources().into_iter().next())
            .map(|n| n.name.clone());

        let mut studio_sinks = Vec::new();
        if let Some(s) = usb_or_analog_sink.clone() {
            studio_sinks.push(s);
        }
        if let Some(s) = fallback_sink.clone()
            && !studio_sinks.contains(&s)
        {
            studio_sinks.push(s);
        }

        profiles.insert(
            "studio".to_string(),
            AudioProfile {
                label: "Estúdio / REAPER".to_string(),
                icon: Some("sliders".to_string()),
                default_sink: studio_sinks.clone(),
                default_source: primary_source.clone().into_iter().collect(),
                sink_volume: Some(0.85),
                sink_mute: Some(false),
                source_volume: Some(0.95),
                source_mute: Some(false),
                clock_quantum: Some(128),
                clock_rate: Some(48_000),
                mute_apps: vec!["Discord".to_string()],
                unmute_apps: Vec::new(),
                app_volumes: BTreeMap::new(),
                app_routes: BTreeMap::new(),
            },
        );

        let call_sink = bt_sink.clone().or_else(|| fallback_sink.clone());
        profiles.insert(
            "call".to_string(),
            AudioProfile {
                label: "Reunião / Call".to_string(),
                icon: Some("headset".to_string()),
                default_sink: call_sink.into_iter().collect(),
                default_source: primary_source.clone().into_iter().collect(),
                sink_volume: Some(0.80),
                sink_mute: Some(false),
                source_volume: Some(0.95),
                source_mute: Some(false),
                clock_quantum: Some(0),
                clock_rate: None,
                mute_apps: vec!["Spotify".to_string()],
                unmute_apps: vec!["Discord|WebRTC*".to_string()],
                app_volumes: BTreeMap::new(),
                app_routes: BTreeMap::new(),
            },
        );

        let mut phone_sinks = Vec::new();
        if let Some(s) = bt_sink {
            phone_sinks.push(s);
        }
        if let Some(s) = fallback_sink.clone()
            && !phone_sinks.contains(&s)
        {
            phone_sinks.push(s);
        }
        profiles.insert(
            "headphones".to_string(),
            AudioProfile {
                label: "Fone".to_string(),
                icon: Some("headphones".to_string()),
                default_sink: phone_sinks,
                default_source: primary_source.clone().into_iter().collect(),
                sink_volume: Some(0.80),
                sink_mute: Some(false),
                source_volume: None,
                source_mute: None,
                clock_quantum: Some(0),
                clock_rate: None,
                mute_apps: Vec::new(),
                unmute_apps: vec!["Spotify".to_string()],
                app_volumes: BTreeMap::new(),
                app_routes: BTreeMap::new(),
            },
        );

        if let Some(hdmi) = hdmi_sink {
            profiles.insert(
                "monitor".to_string(),
                AudioProfile {
                    label: "Monitor".to_string(),
                    icon: Some("monitor".to_string()),
                    default_sink: vec![hdmi],
                    default_source: primary_source.into_iter().collect(),
                    sink_volume: Some(0.55),
                    sink_mute: Some(false),
                    source_volume: None,
                    source_mute: None,
                    clock_quantum: Some(0),
                    clock_rate: None,
                    mute_apps: Vec::new(),
                    unmute_apps: Vec::new(),
                    app_volumes: BTreeMap::new(),
                    app_routes: BTreeMap::new(),
                },
            );
        }

        let virtual_buses = vec![
            VirtualBusConfig {
                name: "music".to_string(),
                description: "PipeFlow: Music".to_string(),
                target_sink: "@default".to_string(),
                volume: Some(0.85),
            },
            VirtualBusConfig {
                name: "voice".to_string(),
                description: "PipeFlow: Voice".to_string(),
                target_sink: "@default".to_string(),
                volume: Some(1.0),
            },
        ];

        let routing_rules = vec![
            RoutingRule {
                app: "Spotify".to_string(),
                target: "bus:music".to_string(),
                enabled: true,
            },
            RoutingRule {
                app: "Discord|WebRTC*".to_string(),
                target: "bus:voice".to_string(),
                enabled: true,
            },
        ];

        Self {
            version: CONFIG_VERSION,
            active_profile: Some("headphones".to_string()),
            profiles,
            virtual_buses,
            routing_rules,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::MockAudioBackend;

    #[test]
    fn atomic_toml_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profiles.toml");

        let graph = MockAudioBackend::demo_fixture().graph().clone();
        let cfg = PipeflowConfig::starter_from_graph(&graph);
        cfg.save_to(&path).unwrap();

        let reloaded = PipeflowConfig::load_from(&path).unwrap();
        assert_eq!(cfg, reloaded);
        assert!(reloaded.profiles.contains_key("studio"));
        assert!(reloaded.profiles.contains_key("call"));
        assert_eq!(reloaded.virtual_buses.len(), 2);
    }

    #[test]
    fn bus_name_validation() {
        assert!(PipeflowConfig::validate_bus_name("music").is_ok());
        assert!(PipeflowConfig::validate_bus_name("voice-chat_1").is_ok());
        assert!(PipeflowConfig::validate_bus_name("").is_err());
        assert!(PipeflowConfig::validate_bus_name("My Bus").is_err());
        assert!(PipeflowConfig::validate_bus_name("bus/evil").is_err());
    }
}
