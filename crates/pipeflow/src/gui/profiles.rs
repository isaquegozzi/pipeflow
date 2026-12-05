use egui::{RichText, Ui};
use pipeflow_core::{AudioGraph, PipeflowConfig, ProfilePlanner, format_percent};

use crate::gui::UiCommand;
use crate::gui::widgets::{badge, card_frame, pill_button};
use crate::theme::AppPalette;

#[derive(Default)]
pub struct ProfilesViewState {
    pub selected_key: Option<String>,
    pub snapshot_slug: String,
    pub snapshot_label: String,
    pub snapshot_quantum: u32,
    pub show_dry_run: bool,
}

pub fn render_profiles(
    ui: &mut Ui,
    graph: &AudioGraph,
    config: &PipeflowConfig,
    palette: &AppPalette,
    state: &mut ProfilesViewState,
    commands: &mut Vec<UiCommand>,
) {
    // Keep selection valid
    if state
        .selected_key
        .as_deref()
        .is_none_or(|k| !config.profiles.contains_key(k))
    {
        state.selected_key = config
            .active_profile
            .clone()
            .filter(|k| config.profiles.contains_key(k))
            .or_else(|| config.profiles.keys().next().cloned());
    }

    let avail = ui.available_width();
    let left_w = (avail * 0.36).clamp(240.0, 340.0);

    ui.horizontal_top(|ui| {
        // Left pane: Profile list + Snapshot creator
        ui.allocate_ui_with_layout(
            egui::vec2(left_w, ui.available_height()),
            egui::Layout::top_down(egui::Align::LEFT),
            |ui| {
                ui.label(
                    RichText::new("SAVED PROFILES")
                        .strong()
                        .size(11.5)
                        .color(palette.muted_fg),
                );
                ui.add_space(6.0);

                for (idx, (key, profile)) in config.profiles.iter().enumerate() {
                    let is_active = config.active_profile.as_deref() == Some(key.as_str());
                    let is_selected = state.selected_key.as_deref() == Some(key.as_str());

                    card_frame(palette, is_selected).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            if idx < 9 {
                                badge(
                                    ui,
                                    &format!("{}", idx + 1),
                                    if is_active { palette.accent } else { palette.selection },
                                    if is_active { palette.accent_fg } else { palette.foreground },
                                    palette,
                                );
                            }
                            let label_resp = ui.selectable_label(
                                is_selected,
                                RichText::new(&profile.label)
                                    .strong()
                                    .color(palette.bright_fg),
                            );
                            if label_resp.clicked() {
                                state.selected_key = Some(key.clone());
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if pill_button(
                                        ui,
                                        if is_active { "Active" } else { "Apply" },
                                        is_active,
                                        palette.accent,
                                        palette.accent_fg,
                                        palette,
                                    )
                                    .clicked()
                                    {
                                        commands.push(UiCommand::ApplyProfile(key.clone()));
                                    }
                                },
                            );
                        });
                        if let Some(q) = profile.clock_quantum.filter(|&q| q > 0) {
                            ui.add_space(3.0);
                            ui.label(
                                RichText::new(format!("Low-latency clock: {q} samples"))
                                    .monospace()
                                    .size(11.0)
                                    .color(palette.cyan),
                            );
                        }
                    });
                    ui.add_space(6.0);
                }

                ui.add_space(8.0);
                card_frame(palette, false).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new("Snapshot Current Setup")
                            .strong()
                            .size(13.0)
                            .color(palette.bright_fg),
                    );
                    ui.add_space(6.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut state.snapshot_slug)
                            .desired_width(ui.available_width())
                            .hint_text("id (e.g. studio-night)"),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut state.snapshot_label)
                            .desired_width(ui.available_width())
                            .hint_text("Display label (e.g. Estúdio Noite)"),
                    );
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Quantum:").size(11.5).color(palette.muted_fg));
                        for (q, txt) in [(0, "Auto"), (64, "64"), (128, "128"), (256, "256")] {
                            if pill_button(
                                ui,
                                txt,
                                state.snapshot_quantum == q,
                                palette.cyan,
                                palette.accent_fg,
                                palette,
                            )
                            .clicked()
                            {
                                state.snapshot_quantum = q;
                            }
                        }
                    });
                    ui.add_space(8.0);
                    if pill_button(
                        ui,
                        "+ Save Snapshot",
                        true,
                        palette.accent,
                        palette.accent_fg,
                        palette,
                    )
                    .clicked()
                    {
                        let slug = state
                            .snapshot_slug
                            .trim()
                            .to_lowercase()
                            .replace(' ', "-");
                        if !slug.is_empty() {
                            let label = if state.snapshot_label.trim().is_empty() {
                                slug.clone()
                            } else {
                                state.snapshot_label.trim().to_string()
                            };
                            commands.push(UiCommand::SnapshotProfile {
                                key: slug.clone(),
                                label,
                                quantum: (state.snapshot_quantum > 0)
                                    .then_some(state.snapshot_quantum),
                            });
                            state.selected_key = Some(slug);
                            state.snapshot_slug.clear();
                            state.snapshot_label.clear();
                        }
                    }
                });
            },
        );

        ui.add_space(14.0);

        // Right pane: Profile detail, dry-run preview, & Hyprland/Waybar integration snippet
        egui::ScrollArea::vertical()
            .id_salt("profile_detail_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let Some(key) = state.selected_key.clone() else {
                    card_frame(palette, false).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new("Select a profile on the left or create a snapshot of your current audio devices.")
                                .color(palette.muted_fg),
                        );
                    });
                    return;
                };
                let Some(profile) = config.profiles.get(&key) else {
                    return;
                };

                card_frame(palette, false).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(&profile.label)
                                .strong()
                                .size(16.0)
                                .color(palette.bright_fg),
                        );
                        badge(
                            ui,
                            &key,
                            palette.selection,
                            palette.muted_fg,
                            palette,
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Delete").clicked() {
                                commands.push(UiCommand::DeleteProfile(key.clone()));
                            }
                            if pill_button(
                                ui,
                                "Apply Profile",
                                true,
                                palette.accent,
                                palette.accent_fg,
                                palette,
                            )
                            .clicked()
                            {
                                commands.push(UiCommand::ApplyProfile(key.clone()));
                            }
                        });
                    });

                    ui.add_space(10.0);
                    egui::Grid::new("profile_details_grid")
                        .num_columns(2)
                        .spacing([14.0, 6.0])
                        .show(ui, |ui| {
                            ui.label(RichText::new("Output fallback chain").color(palette.muted_fg));
                            ui.label(
                                RichText::new(if profile.default_sink.is_empty() {
                                    "(keep current)".to_string()
                                } else {
                                    profile.default_sink.join("  →  ")
                                })
                                .monospace()
                                .size(11.5)
                                .color(palette.bright_fg),
                            );
                            ui.end_row();

                            ui.label(RichText::new("Input fallback chain").color(palette.muted_fg));
                            ui.label(
                                RichText::new(if profile.default_source.is_empty() {
                                    "(keep current)".to_string()
                                } else {
                                    profile.default_source.join("  →  ")
                                })
                                .monospace()
                                .size(11.5)
                                .color(palette.bright_fg),
                            );
                            ui.end_row();

                            ui.label(RichText::new("Target volumes").color(palette.muted_fg));
                            let sink_v = profile
                                .sink_volume
                                .map(format_percent)
                                .unwrap_or_else(|| "keep".to_string());
                            let src_v = profile
                                .source_volume
                                .map(format_percent)
                                .unwrap_or_else(|| "keep".to_string());
                            ui.label(
                                RichText::new(format!("Output: {sink_v}   ·   Input: {src_v}"))
                                    .monospace()
                                    .size(11.5),
                            );
                            ui.end_row();

                            ui.label(RichText::new("PipeWire clock").color(palette.muted_fg));
                            let q_str = match profile.clock_quantum {
                                Some(0) => "Auto (reset force-quantum)".to_string(),
                                Some(q) => format!("{q} samples"),
                                None => "Unchanged".to_string(),
                            };
                            ui.label(RichText::new(q_str).monospace().size(11.5).color(palette.cyan));
                            ui.end_row();

                            if !profile.mute_apps.is_empty() || !profile.unmute_apps.is_empty() {
                                ui.label(RichText::new("App mute rules").color(palette.muted_fg));
                                ui.label(
                                    RichText::new(format!(
                                        "Mute: [{}]   Unmute: [{}]",
                                        profile.mute_apps.join(", "),
                                        profile.unmute_apps.join(", ")
                                    ))
                                    .monospace()
                                    .size(11.5),
                                );
                                ui.end_row();
                            }
                        });

                    ui.add_space(10.0);
                    ui.checkbox(&mut state.show_dry_run, "Show live action plan preview (dry-run)");
                    if state.show_dry_run
                        && let Ok(plan) = ProfilePlanner::plan_profile(graph, config, &key)
                    {
                        ui.add_space(4.0);
                        egui::Frame::NONE
                            .fill(palette.recessed_bg)
                            .corner_radius(palette.small_radius())
                            .inner_margin(8.0)
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                if plan.is_empty() {
                                    ui.label(
                                        RichText::new("Already matches current PipeWire state (0 actions).")
                                            .monospace()
                                            .size(11.5)
                                            .color(palette.green),
                                    );
                                } else {
                                    for act in &plan.actions {
                                        ui.label(
                                            RichText::new(format!("• {act:?}"))
                                                .monospace()
                                                .size(11.0)
                                                .color(palette.foreground),
                                        );
                                    }
                                }
                            });
                    }
                });

                ui.add_space(12.0);

                // Hyprland & CLI integration card
                card_frame(palette, false).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let hypr_snippet = format!(
                        "bind = SUPER ALT, 1, exec, pipeflow profile apply {key}"
                    );
                    let cli_snippet = format!("pipeflow profile apply {key}");

                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Hyprland & Status Bar Integration")
                                .strong()
                                .size(13.5)
                                .color(palette.bright_fg),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Copy Hyprland Bind").clicked() {
                                ui.ctx().copy_text(hypr_snippet.clone());
                                commands.push(UiCommand::Toast(
                                    "Copied Hyprland keybind snippet to clipboard".to_string(),
                                ));
                            }
                        });
                    });
                    ui.add_space(6.0);
                    egui::Frame::NONE
                        .fill(palette.recessed_bg)
                        .corner_radius(palette.small_radius())
                        .inner_margin(8.0)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(&hypr_snippet)
                                    .monospace()
                                    .size(11.5)
                                    .color(palette.accent),
                            );
                            ui.label(
                                RichText::new(format!("# CLI: {cli_snippet}"))
                                    .monospace()
                                    .size(11.0)
                                    .color(palette.muted_fg),
                            );
                            ui.label(
                                RichText::new("# Waybar JSON: pipeflow profile current --json")
                                    .monospace()
                                    .size(11.0)
                                    .color(palette.muted_fg),
                            );
                        });
                });
            });
    });
}
