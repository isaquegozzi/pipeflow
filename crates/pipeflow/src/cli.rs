use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use pipeflow_core::matcher::{
    resolve_physical_sink, resolve_playback_streams, resolve_sink, resolve_source,
};
use pipeflow_core::{
    AudioBackend, AudioGraph, AudioNode, GraphAction, MockAudioBackend, PipeflowConfig,
    ProfilePlanner, RoutingRule, VirtualBusConfig, format_db, format_percent,
    parse_volume_adjustment,
};
use pipeflow_pw::PipeWireBackend;
use serde_json::json;

#[derive(Debug, Parser)]
#[command(
    name = "pipeflow",
    version,
    about = "Modern, lightweight PipeWire audio mixer, profile manager, and router for Linux/Wayland"
)]
pub struct Cli {
    /// Custom path to profiles.toml (defaults to ~/.config/pipeflow/profiles.toml)
    #[arg(short, long, global = true)]
    pub config: Option<PathBuf>,

    /// Run against a simulated PipeWire graph (no audio hardware required)
    #[arg(long, global = true)]
    pub demo: bool,

    /// Emit machine-readable JSON output (ideal for Waybar, Quickshell, and scripts)
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Launch the native Wayland graphical mixer (default when no subcommand is passed)
    Gui,

    /// Show current PipeWire devices, active app streams, clock, and active profile
    Status,

    /// Manage and apply audio profiles
    Profile {
        #[command(subcommand)]
        action: ProfileCmd,
    },

    /// Control per-application audio streams
    App {
        #[command(subcommand)]
        action: AppCmd,
    },

    /// Control output devices (sinks)
    Sink {
        #[command(subcommand)]
        action: SinkCmd,
    },

    /// Control input devices (sources)
    Source {
        #[command(subcommand)]
        action: SourceCmd,
    },

    /// Manage simplified virtual audio buses (e.g. music, voice)
    Bus {
        #[command(subcommand)]
        action: BusCmd,
    },

    /// Manage persistent application routing rules
    Rule {
        #[command(subcommand)]
        action: RuleCmd,
    },

    /// Run the lightweight event-driven auto-routing & bus reconciliation daemon
    Daemon,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum MuteToggle {
    On,
    Off,
    Toggle,
}

#[derive(Debug, Subcommand)]
pub enum ProfileCmd {
    /// List configured audio profiles
    List,
    /// Show the currently active profile
    Current,
    /// Apply a saved profile
    Apply {
        name: String,
        /// Show planned PipeWire mutations without executing them
        #[arg(long)]
        dry_run: bool,
    },
    /// Save the current PipeWire state as a profile
    Save {
        name: String,
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        icon: Option<String>,
        #[arg(long)]
        quantum: Option<u32>,
    },
    /// Delete a saved profile
    Delete { name: String },
    /// Generate a starter profiles.toml from currently detected devices
    Init {
        /// Overwrite an existing profiles.toml
        #[arg(long)]
        force: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum AppCmd {
    /// List active playback streams
    List,
    /// Set or adjust an application's volume (e.g. 80%, +5%, -10%)
    Volume {
        app: String,
        #[arg(allow_hyphen_values = true)]
        value: String,
    },
    /// Mute, unmute, or toggle an application's stream
    Mute {
        app: String,
        #[arg(value_enum, default_value_t = MuteToggle::Toggle)]
        state: MuteToggle,
    },
    /// Route an application stream to a sink or virtual bus (e.g. bus:music, @default)
    Route { app: String, target: String },
}

#[derive(Debug, Subcommand)]
pub enum SinkCmd {
    /// List output sinks (physical and virtual buses)
    List,
    /// Set the default output sink
    Default { sink: String },
    /// Set or adjust sink volume (supports @default)
    Volume {
        sink: String,
        #[arg(allow_hyphen_values = true)]
        value: String,
    },
    /// Mute, unmute, or toggle a sink (supports @default)
    Mute {
        sink: String,
        #[arg(value_enum, default_value_t = MuteToggle::Toggle)]
        state: MuteToggle,
    },
}

#[derive(Debug, Subcommand)]
pub enum SourceCmd {
    /// List input sources
    List,
    /// Set the default input source
    Default { source: String },
    /// Set or adjust source volume (supports @default)
    Volume {
        source: String,
        #[arg(allow_hyphen_values = true)]
        value: String,
    },
    /// Mute, unmute, or toggle a source (supports @default)
    Mute {
        source: String,
        #[arg(value_enum, default_value_t = MuteToggle::Toggle)]
        state: MuteToggle,
    },
}

#[derive(Debug, Subcommand)]
pub enum BusCmd {
    /// List configured and live virtual buses
    List,
    /// Create a virtual bus sink and link it to a physical sink (default: @default)
    Create {
        name: String,
        #[arg(long)]
        description: Option<String>,
        #[arg(long, default_value = "@default")]
        target: String,
        /// Persist this virtual bus in profiles.toml
        #[arg(long)]
        persist: bool,
    },
    /// Remove a live virtual bus
    Remove {
        name: String,
        /// Also remove this virtual bus from profiles.toml
        #[arg(long)]
        persist: bool,
    },
    /// Reconcile configured virtual buses with the live PipeWire graph
    Sync,
}

#[derive(Debug, Subcommand)]
pub enum RuleCmd {
    /// List persistent application routing rules
    List,
    /// Add or update a persistent routing rule
    Add {
        app: String,
        target: String,
        /// Apply the rule immediately to matching running streams
        #[arg(long)]
        apply_now: bool,
    },
    /// Remove routing rule(s) matching the app pattern
    Remove { app: String },
    /// Apply all enabled routing rules to currently running streams
    Apply {
        #[arg(long)]
        dry_run: bool,
    },
}

enum BackendBox {
    Live(PipeWireBackend),
    Demo(MockAudioBackend),
}

impl BackendBox {
    fn open(demo: bool) -> Result<Self> {
        if demo {
            Ok(Self::Demo(MockAudioBackend::demo_fixture()))
        } else {
            let pw = PipeWireBackend::connect()
                .context("could not connect to PipeWire (pass --demo to test without PipeWire)")?;
            Ok(Self::Live(pw))
        }
    }

    fn sync(&self) -> Result<()> {
        if let Self::Live(pw) = self {
            pw.sync()?;
        }
        Ok(())
    }
}

impl AudioBackend for BackendBox {
    fn snapshot(&self) -> pipeflow_core::CoreResult<AudioGraph> {
        match self {
            Self::Live(pw) => pw.snapshot(),
            Self::Demo(mock) => mock.snapshot(),
        }
    }

    fn apply_action(&mut self, action: &GraphAction) -> pipeflow_core::CoreResult<()> {
        match self {
            Self::Live(pw) => pw.apply_action(action),
            Self::Demo(mock) => mock.apply_action(action),
        }
    }
}

pub fn run_cli(cli: Cli) -> Result<()> {
    let config_path = cli
        .config
        .clone()
        .unwrap_or_else(PipeflowConfig::default_path);
    let json_mode = cli.json;
    let demo = cli.demo;

    let Some(command) = cli.command else {
        unreachable!("GUI mode is handled before run_cli")
    };

    match command {
        Command::Gui => unreachable!("GUI mode is handled before run_cli"),
        Command::Daemon => crate::daemon::run_daemon(&config_path, demo),
        Command::Status => {
            let backend = BackendBox::open(demo)?;
            let graph = backend.snapshot()?;
            let config = PipeflowConfig::load_or_default(&config_path)?;
            print_status(&graph, &config, json_mode);
            Ok(())
        }
        Command::Profile { action } => run_profile_cmd(action, &config_path, demo, json_mode),
        Command::App { action } => run_app_cmd(action, demo, json_mode),
        Command::Sink { action } => run_sink_cmd(action, demo, json_mode),
        Command::Source { action } => run_source_cmd(action, demo, json_mode),
        Command::Bus { action } => run_bus_cmd(action, &config_path, demo, json_mode),
        Command::Rule { action } => run_rule_cmd(action, &config_path, demo, json_mode),
    }
}

fn run_profile_cmd(
    action: ProfileCmd,
    config_path: &Path,
    demo: bool,
    json_mode: bool,
) -> Result<()> {
    match action {
        ProfileCmd::List => {
            let config = PipeflowConfig::load_or_default(config_path)?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "active": config.active_profile,
                        "profiles": config.profiles,
                    }))?
                );
            } else if config.profiles.is_empty() {
                println!(
                    "No profiles configured yet. Run `pipeflow profile init` or `pipeflow profile save <name>`."
                );
            } else {
                for (key, profile) in &config.profiles {
                    let marker = if config.active_profile.as_deref() == Some(key.as_str()) {
                        "*"
                    } else {
                        " "
                    };
                    let q = profile
                        .clock_quantum
                        .filter(|&q| q > 0)
                        .map(|q| format!(" [quantum:{q}]"))
                        .unwrap_or_default();
                    println!(" {marker} {key:<14} {}{}", profile.label, q);
                }
            }
            Ok(())
        }
        ProfileCmd::Current => {
            let config = PipeflowConfig::load_or_default(config_path)?;
            let active_key = config.active_profile.as_deref().unwrap_or("none");
            let label = config
                .active_profile
                .as_deref()
                .and_then(|k| config.profiles.get(k))
                .map(|p| p.label.as_str())
                .unwrap_or("No active profile");
            if json_mode {
                // Waybar custom module compatible JSON fields (`text`, `tooltip`, `class`)
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "profile": active_key,
                        "label": label,
                        "text": label,
                        "tooltip": format!("PipeFlow profile: {label} ({active_key})"),
                        "class": active_key,
                    }))?
                );
            } else {
                println!("{active_key}");
            }
            Ok(())
        }
        ProfileCmd::Apply { name, dry_run } => {
            let mut config = PipeflowConfig::load_from(config_path).with_context(|| {
                format!(
                    "could not load profiles from {} (run `pipeflow profile init` first)",
                    config_path.display()
                )
            })?;
            let mut backend = BackendBox::open(demo)?;
            let graph = backend.snapshot()?;
            let plan = ProfilePlanner::plan_profile(&graph, &config, &name)?;

            if dry_run {
                if json_mode {
                    println!("{}", serde_json::to_string_pretty(&plan)?);
                } else {
                    println!(
                        "Dry run for profile '{name}' ({} actions):",
                        plan.actions.len()
                    );
                    for act in &plan.actions {
                        println!("  - {act:?}");
                    }
                    for w in &plan.warnings {
                        eprintln!("warning: {w}");
                    }
                }
                return Ok(());
            }

            let report = backend.apply_plan(&plan)?;
            backend.sync()?;
            config.active_profile = Some(name.clone());
            config.save_to(config_path)?;

            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "profile": name,
                        "applied": report.applied,
                        "warnings": report.warnings,
                    }))?
                );
            } else {
                let label = config
                    .profiles
                    .get(&name)
                    .map(|p| p.label.as_str())
                    .unwrap_or(&name);
                println!("Applied profile '{label}' ({} actions)", report.applied);
                for w in &report.warnings {
                    eprintln!("warning: {w}");
                }
            }
            Ok(())
        }
        ProfileCmd::Save {
            name,
            label,
            icon,
            quantum,
        } => {
            let backend = BackendBox::open(demo)?;
            let graph = backend.snapshot()?;
            let mut config = PipeflowConfig::load_or_default(config_path)?;
            let mut profile = PipeflowConfig::snapshot_profile_from_graph(
                label.unwrap_or_else(|| name.clone()),
                icon,
                &graph,
            );
            if let Some(q) = quantum {
                profile.clock_quantum = Some(q);
            }
            config.profiles.insert(name.clone(), profile);
            config.active_profile = Some(name.clone());
            config.save_to(config_path)?;

            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string(&json!({ "saved": name, "path": config_path }))?
                );
            } else {
                println!("Saved profile '{name}' to {}", config_path.display());
            }
            Ok(())
        }
        ProfileCmd::Delete { name } => {
            let mut config = PipeflowConfig::load_from(config_path)?;
            if config.profiles.remove(&name).is_none() {
                bail!("profile '{name}' not found");
            }
            if config.active_profile.as_deref() == Some(name.as_str()) {
                config.active_profile = None;
            }
            config.save_to(config_path)?;
            if json_mode {
                println!("{}", serde_json::to_string(&json!({ "deleted": name }))?);
            } else {
                println!("Deleted profile '{name}'");
            }
            Ok(())
        }
        ProfileCmd::Init { force } => {
            if config_path.exists() && !force {
                bail!(
                    "config already exists at {} (pass --force to overwrite)",
                    config_path.display()
                );
            }
            let backend = BackendBox::open(demo)?;
            let graph = backend.snapshot()?;
            let config = PipeflowConfig::starter_from_graph(&graph);
            config.save_to(config_path)?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "path": config_path,
                        "profiles": config.profiles.keys().collect::<Vec<_>>(),
                    }))?
                );
            } else {
                println!(
                    "Created starter config at {} with {} profiles.",
                    config_path.display(),
                    config.profiles.len()
                );
            }
            Ok(())
        }
    }
}

fn run_app_cmd(action: AppCmd, demo: bool, json_mode: bool) -> Result<()> {
    let mut backend = BackendBox::open(demo)?;
    let graph = backend.snapshot()?;
    match action {
        AppCmd::List => {
            let streams = graph.playback_streams();
            if json_mode {
                let items: Vec<_> = streams
                    .iter()
                    .map(|s| {
                        json!({
                            "id": s.id,
                            "name": s.display_name(),
                            "node_name": s.name,
                            "volume": s.volume,
                            "volume_percent": format_percent(s.volume),
                            "muted": s.muted,
                            "state": s.state,
                            "sink": graph.stream_output_sink(s.id).map(|k| k.display_name()),
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&items)?);
            } else if streams.is_empty() {
                println!("No active application audio streams.");
            } else {
                for s in streams {
                    let sink = graph
                        .stream_output_sink(s.id)
                        .map(|n| n.display_name())
                        .unwrap_or("unrouted");
                    let mute_tag = if s.muted { " [MUTED]" } else { "" };
                    println!(
                        "  {:>4}  {:<22} {:>4} ({:>8})  -> {}{}",
                        s.id,
                        s.display_name(),
                        format_percent(s.volume),
                        format_db(s.volume),
                        sink,
                        mute_tag
                    );
                }
            }
            Ok(())
        }
        AppCmd::Volume { app, value } => {
            let streams = resolve_playback_streams(&graph, &app);
            if streams.is_empty() {
                bail!("no active application stream matched '{app}'");
            }
            let mut updates = Vec::new();
            for s in streams {
                let new_vol = parse_volume_adjustment(&value, s.volume)?;
                backend.apply_action(&GraphAction::SetNodeVolume {
                    node_id: s.id,
                    node_name: s.display_name().to_string(),
                    volume_cubic: new_vol,
                })?;
                updates.push((s.display_name().to_string(), new_vol));
            }
            backend.sync()?;
            if json_mode {
                println!("{}", serde_json::to_string(&updates)?);
            } else {
                for (name, v) in updates {
                    println!("{name}: {} ({})", format_percent(v), format_db(v));
                }
            }
            Ok(())
        }
        AppCmd::Mute { app, state } => {
            let streams = resolve_playback_streams(&graph, &app);
            if streams.is_empty() {
                bail!("no active application stream matched '{app}'");
            }
            let mut updates = Vec::new();
            for s in streams {
                let muted = resolve_mute(state, s.muted);
                backend.apply_action(&GraphAction::SetNodeMute {
                    node_id: s.id,
                    node_name: s.display_name().to_string(),
                    muted,
                })?;
                updates.push((s.display_name().to_string(), muted));
            }
            backend.sync()?;
            if json_mode {
                println!("{}", serde_json::to_string(&updates)?);
            } else {
                for (name, m) in updates {
                    println!("{name}: {}", if m { "muted" } else { "unmuted" });
                }
            }
            Ok(())
        }
        AppCmd::Route { app, target } => {
            let streams = resolve_playback_streams(&graph, &app);
            if streams.is_empty() {
                bail!("no active application stream matched '{app}'");
            }
            let sink = resolve_sink(&graph, &target)
                .with_context(|| format!("no sink or virtual bus matched '{target}'"))?;
            let sink_id = sink.id;
            let sink_name = sink.name.clone();
            let sink_desc = sink.display_name().to_string();
            let sink_serial = sink.serial;

            let routed: Vec<(u32, String)> = streams
                .into_iter()
                .map(|s| (s.id, s.display_name().to_string()))
                .collect();
            for (stream_id, stream_name) in &routed {
                backend.apply_action(&GraphAction::RouteStream {
                    stream_id: *stream_id,
                    stream_name: stream_name.clone(),
                    target_sink_id: Some(sink_id),
                    target_sink_name: sink_name.clone(),
                    target_sink_serial: Some(sink_serial),
                })?;
            }
            backend.sync()?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string(&json!({ "routed": routed, "target": sink_name }))?
                );
            } else {
                for (_, stream_name) in routed {
                    println!("Routed {stream_name} -> {sink_desc}");
                }
            }
            Ok(())
        }
    }
}

fn run_sink_cmd(action: SinkCmd, demo: bool, json_mode: bool) -> Result<()> {
    let mut backend = BackendBox::open(demo)?;
    let graph = backend.snapshot()?;
    match action {
        SinkCmd::List => {
            let sinks = graph.sinks();
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&sinks)?);
            } else {
                for s in sinks {
                    let star = if graph.is_default_sink(s) { "*" } else { " " };
                    let tag = if s.is_pipeflow_bus { " [bus]" } else { "" };
                    let mute = if s.muted { " [MUTED]" } else { "" };
                    println!(
                        " {star} {:>4}  {:<36} {:>4} ({:>8}){tag}{mute}",
                        s.id,
                        s.display_name(),
                        format_percent(s.volume),
                        format_db(s.volume)
                    );
                }
            }
            Ok(())
        }
        SinkCmd::Default { sink } => {
            let node =
                resolve_sink(&graph, &sink).with_context(|| format!("no sink matched '{sink}'"))?;
            let node_name = node.name.clone();
            let desc = node.display_name().to_string();
            backend.apply_action(&GraphAction::SetDefaultSink {
                node_name: node_name.clone(),
            })?;
            backend.sync()?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string(&json!({ "default_sink": node_name }))?
                );
            } else {
                println!("Default output -> {desc}");
            }
            Ok(())
        }
        SinkCmd::Volume { sink, value } => {
            let node =
                resolve_sink(&graph, &sink).with_context(|| format!("no sink matched '{sink}'"))?;
            let new_vol = parse_volume_adjustment(&value, node.volume)?;
            let id = node.id;
            let name = node.name.clone();
            let desc = node.display_name().to_string();
            backend.apply_action(&GraphAction::SetNodeVolume {
                node_id: id,
                node_name: name,
                volume_cubic: new_vol,
            })?;
            backend.sync()?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string(&json!({ "sink": desc, "volume": new_vol }))?
                );
            } else {
                println!(
                    "{desc}: {} ({})",
                    format_percent(new_vol),
                    format_db(new_vol)
                );
            }
            Ok(())
        }
        SinkCmd::Mute { sink, state } => {
            let node =
                resolve_sink(&graph, &sink).with_context(|| format!("no sink matched '{sink}'"))?;
            let muted = resolve_mute(state, node.muted);
            let id = node.id;
            let name = node.name.clone();
            let desc = node.display_name().to_string();
            backend.apply_action(&GraphAction::SetNodeMute {
                node_id: id,
                node_name: name,
                muted,
            })?;
            backend.sync()?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string(&json!({ "sink": desc, "muted": muted }))?
                );
            } else {
                println!("{desc}: {}", if muted { "muted" } else { "unmuted" });
            }
            Ok(())
        }
    }
}

fn run_source_cmd(action: SourceCmd, demo: bool, json_mode: bool) -> Result<()> {
    let mut backend = BackendBox::open(demo)?;
    let graph = backend.snapshot()?;
    match action {
        SourceCmd::List => {
            let sources = graph.sources();
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&sources)?);
            } else {
                for s in sources {
                    let star = if graph.is_default_source(s) { "*" } else { " " };
                    let mute = if s.muted { " [MUTED]" } else { "" };
                    println!(
                        " {star} {:>4}  {:<36} {:>4} ({:>8}){mute}",
                        s.id,
                        s.display_name(),
                        format_percent(s.volume),
                        format_db(s.volume)
                    );
                }
            }
            Ok(())
        }
        SourceCmd::Default { source } => {
            let node = resolve_source(&graph, &source)
                .with_context(|| format!("no source matched '{source}'"))?;
            let node_name = node.name.clone();
            let desc = node.display_name().to_string();
            backend.apply_action(&GraphAction::SetDefaultSource {
                node_name: node_name.clone(),
            })?;
            backend.sync()?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string(&json!({ "default_source": node_name }))?
                );
            } else {
                println!("Default input -> {desc}");
            }
            Ok(())
        }
        SourceCmd::Volume { source, value } => {
            let node = resolve_source(&graph, &source)
                .with_context(|| format!("no source matched '{source}'"))?;
            let new_vol = parse_volume_adjustment(&value, node.volume)?;
            let id = node.id;
            let name = node.name.clone();
            let desc = node.display_name().to_string();
            backend.apply_action(&GraphAction::SetNodeVolume {
                node_id: id,
                node_name: name,
                volume_cubic: new_vol,
            })?;
            backend.sync()?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string(&json!({ "source": desc, "volume": new_vol }))?
                );
            } else {
                println!(
                    "{desc}: {} ({})",
                    format_percent(new_vol),
                    format_db(new_vol)
                );
            }
            Ok(())
        }
        SourceCmd::Mute { source, state } => {
            let node = resolve_source(&graph, &source)
                .with_context(|| format!("no source matched '{source}'"))?;
            let muted = resolve_mute(state, node.muted);
            let id = node.id;
            let name = node.name.clone();
            let desc = node.display_name().to_string();
            backend.apply_action(&GraphAction::SetNodeMute {
                node_id: id,
                node_name: name,
                muted,
            })?;
            backend.sync()?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string(&json!({ "source": desc, "muted": muted }))?
                );
            } else {
                println!("{desc}: {}", if muted { "muted" } else { "unmuted" });
            }
            Ok(())
        }
    }
}

fn run_bus_cmd(action: BusCmd, config_path: &Path, demo: bool, json_mode: bool) -> Result<()> {
    let mut backend = BackendBox::open(demo)?;
    let graph = backend.snapshot()?;
    match action {
        BusCmd::List => {
            let config = PipeflowConfig::load_or_default(config_path)?;
            let live = graph.virtual_buses();
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "live": live,
                        "configured": config.virtual_buses,
                    }))?
                );
            } else {
                if live.is_empty() {
                    println!("No active PipeFlow virtual buses.");
                } else {
                    println!("Active virtual buses:");
                    for bus in live {
                        let target = graph
                            .virtual_bus_target(bus.id)
                            .map(|t| t.display_name())
                            .unwrap_or("unlinked");
                        println!(
                            "  {:>4}  bus:{:<12} {:<24} {:>4} -> {}",
                            bus.id,
                            bus.bus_name.as_deref().unwrap_or("?"),
                            bus.display_name(),
                            format_percent(bus.volume),
                            target
                        );
                    }
                }
                if !config.virtual_buses.is_empty() {
                    println!("\nConfigured in {}:", config_path.display());
                    for cfg in &config.virtual_buses {
                        println!(
                            "  bus:{:<12} ({}) -> {}",
                            cfg.name, cfg.description, cfg.target_sink
                        );
                    }
                }
            }
            Ok(())
        }
        BusCmd::Create {
            name,
            description,
            target,
            persist,
        } => {
            PipeflowConfig::validate_bus_name(&name)?;
            let desc = description.unwrap_or_else(|| format!("PipeFlow: {name}"));
            let sink = resolve_physical_sink(&graph, &target, None)
                .with_context(|| format!("no physical sink matched '{target}'"))?;
            let target_sink_name = sink.name.clone();
            let target_desc = sink.display_name().to_string();

            backend.apply_action(&GraphAction::EnsureVirtualBus {
                name: name.clone(),
                description: desc.clone(),
                target_sink_name,
                volume_cubic: None,
            })?;
            backend.sync()?;

            if persist {
                let mut config = PipeflowConfig::load_or_default(config_path)?;
                config.virtual_buses.retain(|b| b.name != name);
                config.virtual_buses.push(VirtualBusConfig {
                    name: name.clone(),
                    description: desc.clone(),
                    target_sink: target,
                    volume: None,
                });
                config.save_to(config_path)?;
            }

            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "bus": name,
                        "node_name": AudioNode::node_name_for_bus(&name),
                        "target": target_desc,
                        "persisted": persist,
                    }))?
                );
            } else {
                println!("Created virtual bus 'bus:{name}' ({desc}) -> {target_desc}");
            }
            Ok(())
        }
        BusCmd::Remove { name, persist } => {
            if let Some(bus) = graph.bus_by_name(&name) {
                let id = bus.id;
                backend.apply_action(&GraphAction::RemoveVirtualBus {
                    name: name.clone(),
                    node_id: id,
                })?;
                backend.sync()?;
            }
            if persist {
                let mut config = PipeflowConfig::load_or_default(config_path)?;
                config.virtual_buses.retain(|b| b.name != name);
                config.save_to(config_path)?;
            }
            if json_mode {
                println!("{}", serde_json::to_string(&json!({ "removed": name }))?);
            } else {
                println!("Removed virtual bus 'bus:{name}'");
            }
            Ok(())
        }
        BusCmd::Sync => {
            let config = PipeflowConfig::load_or_default(config_path)?;
            let plan = ProfilePlanner::plan_bus_sync(&graph, &config);
            let report = backend.apply_plan(&plan)?;
            backend.sync()?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!("Synced virtual buses ({} actions)", report.applied);
                for w in &report.warnings {
                    eprintln!("warning: {w}");
                }
            }
            Ok(())
        }
    }
}

fn run_rule_cmd(action: RuleCmd, config_path: &Path, demo: bool, json_mode: bool) -> Result<()> {
    match action {
        RuleCmd::List => {
            let config = PipeflowConfig::load_or_default(config_path)?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&config.routing_rules)?);
            } else if config.routing_rules.is_empty() {
                println!("No persistent routing rules configured.");
            } else {
                for r in &config.routing_rules {
                    let state = if r.enabled { "on " } else { "off" };
                    println!("  [{state}] {:<24} -> {}", r.app, r.target);
                }
            }
            Ok(())
        }
        RuleCmd::Add {
            app,
            target,
            apply_now,
        } => {
            let mut config = PipeflowConfig::load_or_default(config_path)?;
            if let Some(existing) = config
                .routing_rules
                .iter_mut()
                .find(|r| r.app.eq_ignore_ascii_case(&app))
            {
                existing.target = target.clone();
                existing.enabled = true;
            } else {
                config.routing_rules.push(RoutingRule {
                    app: app.clone(),
                    target: target.clone(),
                    enabled: true,
                });
            }
            config.save_to(config_path)?;

            if apply_now {
                let mut backend = BackendBox::open(demo)?;
                let graph = backend.snapshot()?;
                let plan = ProfilePlanner::plan_routing_rules(&graph, &config);
                backend.apply_plan(&plan)?;
                backend.sync()?;
            }

            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string(&json!({ "app": app, "target": target }))?
                );
            } else {
                println!("Saved rule: {app} -> {target}");
            }
            Ok(())
        }
        RuleCmd::Remove { app } => {
            let mut config = PipeflowConfig::load_or_default(config_path)?;
            let before = config.routing_rules.len();
            config
                .routing_rules
                .retain(|r| !r.app.eq_ignore_ascii_case(&app));
            if config.routing_rules.len() == before {
                bail!("no routing rule matched '{app}'");
            }
            config.save_to(config_path)?;
            if json_mode {
                println!("{}", serde_json::to_string(&json!({ "removed": app }))?);
            } else {
                println!("Removed routing rule for '{app}'");
            }
            Ok(())
        }
        RuleCmd::Apply { dry_run } => {
            let config = PipeflowConfig::load_or_default(config_path)?;
            let mut backend = BackendBox::open(demo)?;
            let graph = backend.snapshot()?;
            let plan = ProfilePlanner::plan_routing_rules(&graph, &config);
            if dry_run {
                if json_mode {
                    println!("{}", serde_json::to_string_pretty(&plan)?);
                } else {
                    println!("Dry run ({} actions):", plan.actions.len());
                    for a in &plan.actions {
                        println!("  - {a:?}");
                    }
                }
                return Ok(());
            }
            let report = backend.apply_plan(&plan)?;
            backend.sync()?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!("Applied routing rules ({} actions)", report.applied);
            }
            Ok(())
        }
    }
}

fn resolve_mute(mode: MuteToggle, current: bool) -> bool {
    match mode {
        MuteToggle::On => true,
        MuteToggle::Off => false,
        MuteToggle::Toggle => !current,
    }
}

fn print_status(graph: &AudioGraph, config: &PipeflowConfig, json_mode: bool) {
    if json_mode {
        let payload = json!({
            "active_profile": config.active_profile,
            "clock": {
                "rate": graph.clock.effective_rate(),
                "quantum": graph.clock.effective_quantum(),
                "latency_ms": (graph.clock.latency_ms() * 100.0).round() / 100.0,
            },
            "default_sink": graph.default_sink_name,
            "default_source": graph.default_source_name,
            "sinks": graph.physical_sinks(),
            "virtual_buses": graph.virtual_buses(),
            "sources": graph.sources(),
            "streams": graph.playback_streams().iter().map(|s| json!({
                "id": s.id,
                "name": s.display_name(),
                "volume": s.volume,
                "muted": s.muted,
                "state": s.state,
                "sink": graph.stream_output_sink(s.id).map(|k| &k.name),
            })).collect::<Vec<_>>(),
        });
        if let Ok(out) = serde_json::to_string_pretty(&payload) {
            println!("{out}");
        }
        return;
    }

    let active_profile = config.active_profile.as_deref().unwrap_or("none");
    println!(
        "PipeFlow v{}  |  Profile: {}  |  Clock: {} Hz / {} samples ({:.1} ms)",
        pipeflow_core::version(),
        active_profile,
        graph.clock.effective_rate(),
        graph.clock.effective_quantum(),
        graph.clock.latency_ms()
    );

    println!("\nOutputs (Sinks):");
    for sink in graph.physical_sinks() {
        let star = if graph.is_default_sink(sink) {
            "*"
        } else {
            " "
        };
        let mute = if sink.muted { " [MUTED]" } else { "" };
        println!(
            " {star} {:>4}  {:<40} {:>4} ({:>8}){mute}",
            sink.id,
            sink.display_name(),
            format_percent(sink.volume),
            format_db(sink.volume)
        );
    }

    let buses = graph.virtual_buses();
    if !buses.is_empty() {
        println!("\nVirtual Buses:");
        for bus in buses {
            let target = graph
                .virtual_bus_target(bus.id)
                .map(|t| t.display_name())
                .unwrap_or("unlinked");
            let mute = if bus.muted { " [MUTED]" } else { "" };
            println!(
                "   {:>4}  bus:{:<10} {:<26} {:>4} -> {}{mute}",
                bus.id,
                bus.bus_name.as_deref().unwrap_or("?"),
                bus.display_name(),
                format_percent(bus.volume),
                target
            );
        }
    }

    println!("\nInputs (Sources):");
    for src in graph.sources() {
        let star = if graph.is_default_source(src) {
            "*"
        } else {
            " "
        };
        let mute = if src.muted { " [MUTED]" } else { "" };
        println!(
            " {star} {:>4}  {:<40} {:>4} ({:>8}){mute}",
            src.id,
            src.display_name(),
            format_percent(src.volume),
            format_db(src.volume)
        );
    }

    println!("\nApplications:");
    let streams = graph.playback_streams();
    if streams.is_empty() {
        println!("   (no active audio streams)");
    } else {
        for s in streams {
            let target = graph
                .stream_output_sink(s.id)
                .map(|k| k.display_name())
                .unwrap_or("unrouted");
            let mute = if s.muted { " [MUTED]" } else { "" };
            println!(
                "   {:>4}  {:<24} {:>4} ({:>8})  -> {}{mute}",
                s.id,
                s.display_name(),
                format_percent(s.volume),
                format_db(s.volume),
                target
            );
        }
    }
}
