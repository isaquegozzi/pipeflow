pub mod mixer;
pub mod profiles;
pub mod routing;
pub mod widgets;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use egui::{Key, RichText, ViewportCommand};
use pipeflow_core::matcher::resolve_physical_sink;
use pipeflow_core::{
    AudioBackend, AudioGraph, GraphAction, MockAudioBackend, NodeId, PipeflowConfig,
    ProfilePlanner, RoutingRule, VirtualBusConfig,
};
use pipeflow_pw::PipeWireBackend;

use crate::gui::mixer::{MixerViewState, render_mixer};
use crate::gui::profiles::{ProfilesViewState, render_profiles};
use crate::gui::routing::{RoutingViewState, render_routing};
use crate::gui::widgets::{MeterAnimator, badge, pill_button};
use crate::theme::{AppPalette, LiveTheme};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Mixer,
    Routing,
    Profiles,
}

impl ActiveTab {
    fn next(self) -> Self {
        match self {
            Self::Mixer => Self::Routing,
            Self::Routing => Self::Profiles,
            Self::Profiles => Self::Mixer,
        }
    }
}

pub enum UiCommand {
    Action(GraphAction),
    ApplyProfile(String),
    SnapshotProfile {
        key: String,
        label: String,
        quantum: Option<u32>,
    },
    DeleteProfile(String),
    CreateBus {
        name: String,
        description: String,
        target_sink: String,
    },
    RemoveBus {
        name: String,
    },
    SyncBuses,
    SaveRule {
        app: String,
        target: String,
    },
    ToggleRule {
        index: usize,
        enabled: bool,
    },
    DeleteRule {
        index: usize,
    },
    ApplyAllRules,
    OpenRoutingTab,
    Toast(String),
}

enum GuiBackend {
    Live(PipeWireBackend),
    Demo {
        mock: MockAudioBackend,
        started: Instant,
    },
}

impl GuiBackend {
    fn snapshot(&self) -> AudioGraph {
        match self {
            Self::Live(pw) => pw.snapshot().unwrap_or_default(),
            Self::Demo { mock, .. } => mock.graph().clone(),
        }
    }

    fn apply_action(&mut self, action: &GraphAction) -> pipeflow_core::CoreResult<()> {
        match self {
            Self::Live(pw) => pw.apply_action(action),
            Self::Demo { mock, .. } => mock.apply_action(action),
        }
    }

    fn apply_plan(
        &mut self,
        plan: &pipeflow_core::ActionPlan,
    ) -> pipeflow_core::CoreResult<pipeflow_core::ApplyReport> {
        match self {
            Self::Live(pw) => pw.apply_plan(plan),
            Self::Demo { mock, .. } => mock.apply_plan(plan),
        }
    }

    fn tick_meters(
        &mut self,
        graph: &AudioGraph,
        monitored: &mut Vec<NodeId>,
    ) -> std::collections::BTreeMap<NodeId, pipeflow_core::MeterReading> {
        match self {
            Self::Live(pw) => {
                // Drain reactive events without blocking
                while pw.events().try_recv().is_ok() {}
                let mut desired: Vec<NodeId> = graph.nodes.keys().copied().collect();
                desired.sort_unstable();
                if desired != *monitored {
                    pw.set_meter_targets(desired.clone());
                    *monitored = desired;
                }
                pw.meters()
            }
            Self::Demo { mock, started } => {
                mock.advance_demo_meters(started.elapsed().as_secs_f64());
                mock.meters()
            }
        }
    }

    fn shutdown(&self) {
        if let Self::Live(pw) = self {
            pw.clear_meters();
        }
    }

    fn is_demo(&self) -> bool {
        matches!(self, Self::Demo { .. })
    }
}

struct PipeflowGuiApp {
    backend: GuiBackend,
    config_path: PathBuf,
    config: PipeflowConfig,
    live_theme: LiveTheme,
    applied_palette: AppPalette,
    tab: ActiveTab,
    meters: MeterAnimator,
    monitored_nodes: Vec<NodeId>,
    mixer_state: MixerViewState,
    routing_state: RoutingViewState,
    profiles_state: ProfilesViewState,
    show_shortcuts: bool,
    status_toast: Option<(String, Instant)>,
}

impl PipeflowGuiApp {
    fn new(cc: &eframe::CreationContext<'_>, backend: GuiBackend, config_path: PathBuf) -> Self {
        let live_theme = LiveTheme::start(cc.egui_ctx.clone());
        let applied_palette = live_theme.current();
        applied_palette.apply_to_egui(&cc.egui_ctx);

        let graph = backend.snapshot();
        let config = if backend.is_demo() {
            PipeflowConfig::starter_from_graph(&graph)
        } else {
            let loaded = PipeflowConfig::load_or_default(&config_path).unwrap_or_default();
            if loaded.profiles.is_empty() && !config_path.exists() {
                let starter = PipeflowConfig::starter_from_graph(&graph);
                let _ = starter.save_to(&config_path);
                starter
            } else {
                loaded
            }
        };

        Self {
            backend,
            config_path,
            config,
            live_theme,
            applied_palette,
            tab: ActiveTab::Mixer,
            meters: MeterAnimator::default(),
            monitored_nodes: Vec::new(),
            mixer_state: MixerViewState::default(),
            routing_state: RoutingViewState::default(),
            profiles_state: ProfilesViewState::default(),
            show_shortcuts: false,
            status_toast: None,
        }
    }

    fn set_toast(&mut self, msg: impl Into<String>) {
        self.status_toast = Some((msg.into(), Instant::now()));
    }

    fn persist_config(&mut self) {
        if self.backend.is_demo() {
            return;
        }
        if let Err(err) = self.config.save_to(&self.config_path) {
            self.set_toast(format!("Failed to save config: {err}"));
        }
    }

    fn process_commands(&mut self, commands: Vec<UiCommand>) {
        for cmd in commands {
            match cmd {
                UiCommand::Action(action) => {
                    if let Err(err) = self.backend.apply_action(&action) {
                        self.set_toast(format!("PipeWire error: {err}"));
                    }
                }
                UiCommand::ApplyProfile(key) => {
                    let graph = self.backend.snapshot();
                    match ProfilePlanner::plan_profile(&graph, &self.config, &key) {
                        Ok(plan) => match self.backend.apply_plan(&plan) {
                            Ok(report) => {
                                self.config.active_profile = Some(key.clone());
                                self.persist_config();
                                let label = self
                                    .config
                                    .profiles
                                    .get(&key)
                                    .map(|p| p.label.as_str())
                                    .unwrap_or(&key);
                                self.set_toast(format!(
                                    "Applied '{label}' ({} action{})",
                                    report.applied,
                                    if report.applied == 1 { "" } else { "s" }
                                ));
                            }
                            Err(err) => self.set_toast(format!("Apply failed: {err}")),
                        },
                        Err(err) => self.set_toast(format!("Profile error: {err}")),
                    }
                }
                UiCommand::SnapshotProfile {
                    key,
                    label,
                    quantum,
                } => {
                    let graph = self.backend.snapshot();
                    let mut profile =
                        PipeflowConfig::snapshot_profile_from_graph(label.clone(), None, &graph);
                    if let Some(q) = quantum {
                        profile.clock_quantum = Some(q);
                    }
                    self.config.profiles.insert(key.clone(), profile);
                    self.config.active_profile = Some(key);
                    self.persist_config();
                    self.set_toast(format!("Saved profile snapshot '{label}'"));
                }
                UiCommand::DeleteProfile(key) => {
                    self.config.profiles.remove(&key);
                    if self.config.active_profile.as_deref() == Some(key.as_str()) {
                        self.config.active_profile = None;
                    }
                    self.persist_config();
                    self.set_toast(format!("Deleted profile '{key}'"));
                }
                UiCommand::CreateBus {
                    name,
                    description,
                    target_sink,
                } => {
                    if let Err(err) = PipeflowConfig::validate_bus_name(&name) {
                        self.set_toast(err.to_string());
                        continue;
                    }
                    let graph = self.backend.snapshot();
                    let Some(target) = resolve_physical_sink(&graph, &target_sink, None) else {
                        self.set_toast(format!("No physical output matched '{target_sink}'"));
                        continue;
                    };
                    let target_name = target.name.clone();
                    match self.backend.apply_action(&GraphAction::EnsureVirtualBus {
                        name: name.clone(),
                        description: description.clone(),
                        target_sink_name: target_name,
                        volume_cubic: None,
                    }) {
                        Ok(()) => {
                            self.config.virtual_buses.retain(|b| b.name != name);
                            self.config.virtual_buses.push(VirtualBusConfig {
                                name: name.clone(),
                                description,
                                target_sink,
                                volume: None,
                            });
                            self.persist_config();
                            self.set_toast(format!("Created virtual bus 'bus:{name}'"));
                        }
                        Err(err) => self.set_toast(format!("Bus creation failed: {err}")),
                    }
                }
                UiCommand::RemoveBus { name } => {
                    let graph = self.backend.snapshot();
                    if let Some(bus) = graph.bus_by_name(&name) {
                        let _ = self.backend.apply_action(&GraphAction::RemoveVirtualBus {
                            name: name.clone(),
                            node_id: bus.id,
                        });
                    }
                    self.config.virtual_buses.retain(|b| b.name != name);
                    self.persist_config();
                    self.set_toast(format!("Removed virtual bus 'bus:{name}'"));
                }
                UiCommand::SyncBuses => {
                    let graph = self.backend.snapshot();
                    let plan = ProfilePlanner::plan_bus_sync(&graph, &self.config);
                    match self.backend.apply_plan(&plan) {
                        Ok(r) => {
                            self.set_toast(format!("Synced virtual buses ({} actions)", r.applied))
                        }
                        Err(e) => self.set_toast(format!("Bus sync error: {e}")),
                    }
                }
                UiCommand::SaveRule { app, target } => {
                    if let Some(existing) = self
                        .config
                        .routing_rules
                        .iter_mut()
                        .find(|r| r.app.eq_ignore_ascii_case(&app))
                    {
                        existing.target = target.clone();
                        existing.enabled = true;
                    } else {
                        self.config.routing_rules.push(RoutingRule {
                            app: app.clone(),
                            target: target.clone(),
                            enabled: true,
                        });
                    }
                    self.persist_config();
                    let graph = self.backend.snapshot();
                    let plan = ProfilePlanner::plan_routing_rules(&graph, &self.config);
                    let _ = self.backend.apply_plan(&plan);
                    self.set_toast(format!("Saved routing rule: {app} -> {target}"));
                }
                UiCommand::ToggleRule { index, enabled } => {
                    if let Some(rule) = self.config.routing_rules.get_mut(index) {
                        rule.enabled = enabled;
                        self.persist_config();
                    }
                }
                UiCommand::DeleteRule { index } => {
                    if index < self.config.routing_rules.len() {
                        let removed = self.config.routing_rules.remove(index);
                        self.persist_config();
                        self.set_toast(format!("Deleted rule for '{}'", removed.app));
                    }
                }
                UiCommand::ApplyAllRules => {
                    let graph = self.backend.snapshot();
                    let plan = ProfilePlanner::plan_routing_rules(&graph, &self.config);
                    match self.backend.apply_plan(&plan) {
                        Ok(r) => {
                            self.set_toast(format!("Applied routing rules ({} actions)", r.applied))
                        }
                        Err(e) => self.set_toast(format!("Rule apply error: {e}")),
                    }
                }
                UiCommand::OpenRoutingTab => self.tab = ActiveTab::Routing,
                UiCommand::Toast(msg) => self.set_toast(msg),
            }
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context, commands: &mut Vec<UiCommand>) {
        // Never hijack bare keys while the user is typing in a TextEdit.
        let typing = ctx.egui_wants_keyboard_input();
        let mut request_close = false;

        ctx.input(|i| {
            if i.key_pressed(Key::Escape) && self.show_shortcuts {
                self.show_shortcuts = false;
                return;
            }
            if i.modifiers.ctrl && i.key_pressed(Key::Q) {
                request_close = true;
                return;
            }
            if typing {
                return;
            }
            if i.key_pressed(Key::Q) {
                request_close = true;
                return;
            }
            if i.key_pressed(Key::Questionmark) || (i.modifiers.shift && i.key_pressed(Key::Slash))
            {
                self.show_shortcuts = !self.show_shortcuts;
                return;
            }
            if i.key_pressed(Key::Slash) {
                self.tab = ActiveTab::Mixer;
                self.mixer_state.focus_search = true;
                return;
            }
            if i.key_pressed(Key::F1) {
                self.tab = ActiveTab::Mixer;
            } else if i.key_pressed(Key::F2) {
                self.tab = ActiveTab::Routing;
            } else if i.key_pressed(Key::F3) {
                self.tab = ActiveTab::Profiles;
            } else if i.key_pressed(Key::Tab) {
                self.tab = self.tab.next();
            }

            // Number keys 1..9 apply profiles in 1 keystroke
            let num_keys = [
                Key::Num1,
                Key::Num2,
                Key::Num3,
                Key::Num4,
                Key::Num5,
                Key::Num6,
                Key::Num7,
                Key::Num8,
                Key::Num9,
            ];
            for (idx, k) in num_keys.into_iter().enumerate() {
                if i.key_pressed(k)
                    && let Some(profile_key) = self.config.profiles.keys().nth(idx)
                {
                    commands.push(UiCommand::ApplyProfile(profile_key.clone()));
                }
            }
        });

        // Never call send_viewport_cmd inside ctx.input(...), as both lock the egui context.
        if request_close {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }
}

impl eframe::App for PipeflowGuiApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        // Sync live Omarchy theme changes immediately
        let latest_palette = self.live_theme.current();
        if latest_palette != self.applied_palette {
            latest_palette.apply_to_egui(&ctx);
            self.applied_palette = latest_palette;
        }
        let palette = self.applied_palette.clone();

        // Snapshot graph & animate real-time VU meters
        let graph = self.backend.snapshot();
        let raw_meters = self.backend.tick_meters(&graph, &mut self.monitored_nodes);
        self.meters.update(&raw_meters);

        // Smooth 30-40fps repaints while Mixer is visible so VU meters glide cleanly
        if self.tab == ActiveTab::Mixer {
            ctx.request_repaint_after(Duration::from_millis(33));
        } else {
            ctx.request_repaint_after(Duration::from_millis(250));
        }

        let mut commands = Vec::new();
        self.handle_shortcuts(&ctx, &mut commands);

        // Top header bar + 1-click profile pills
        egui::Panel::top("pipeflow_header")
            .frame(
                egui::Frame::NONE
                    .fill(palette.panel_bg)
                    .inner_margin(egui::Margin::symmetric(14, 10))
                    .stroke(egui::Stroke::new(1.0, palette.border.gamma_multiply(0.5))),
            )
            .show(ui, |ui| {
                // Row 1: Wordmark, clock badge, tabs, shortcuts button
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("◈ PipeFlow")
                            .strong()
                            .size(16.0)
                            .color(palette.bright_fg),
                    );
                    ui.add_space(6.0);

                    let clock_text = format!(
                        "{} kHz · {} · {:.1} ms",
                        graph.clock.effective_rate() / 1000,
                        graph.clock.effective_quantum(),
                        graph.clock.latency_ms()
                    );
                    let low_lat = graph.clock.effective_quantum() <= 256;
                    badge(
                        ui,
                        &clock_text,
                        if low_lat {
                            palette.cyan.gamma_multiply(0.24)
                        } else {
                            palette.selection
                        },
                        if low_lat {
                            palette.cyan
                        } else {
                            palette.foreground
                        },
                        &palette,
                    );

                    if self.backend.is_demo() {
                        badge(
                            ui,
                            "DEMO",
                            palette.yellow.gamma_multiply(0.24),
                            palette.yellow,
                            &palette,
                        );
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if pill_button(
                            ui,
                            "?",
                            self.show_shortcuts,
                            palette.accent,
                            palette.accent_fg,
                            &palette,
                        )
                        .on_hover_text("Keyboard shortcuts (?)")
                        .clicked()
                        {
                            self.show_shortcuts = !self.show_shortcuts;
                        }

                        ui.add_space(4.0);

                        for (tab, label) in [
                            (ActiveTab::Profiles, "Profiles"),
                            (ActiveTab::Routing, "Routing"),
                            (ActiveTab::Mixer, "Mixer"),
                        ] {
                            if pill_button(
                                ui,
                                label,
                                self.tab == tab,
                                palette.accent,
                                palette.accent_fg,
                                &palette,
                            )
                            .clicked()
                            {
                                self.tab = tab;
                            }
                        }
                    });
                });

                ui.add_space(8.0);

                // Row 2: 1-Click Audio Profile Strip
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("PROFILES")
                            .strong()
                            .size(10.5)
                            .color(palette.muted_fg),
                    );
                    for (idx, (key, profile)) in self.config.profiles.iter().enumerate() {
                        let active = self.config.active_profile.as_deref() == Some(key.as_str());
                        let caption = if idx < 9 {
                            format!("[{}] {}", idx + 1, profile.label)
                        } else {
                            profile.label.clone()
                        };
                        if pill_button(
                            ui,
                            &caption,
                            active,
                            palette.accent,
                            palette.accent_fg,
                            &palette,
                        )
                        .clicked()
                        {
                            commands.push(UiCommand::ApplyProfile(key.clone()));
                        }
                    }

                    if ui
                        .small_button("+ New")
                        .on_hover_text("Snapshot current setup as a new profile")
                        .clicked()
                    {
                        self.tab = ActiveTab::Profiles;
                    }
                });
            });

        // Footer bar
        egui::Panel::bottom("pipeflow_footer")
            .frame(
                egui::Frame::NONE
                    .fill(palette.panel_bg)
                    .inner_margin(egui::Margin::symmetric(14, 6))
                    .stroke(egui::Stroke::new(1.0, palette.border.gamma_multiply(0.4))),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let display_cfg = pretty_config_path(&self.config_path);
                    if let Some((msg, at)) = &self.status_toast {
                        if at.elapsed() < Duration::from_secs(5) {
                            ui.label(RichText::new(msg).size(11.5).color(palette.green));
                        } else {
                            ui.label(
                                RichText::new(&display_cfg)
                                    .monospace()
                                    .size(11.0)
                                    .color(palette.muted_fg),
                            );
                        }
                    } else {
                        ui.label(
                            RichText::new(&display_cfg)
                                .monospace()
                                .size(11.0)
                                .color(palette.muted_fg),
                        );
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new("1-9 Profile · Tab View · / Search · ? Help · q Quit")
                                .size(11.0)
                                .color(palette.muted_fg),
                        );
                    });
                });
            });

        // Main content area
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(palette.background)
                    .inner_margin(egui::Margin::symmetric(14, 12)),
            )
            .show(ui, |ui| match self.tab {
                ActiveTab::Mixer => render_mixer(
                    ui,
                    &graph,
                    &self.config,
                    &self.meters,
                    &palette,
                    &mut self.mixer_state,
                    &mut commands,
                ),
                ActiveTab::Routing => render_routing(
                    ui,
                    &graph,
                    &self.config,
                    &palette,
                    &mut self.routing_state,
                    &mut commands,
                ),
                ActiveTab::Profiles => render_profiles(
                    ui,
                    &graph,
                    &self.config,
                    &palette,
                    &mut self.profiles_state,
                    &mut commands,
                ),
            });

        // Shortcuts overlay modal
        if self.show_shortcuts {
            egui::Window::new("Keyboard Shortcuts")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(&ctx, |ui| {
                    egui::Grid::new("shortcuts_grid")
                        .num_columns(2)
                        .spacing([20.0, 6.0])
                        .show(ui, |ui| {
                            for (key, desc) in [
                                ("1 .. 9", "Apply profile in slot 1–9"),
                                ("Tab / F1–F3", "Switch between Mixer, Routing, and Profiles"),
                                ("/", "Filter active application streams"),
                                ("Double-click slider", "Reset volume to 100% (0.0 dB)"),
                                ("?", "Toggle this shortcuts help"),
                                ("q / Ctrl+Q", "Quit PipeFlow"),
                            ] {
                                ui.label(
                                    RichText::new(key)
                                        .monospace()
                                        .strong()
                                        .color(palette.accent),
                                );
                                ui.label(desc);
                                ui.end_row();
                            }
                        });
                    ui.add_space(8.0);
                    if ui.button("Close (Esc)").clicked() {
                        self.show_shortcuts = false;
                    }
                });
        }

        self.process_commands(commands);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.backend.shutdown();
    }
}

fn pretty_config_path(path: &std::path::Path) -> String {
    if let Ok(home) = std::env::var("HOME")
        && let Ok(stripped) = path.strip_prefix(&home)
    {
        return format!("~/{}", stripped.display());
    }
    path.display().to_string()
}

pub fn run_gui(config_path: PathBuf, demo: bool) -> Result<()> {
    let backend = if demo {
        GuiBackend::Demo {
            mock: MockAudioBackend::demo_fixture(),
            started: Instant::now(),
        }
    } else {
        let pw = PipeWireBackend::connect().context(
            "could not connect to PipeWire (try `pipeflow --demo` to preview without PipeWire)",
        )?;
        GuiBackend::Live(pw)
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("pipeflow")
            .with_title(if demo { "PipeFlow (Demo)" } else { "PipeFlow" })
            .with_inner_size([1120.0, 720.0])
            .with_min_inner_size([640.0, 460.0]),
        ..Default::default()
    };

    eframe::run_native(
        "PipeFlow",
        options,
        Box::new(move |cc| Ok(Box::new(PipeflowGuiApp::new(cc, backend, config_path)))),
    )
    .map_err(|e| anyhow::anyhow!("GUI error: {e}"))
}
