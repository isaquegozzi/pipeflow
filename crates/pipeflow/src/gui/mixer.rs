use egui::{RichText, Ui};
use pipeflow_core::{AudioGraph, AudioNode, GraphAction, NodeKind, NodeState};

use crate::gui::UiCommand;
use crate::gui::widgets::{
    MeterAnimator, badge, card_frame, pill_button, stereo_vu_meter, volume_fader,
};
use crate::theme::AppPalette;

#[derive(Default)]
pub struct MixerViewState {
    pub search: String,
    pub focus_search: bool,
}

pub fn render_mixer(
    ui: &mut Ui,
    graph: &AudioGraph,
    config: &pipeflow_core::PipeflowConfig,
    meters: &MeterAnimator,
    palette: &AppPalette,
    state: &mut MixerViewState,
    commands: &mut Vec<UiCommand>,
) {
    let available_w = ui.available_width();
    let two_columns = available_w >= 860.0;

    if two_columns {
        let col_gap = 14.0;
        let left_w = (available_w - col_gap) * 0.50;
        let right_w = available_w - col_gap - left_w;

        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(left_w, ui.available_height()),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("mixer_devices_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            render_devices_column(ui, graph, meters, palette, commands);
                        });
                },
            );

            ui.add_space(col_gap);

            ui.allocate_ui_with_layout(
                egui::vec2(right_w, ui.available_height()),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("mixer_apps_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            render_apps_column(ui, graph, config, meters, palette, state, commands);
                        });
                },
            );
        });
    } else {
        egui::ScrollArea::vertical()
            .id_salt("mixer_single_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                render_apps_column(ui, graph, config, meters, palette, state, commands);
                ui.add_space(12.0);
                render_devices_column(ui, graph, meters, palette, commands);
            });
    }
}

fn render_devices_column(
    ui: &mut Ui,
    graph: &AudioGraph,
    meters: &MeterAnimator,
    palette: &AppPalette,
    commands: &mut Vec<UiCommand>,
) {
    // Outputs (Physical Sinks)
    section_header(ui, "OUTPUTS", graph.physical_sinks().len(), palette);
    ui.add_space(6.0);
    for sink in graph.physical_sinks() {
        let is_default = graph.is_default_sink(sink);
        render_device_card(ui, sink, is_default, true, meters, palette, commands);
        ui.add_space(8.0);
    }

    // Virtual Buses (when present)
    let buses = graph.virtual_buses();
    if !buses.is_empty() {
        ui.add_space(6.0);
        section_header(ui, "VIRTUAL BUSES", buses.len(), palette);
        ui.add_space(6.0);
        let phys_sinks = graph.physical_sinks();
        for bus in buses {
            render_bus_card(ui, graph, bus, &phys_sinks, meters, palette, commands);
            ui.add_space(8.0);
        }
    }

    // Inputs (Sources)
    ui.add_space(6.0);
    section_header(ui, "INPUTS", graph.sources().len(), palette);
    ui.add_space(6.0);
    for src in graph.sources() {
        let is_default = graph.is_default_source(src);
        render_device_card(ui, src, is_default, false, meters, palette, commands);
        ui.add_space(8.0);
    }
}

fn render_device_card(
    ui: &mut Ui,
    node: &AudioNode,
    is_default: bool,
    is_sink: bool,
    meters: &MeterAnimator,
    palette: &AppPalette,
    commands: &mut Vec<UiCommand>,
) {
    card_frame(palette, is_default).show(ui, |ui| {
        ui.set_width(ui.available_width());

        ui.horizontal(|ui| {
            // Default radio pill
            let def_label = if is_default {
                "★ Default"
            } else {
                "☆ Set Default"
            };
            let def_resp = pill_button(
                ui,
                def_label,
                is_default,
                palette.accent,
                palette.accent_fg,
                palette,
            );
            if def_resp.clicked() && !is_default {
                let action = if is_sink {
                    GraphAction::SetDefaultSink {
                        node_name: node.name.clone(),
                    }
                } else {
                    GraphAction::SetDefaultSource {
                        node_name: node.name.clone(),
                    }
                };
                commands.push(UiCommand::Action(action));
            }

            ui.add(
                egui::Label::new(
                    RichText::new(node.display_name())
                        .strong()
                        .size(13.5)
                        .color(palette.bright_fg),
                )
                .truncate(),
            );

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mute_label = if node.muted { "MUTED" } else { "MUTE" };
                if pill_button(
                    ui,
                    mute_label,
                    node.muted,
                    palette.red,
                    palette.accent_fg,
                    palette,
                )
                .clicked()
                {
                    commands.push(UiCommand::Action(GraphAction::SetNodeMute {
                        node_id: node.id,
                        node_name: node.name.clone(),
                        muted: !node.muted,
                    }));
                }

                if node.state == NodeState::Running {
                    badge(
                        ui,
                        "ACTIVE",
                        palette.green.gamma_multiply(0.22),
                        palette.green,
                        palette,
                    );
                }
            });
        });

        ui.add_space(6.0);
        let mut vol = node.volume;
        if volume_fader(ui, &mut vol, node.muted, palette) {
            commands.push(UiCommand::Action(GraphAction::SetNodeVolume {
                node_id: node.id,
                node_name: node.name.clone(),
                volume_cubic: vol,
            }));
        }

        ui.add_space(4.0);
        stereo_vu_meter(ui, meters.get(node.id), node.muted, palette);
    });
}

fn render_bus_card(
    ui: &mut Ui,
    graph: &AudioGraph,
    bus: &AudioNode,
    phys_sinks: &[&AudioNode],
    meters: &MeterAnimator,
    palette: &AppPalette,
    commands: &mut Vec<UiCommand>,
) {
    card_frame(palette, false).show(ui, |ui| {
        ui.set_width(ui.available_width());

        ui.horizontal(|ui| {
            let slug = bus.bus_name.as_deref().unwrap_or("bus");
            badge(
                ui,
                &format!("BUS:{slug}"),
                palette.cyan.gamma_multiply(0.24),
                palette.cyan,
                palette,
            );
            ui.add(
                egui::Label::new(
                    RichText::new(bus.display_name())
                        .strong()
                        .size(13.0)
                        .color(palette.bright_fg),
                )
                .truncate(),
            );

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mute_label = if bus.muted { "MUTED" } else { "MUTE" };
                if pill_button(
                    ui,
                    mute_label,
                    bus.muted,
                    palette.red,
                    palette.accent_fg,
                    palette,
                )
                .clicked()
                {
                    commands.push(UiCommand::Action(GraphAction::SetNodeMute {
                        node_id: bus.id,
                        node_name: bus.name.clone(),
                        muted: !bus.muted,
                    }));
                }

                let current_target = graph.virtual_bus_target(bus.id);
                let current_label = current_target
                    .map(|t| t.display_name())
                    .unwrap_or("Unlinked");
                egui::ComboBox::from_id_salt(("bus_target", bus.id))
                    .width(155.0)
                    .selected_text(format!("-> {current_label}"))
                    .show_ui(ui, |ui| {
                        for sink in phys_sinks {
                            let selected = current_target.is_some_and(|t| t.name == sink.name);
                            if ui.selectable_label(selected, sink.display_name()).clicked()
                                && !selected
                            {
                                commands.push(UiCommand::Action(GraphAction::ConnectVirtualBus {
                                    bus_node_name: bus.name.clone(),
                                    target_sink_name: sink.name.clone(),
                                }));
                            }
                        }
                    });
            });
        });

        ui.add_space(6.0);
        let mut vol = bus.volume;
        if volume_fader(ui, &mut vol, bus.muted, palette) {
            commands.push(UiCommand::Action(GraphAction::SetNodeVolume {
                node_id: bus.id,
                node_name: bus.name.clone(),
                volume_cubic: vol,
            }));
        }

        ui.add_space(4.0);
        stereo_vu_meter(ui, meters.get(bus.id), bus.muted, palette);
    });
}

fn render_apps_column(
    ui: &mut Ui,
    graph: &AudioGraph,
    config: &pipeflow_core::PipeflowConfig,
    meters: &MeterAnimator,
    palette: &AppPalette,
    state: &mut MixerViewState,
    commands: &mut Vec<UiCommand>,
) {
    let all_streams = graph.playback_streams();
    ui.horizontal(|ui| {
        section_header(ui, "APPLICATIONS", all_streams.len(), palette);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let resp = ui.add(
                egui::TextEdit::singleline(&mut state.search)
                    .desired_width(160.0)
                    .hint_text("Filter apps (/)"),
            );
            if state.focus_search {
                resp.request_focus();
                state.focus_search = false;
            }
        });
    });

    ui.add_space(6.0);

    let filter = state.search.trim().to_lowercase();
    let streams: Vec<&AudioNode> = all_streams
        .into_iter()
        .filter(|s| {
            filter.is_empty()
                || s.display_name().to_lowercase().contains(&filter)
                || s.name.to_lowercase().contains(&filter)
        })
        .collect();

    if streams.is_empty() {
        card_frame(palette, false).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add_space(12.0);
            ui.centered_and_justified(|ui| {
                let msg = if filter.is_empty() {
                    "No active application streams right now.\nPlay audio in Spotify, REAPER, Firefox, or Discord to control it here."
                } else {
                    "No streams match your filter."
                };
                ui.label(RichText::new(msg).color(palette.muted_fg));
            });
            ui.add_space(12.0);
        });
        return;
    }

    // Destination choices: virtual buses first (for quick Music/Voice separation), then physical sinks
    let mut route_targets: Vec<&AudioNode> = graph.virtual_buses();
    route_targets.extend(graph.physical_sinks());

    for stream in streams {
        let current_sink = graph.stream_output_sink(stream.id);
        let is_running = stream.state == NodeState::Running;

        card_frame(palette, false).show(ui, |ui| {
            ui.set_width(ui.available_width());

            ui.horizontal(|ui| {
                let dot_color = if stream.muted {
                    palette.red
                } else if is_running {
                    palette.green
                } else {
                    palette.muted_fg
                };
                ui.label(RichText::new("●").color(dot_color).size(11.0));

                ui.add(
                    egui::Label::new(
                        RichText::new(stream.display_name())
                            .strong()
                            .size(13.5)
                            .color(palette.bright_fg),
                    )
                    .truncate(),
                );

                if let Some(media) = stream
                    .media_name
                    .as_deref()
                    .filter(|m| !m.is_empty() && *m != stream.display_name())
                {
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("· {media}"))
                                .size(11.5)
                                .color(palette.muted_fg),
                        )
                        .truncate(),
                    );
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mute_label = if stream.muted { "MUTED" } else { "MUTE" };
                    if pill_button(
                        ui,
                        mute_label,
                        stream.muted,
                        palette.red,
                        palette.accent_fg,
                        palette,
                    )
                    .clicked()
                    {
                        commands.push(UiCommand::Action(GraphAction::SetNodeMute {
                            node_id: stream.id,
                            node_name: stream.display_name().to_string(),
                            muted: !stream.muted,
                        }));
                    }

                    // Pin persistent routing rule button
                    if let Some(target) = current_sink {
                        let target_spec = if target.kind == NodeKind::VirtualSink {
                            target
                                .bus_name
                                .as_deref()
                                .map(|b| format!("bus:{b}"))
                                .unwrap_or_else(|| target.name.clone())
                        } else {
                            target.name.clone()
                        };
                        if ui
                            .small_button("Pin")
                            .on_hover_text(format!(
                                "Save persistent rule: {} -> {}",
                                stream.display_name(),
                                target.display_name()
                            ))
                            .clicked()
                        {
                            commands.push(UiCommand::SaveRule {
                                app: stream.display_name().to_string(),
                                target: target_spec,
                            });
                        }
                    }

                    // Quick output selector dropdown
                    let selected_label = current_sink
                        .map(|n| n.display_name())
                        .unwrap_or("Default Output");
                    egui::ComboBox::from_id_salt(("stream_route", stream.id))
                        .width(165.0)
                        .selected_text(selected_label)
                        .show_ui(ui, |ui| {
                            for target in &route_targets {
                                let selected = current_sink.is_some_and(|c| c.id == target.id);
                                let item_label = if target.kind == NodeKind::VirtualSink {
                                    format!("[Bus] {}", target.display_name())
                                } else {
                                    target.display_name().to_string()
                                };
                                if ui.selectable_label(selected, item_label).clicked() && !selected
                                {
                                    commands.push(UiCommand::Action(GraphAction::RouteStream {
                                        stream_id: stream.id,
                                        stream_name: stream.display_name().to_string(),
                                        target_sink_id: Some(target.id),
                                        target_sink_name: target.name.clone(),
                                        target_sink_serial: Some(target.serial),
                                    }));
                                }
                            }
                        });
                });
            });

            ui.add_space(6.0);
            let mut vol = stream.volume;
            if volume_fader(ui, &mut vol, stream.muted, palette) {
                commands.push(UiCommand::Action(GraphAction::SetNodeVolume {
                    node_id: stream.id,
                    node_name: stream.display_name().to_string(),
                    volume_cubic: vol,
                }));
            }

            ui.add_space(4.0);
            stereo_vu_meter(ui, meters.get(stream.id), stream.muted, palette);
        });
        ui.add_space(8.0);
    }

    // Compact summary of active persistent routing rules
    let enabled_rules: Vec<_> = config.routing_rules.iter().filter(|r| r.enabled).collect();
    if !enabled_rules.is_empty() {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            section_header(ui, "AUTO-ROUTING RULES", enabled_rules.len(), palette);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("Manage →").clicked() {
                    commands.push(UiCommand::OpenRoutingTab);
                }
            });
        });
        ui.add_space(6.0);
        card_frame(palette, false).show(ui, |ui| {
            ui.set_width(ui.available_width());
            for rule in enabled_rules {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(&rule.app)
                            .monospace()
                            .size(12.0)
                            .color(palette.bright_fg),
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
                });
                ui.add_space(3.0);
            }
        });
    }
}

fn section_header(ui: &mut Ui, title: &str, count: usize, palette: &AppPalette) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(title)
                .strong()
                .size(11.5)
                .color(palette.muted_fg),
        );
        badge(
            ui,
            &count.to_string(),
            palette.selection,
            palette.foreground,
            palette,
        );
    });
}
