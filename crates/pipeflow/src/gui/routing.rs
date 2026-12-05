use egui::{RichText, Ui};
use pipeflow_core::{AudioGraph, PipeflowConfig};

use crate::gui::UiCommand;
use crate::gui::widgets::{badge, card_frame, pill_button};
use crate::theme::AppPalette;

pub struct RoutingViewState {
    pub new_bus_name: String,
    pub new_bus_desc: String,
    pub new_bus_target: String,
    pub new_rule_app: String,
    pub new_rule_target: String,
}

impl Default for RoutingViewState {
    fn default() -> Self {
        Self {
            new_bus_name: String::new(),
            new_bus_desc: String::new(),
            new_bus_target: "@default".to_string(),
            new_rule_app: String::new(),
            new_rule_target: "bus:music".to_string(),
        }
    }
}

pub fn render_routing(
    ui: &mut Ui,
    graph: &AudioGraph,
    config: &PipeflowConfig,
    palette: &AppPalette,
    state: &mut RoutingViewState,
    commands: &mut Vec<UiCommand>,
) {
    egui::ScrollArea::vertical()
        .id_salt("routing_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // Top summary / quick actions bar
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("SIMPLIFIED AUDIO ROUTING & VIRTUAL BUSES")
                        .strong()
                        .size(12.0)
                        .color(palette.muted_fg),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if pill_button(
                        ui,
                        "Apply All Rules",
                        true,
                        palette.accent,
                        palette.accent_fg,
                        palette,
                    )
                    .clicked()
                    {
                        commands.push(UiCommand::ApplyAllRules);
                    }
                    if pill_button(
                        ui,
                        "Sync Virtual Buses",
                        false,
                        palette.cyan,
                        palette.accent_fg,
                        palette,
                    )
                    .clicked()
                    {
                        commands.push(UiCommand::SyncBuses);
                    }
                });
            });

            ui.add_space(8.0);
            ui.label(
                RichText::new(
                    "Separate Music, Voice, or DAW feeds without tangled patchbay wires. Virtual buses follow your active profile output when set to @default.",
                )
                .size(12.0)
                .color(palette.muted_fg),
            );
            ui.add_space(12.0);

            // Section 1: Virtual Buses
            card_frame(palette, false).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Virtual Buses")
                            .strong()
                            .size(14.0)
                            .color(palette.bright_fg),
                    );
                    badge(
                        ui,
                        &format!("{} active", graph.virtual_buses().len()),
                        palette.cyan.gamma_multiply(0.22),
                        palette.cyan,
                        palette,
                    );
                });
                ui.add_space(8.0);

                // Configured + live buses list
                let phys_sinks = graph.physical_sinks();
                if config.virtual_buses.is_empty() && graph.virtual_buses().is_empty() {
                    ui.label(
                        RichText::new("No virtual buses yet. Create 'music' and 'voice' below to separate playback.")
                            .color(palette.muted_fg),
                    );
                } else {
                    for bus_cfg in &config.virtual_buses {
                        let live = graph.bus_by_name(&bus_cfg.name);
                        let live_target = live
                            .and_then(|b| graph.virtual_bus_target(b.id))
                            .map(|t| t.display_name().to_string());

                        ui.horizontal(|ui| {
                            badge(
                                ui,
                                &format!("bus:{}", bus_cfg.name),
                                palette.cyan.gamma_multiply(0.24),
                                palette.cyan,
                                palette,
                            );
                            ui.label(
                                RichText::new(&bus_cfg.description)
                                    .strong()
                                    .color(palette.bright_fg),
                            );
                            ui.label(
                                RichText::new(format!("-> {}", bus_cfg.target_sink))
                                    .monospace()
                                    .size(11.5)
                                    .color(palette.muted_fg),
                            );
                            if let Some(target_name) = live_target {
                                badge(
                                    ui,
                                    &format!("LIVE -> {target_name}"),
                                    palette.green.gamma_multiply(0.20),
                                    palette.green,
                                    palette,
                                );
                            } else if live.is_some() {
                                badge(
                                    ui,
                                    "LIVE (unlinked)",
                                    palette.yellow.gamma_multiply(0.20),
                                    palette.yellow,
                                    palette,
                                );
                            } else {
                                badge(
                                    ui,
                                    "OFFLINE",
                                    palette.selection,
                                    palette.muted_fg,
                                    palette,
                                );
                            }

                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("Remove").clicked() {
                                    commands.push(UiCommand::RemoveBus {
                                        name: bus_cfg.name.clone(),
                                    });
                                }
                            });
                        });
                        ui.add_space(4.0);
                    }
                }

                ui.separator();
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("New bus:").size(12.0).color(palette.muted_fg));
                    ui.add(
                        egui::TextEdit::singleline(&mut state.new_bus_name)
                            .desired_width(110.0)
                            .hint_text("slug (e.g. music)"),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut state.new_bus_desc)
                            .desired_width(170.0)
                            .hint_text("PipeFlow: Music"),
                    );
                    egui::ComboBox::from_id_salt("new_bus_target_combo")
                        .width(170.0)
                        .selected_text(&state.new_bus_target)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut state.new_bus_target,
                                "@default".to_string(),
                                "@default (follow profile)",
                            );
                            for sink in &phys_sinks {
                                ui.selectable_value(
                                    &mut state.new_bus_target,
                                    sink.name.clone(),
                                    sink.display_name(),
                                );
                            }
                        });

                    if pill_button(
                        ui,
                        "+ Create Bus",
                        true,
                        palette.accent,
                        palette.accent_fg,
                        palette,
                    )
                    .clicked()
                    {
                        let slug = state.new_bus_name.trim().to_lowercase();
                        if !slug.is_empty() {
                            let desc = if state.new_bus_desc.trim().is_empty() {
                                format!("PipeFlow: {slug}")
                            } else {
                                state.new_bus_desc.trim().to_string()
                            };
                            commands.push(UiCommand::CreateBus {
                                name: slug,
                                description: desc,
                                target_sink: state.new_bus_target.clone(),
                            });
                            state.new_bus_name.clear();
                            state.new_bus_desc.clear();
                        }
                    }
                });
            });

            ui.add_space(12.0);

            // Section 2: Persistent Routing Rules
            card_frame(palette, false).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Persistent App Routing Rules")
                            .strong()
                            .size(14.0)
                            .color(palette.bright_fg),
                    );
                    badge(
                        ui,
                        &format!("{} rules", config.routing_rules.len()),
                        palette.selection,
                        palette.foreground,
                        palette,
                    );
                });
                ui.add_space(8.0);

                if config.routing_rules.is_empty() {
                    ui.label(
                        RichText::new("No rules saved yet. Add a pattern like 'Spotify -> bus:music' or 'Discord|WebRTC* -> bus:voice'.")
                            .color(palette.muted_fg),
                    );
                } else {
                    for (idx, rule) in config.routing_rules.iter().enumerate() {
                        ui.horizontal(|ui| {
                            let mut enabled = rule.enabled;
                            if ui.checkbox(&mut enabled, "").changed() {
                                commands.push(UiCommand::ToggleRule { index: idx, enabled });
                            }
                            ui.label(
                                RichText::new(&rule.app)
                                    .monospace()
                                    .strong()
                                    .color(if rule.enabled {
                                        palette.bright_fg
                                    } else {
                                        palette.muted_fg
                                    }),
                            );
                            ui.label(RichText::new("→").color(palette.accent));
                            badge(
                                ui,
                                &rule.target,
                                if rule.target.starts_with("bus:") {
                                    palette.cyan.gamma_multiply(0.22)
                                } else {
                                    palette.selection
                                },
                                if rule.target.starts_with("bus:") {
                                    palette.cyan
                                } else {
                                    palette.foreground
                                },
                                palette,
                            );

                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("Delete").clicked() {
                                    commands.push(UiCommand::DeleteRule { index: idx });
                                }
                            });
                        });
                        ui.add_space(4.0);
                    }
                }

                ui.separator();
                ui.add_space(4.0);

                // Quick targets for rule builder
                let mut target_choices: Vec<(String, String)> = config
                    .virtual_buses
                    .iter()
                    .map(|b| (format!("bus:{}", b.name), format!("bus:{} ({})", b.name, b.description)))
                    .collect();
                target_choices.push(("@default".to_string(), "@default (active output)".to_string()));
                for sink in graph.physical_sinks() {
                    target_choices.push((sink.name.clone(), sink.display_name().to_string()));
                }

                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("New rule:").size(12.0).color(palette.muted_fg));
                    ui.add(
                        egui::TextEdit::singleline(&mut state.new_rule_app)
                            .desired_width(175.0)
                            .hint_text("Spotify or Discord|WebRTC*"),
                    );
                    ui.label(RichText::new("→").color(palette.accent));
                    egui::ComboBox::from_id_salt("new_rule_target_combo")
                        .width(210.0)
                        .selected_text(&state.new_rule_target)
                        .show_ui(ui, |ui| {
                            for (val, lbl) in &target_choices {
                                ui.selectable_value(&mut state.new_rule_target, val.clone(), lbl);
                            }
                        });

                    if pill_button(
                        ui,
                        "+ Add Rule",
                        true,
                        palette.accent,
                        palette.accent_fg,
                        palette,
                    )
                    .clicked()
                    {
                        let app = state.new_rule_app.trim().to_string();
                        if !app.is_empty() {
                            commands.push(UiCommand::SaveRule {
                                app,
                                target: state.new_rule_target.clone(),
                            });
                            state.new_rule_app.clear();
                        }
                    }
                });
            });

            // Section 3: Live Routing Flow Overview
            let streams = graph.playback_streams();
            if !streams.is_empty() {
                ui.add_space(12.0);
                card_frame(palette, false).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new("Live Signal Flow")
                            .strong()
                            .size(14.0)
                            .color(palette.bright_fg),
                    );
                    ui.add_space(6.0);
                    for stream in streams {
                        let hop1 = graph.stream_output_sink(stream.id);
                        let hop2 = hop1.and_then(|s| {
                            if s.is_pipeflow_bus {
                                graph.virtual_bus_target(s.id)
                            } else {
                                None
                            }
                        });
                        ui.horizontal(|ui| {
                            badge(
                                ui,
                                stream.display_name(),
                                palette.selection,
                                palette.bright_fg,
                                palette,
                            );
                            ui.label(RichText::new("──▶").color(palette.muted_fg));
                            if let Some(s1) = hop1 {
                                let (bg, fg) = if s1.is_pipeflow_bus {
                                    (palette.cyan.gamma_multiply(0.24), palette.cyan)
                                } else {
                                    (palette.accent.gamma_multiply(0.22), palette.accent)
                                };
                                badge(ui, s1.display_name(), bg, fg, palette);
                            } else {
                                badge(ui, "unrouted", palette.selection, palette.muted_fg, palette);
                            }
                            if let Some(s2) = hop2 {
                                ui.label(RichText::new("──▶").color(palette.muted_fg));
                                badge(
                                    ui,
                                    s2.display_name(),
                                    palette.accent.gamma_multiply(0.22),
                                    palette.accent,
                                    palette,
                                );
                            }
                        });
                        ui.add_space(3.0);
                    }
                });
            }
        });
}
