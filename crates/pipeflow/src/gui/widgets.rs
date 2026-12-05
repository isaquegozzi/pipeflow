use std::collections::HashMap;
use std::time::Instant;

use egui::{Align2, Color32, CornerRadius, FontId, Pos2, Rect, Response, Sense, Stroke, Ui, Vec2};
use pipeflow_core::{MAX_UI_VOLUME, MeterReading, NodeId, format_db, format_percent};

use crate::theme::AppPalette;

/// Smoothed stereo peak + peak-hold state for fluid 60fps VU meters.
#[derive(Debug, Default)]
pub struct MeterAnimator {
    channels: HashMap<NodeId, SmoothedMeter>,
    last_tick: Option<Instant>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SmoothedMeter {
    pub level_l: f32,
    pub level_r: f32,
    pub rms_l: f32,
    pub rms_r: f32,
    pub hold_l: f32,
    pub hold_r: f32,
    pub hold_age_l: f32,
    pub hold_age_r: f32,
}

impl MeterAnimator {
    pub fn update(&mut self, readings: &std::collections::BTreeMap<NodeId, MeterReading>) {
        let now = Instant::now();
        let dt = self
            .last_tick
            .map(|t| now.duration_since(t).as_secs_f32().clamp(0.001, 0.1))
            .unwrap_or(0.016);
        self.last_tick = Some(now);

        let fall_rate = 1.65 * dt;
        let hold_fall_rate = 0.55 * dt;

        // Decay existing channels first
        for m in self.channels.values_mut() {
            m.level_l = (m.level_l - fall_rate).max(0.0);
            m.level_r = (m.level_r - fall_rate).max(0.0);
            m.rms_l = (m.rms_l - fall_rate).max(0.0);
            m.rms_r = (m.rms_r - fall_rate).max(0.0);

            m.hold_age_l += dt;
            if m.hold_age_l > 0.65 {
                m.hold_l = (m.hold_l - hold_fall_rate).max(m.level_l);
            }
            m.hold_age_r += dt;
            if m.hold_age_r > 0.65 {
                m.hold_r = (m.hold_r - hold_fall_rate).max(m.level_r);
            }
        }

        // Apply fresh readings with instantaneous attack
        for (&id, r) in readings {
            let entry = self.channels.entry(id).or_default();
            let pl = meter_curve(r.peak_l);
            let pr = meter_curve(r.peak_r);
            let rl = meter_curve(r.rms_l);
            let rr = meter_curve(r.rms_r);

            if pl >= entry.level_l {
                entry.level_l = pl;
            }
            if pr >= entry.level_r {
                entry.level_r = pr;
            }
            if rl >= entry.rms_l {
                entry.rms_l = rl;
            }
            if rr >= entry.rms_r {
                entry.rms_r = rr;
            }
            if pl >= entry.hold_l {
                entry.hold_l = pl;
                entry.hold_age_l = 0.0;
            }
            if pr >= entry.hold_r {
                entry.hold_r = pr;
                entry.hold_age_r = 0.0;
            }
        }
    }

    pub fn get(&self, id: NodeId) -> SmoothedMeter {
        self.channels.get(&id).copied().unwrap_or_default()
    }
}

/// Perceptual dBFS-to-meter mapping (`-54 dB .. 0 dB` -> `0.0 .. 1.0`).
fn meter_curve(linear_peak: f32) -> f32 {
    if linear_peak <= 1e-4 {
        return 0.0;
    }
    let db = 20.0 * linear_peak.min(1.0).log10();
    ((db + 54.0) / 54.0).clamp(0.0, 1.0)
}

/// Studio-style dual stereo L/R VU meter bar with green/yellow/red zones and peak-hold ticks.
pub fn stereo_vu_meter(ui: &mut Ui, meter: SmoothedMeter, muted: bool, palette: &AppPalette) {
    let desired = Vec2::new(ui.available_width().max(120.0), 12.0);
    let (rect, _resp) = ui.allocate_exact_size(desired, Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }

    let painter = ui.painter();
    let bar_h = 4.0;
    let gap = 2.0;
    let top_rect = Rect::from_min_size(rect.min, Vec2::new(rect.width(), bar_h));
    let bot_rect = Rect::from_min_size(
        Pos2::new(rect.min.x, rect.min.y + bar_h + gap),
        Vec2::new(rect.width(), bar_h),
    );

    draw_meter_lane(
        painter,
        top_rect,
        meter.level_l,
        meter.hold_l,
        muted,
        palette,
    );
    draw_meter_lane(
        painter,
        bot_rect,
        meter.level_r,
        meter.hold_r,
        muted,
        palette,
    );

    // Subtle dB scale ticks at -24 dB, -12 dB, -6 dB
    for frac in [0.555_f32, 0.777, 0.888] {
        let x = rect.min.x + rect.width() * frac;
        painter.line_segment(
            [Pos2::new(x, rect.min.y), Pos2::new(x, rect.max.y)],
            Stroke::new(1.0, palette.background.gamma_multiply(0.55)),
        );
    }
}

fn draw_meter_lane(
    painter: &egui::Painter,
    rect: Rect,
    level: f32,
    hold: f32,
    muted: bool,
    palette: &AppPalette,
) {
    let r = CornerRadius::same(2);
    painter.rect_filled(rect, r, palette.recessed_bg);

    if level > 0.004 {
        let fill_w = (rect.width() * level.clamp(0.0, 1.0)).max(2.0);
        let green_end = rect.width() * 0.72;
        let yellow_end = rect.width() * 0.90;

        let base_green = if muted {
            palette.muted_fg
        } else {
            palette.green
        };
        let base_yellow = if muted {
            palette.muted_fg
        } else {
            palette.yellow
        };
        let base_red = if muted { palette.muted_fg } else { palette.red };

        // Green segment
        let w1 = fill_w.min(green_end);
        if w1 > 0.0 {
            painter.rect_filled(
                Rect::from_min_size(rect.min, Vec2::new(w1, rect.height())),
                r,
                base_green,
            );
        }
        // Yellow segment
        if fill_w > green_end {
            let w2 = (fill_w - green_end).min(yellow_end - green_end);
            painter.rect_filled(
                Rect::from_min_size(
                    Pos2::new(rect.min.x + green_end, rect.min.y),
                    Vec2::new(w2, rect.height()),
                ),
                CornerRadius::ZERO,
                base_yellow,
            );
        }
        // Red clip zone
        if fill_w > yellow_end {
            let w3 = fill_w - yellow_end;
            painter.rect_filled(
                Rect::from_min_size(
                    Pos2::new(rect.min.x + yellow_end, rect.min.y),
                    Vec2::new(w3, rect.height()),
                ),
                CornerRadius::ZERO,
                base_red,
            );
        }
    }

    // Peak hold tick
    if hold > 0.02 && !muted {
        let hx = rect.min.x + rect.width() * hold.clamp(0.0, 1.0);
        let tick_color = if hold > 0.90 {
            palette.red
        } else if hold > 0.72 {
            palette.yellow
        } else {
            palette.bright_fg
        };
        painter.line_segment(
            [Pos2::new(hx, rect.min.y), Pos2::new(hx, rect.max.y)],
            Stroke::new(1.8, tick_color),
        );
    }
}

/// Sleek precision volume fader (`0%..=150%`) with unity-gain (`100%`) tick mark,
/// double-click reset to `100%`, and crisp `%` + `dB` readout.
pub fn volume_fader(ui: &mut Ui, volume: &mut f32, muted: bool, palette: &AppPalette) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        let readout_w = 104.0;
        let slider_w = (ui.available_width() - readout_w - 8.0).max(110.0);
        let desired = Vec2::new(slider_w, 22.0);
        let (rect, response) = ui.allocate_exact_size(desired, Sense::click_and_drag());

        if response.double_clicked() {
            *volume = 1.0;
            changed = true;
        } else if (response.dragged() || response.clicked())
            && let Some(pos) = response.interact_pointer_pos()
        {
            let frac = ((pos.x - rect.min.x) / rect.width()).clamp(0.0, 1.0);
            let next = (frac * MAX_UI_VOLUME * 100.0).round() / 100.0;
            if (next - *volume).abs() > 0.004 {
                *volume = next;
                changed = true;
            }
        }

        if ui.is_rect_visible(rect) {
            let painter = ui.painter();
            let cy = rect.center().y;
            let track_h = 6.0;
            let track_rect = Rect::from_min_max(
                Pos2::new(rect.min.x, cy - track_h * 0.5),
                Pos2::new(rect.max.x, cy + track_h * 0.5),
            );
            painter.rect_filled(track_rect, CornerRadius::same(3), palette.recessed_bg);

            // Unity gain (100%) marker tick
            let unity_x = rect.min.x + rect.width() * (1.0 / MAX_UI_VOLUME);
            painter.line_segment(
                [
                    Pos2::new(unity_x, rect.min.y + 2.0),
                    Pos2::new(unity_x, rect.max.y - 2.0),
                ],
                Stroke::new(1.0, palette.muted_fg),
            );

            let norm = (*volume / MAX_UI_VOLUME).clamp(0.0, 1.0);
            let fill_x = rect.min.x + rect.width() * norm;
            let fill_color = if muted {
                palette.muted_fg
            } else if *volume > 1.01 {
                palette.yellow
            } else {
                palette.accent
            };

            if fill_x > rect.min.x + 1.0 {
                painter.rect_filled(
                    Rect::from_min_max(track_rect.min, Pos2::new(fill_x, track_rect.max.y)),
                    CornerRadius::same(3),
                    fill_color,
                );
            }

            // Thumb
            let thumb_r = if response.hovered() || response.dragged() {
                7.0
            } else {
                5.5
            };
            painter.circle(
                Pos2::new(fill_x, cy),
                thumb_r,
                palette.bright_fg,
                Stroke::new(1.5, fill_color),
            );
        }

        response.on_hover_text("Drag to adjust volume · Double-click to reset to 100% (0.0 dB)");

        ui.add_space(4.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                egui::RichText::new(format_db(*volume))
                    .monospace()
                    .size(11.0)
                    .color(palette.muted_fg),
            );
            ui.label(
                egui::RichText::new(format!("{:>4}", format_percent(*volume)))
                    .monospace()
                    .strong()
                    .size(12.5)
                    .color(if muted {
                        palette.muted_fg
                    } else if *volume > 1.01 {
                        palette.yellow
                    } else {
                        palette.bright_fg
                    }),
            );
        });
    });
    changed
}

/// Compact pill button for Mute/Unmute, Profile selector, or Default toggle.
pub fn pill_button(
    ui: &mut Ui,
    label: &str,
    active: bool,
    active_bg: Color32,
    active_fg: Color32,
    palette: &AppPalette,
) -> Response {
    let fill = if active { active_bg } else { palette.card_bg };
    let text_color = if active {
        active_fg
    } else {
        palette.foreground
    };
    let stroke_color = if active {
        active_bg
    } else {
        palette.border.gamma_multiply(0.85)
    };

    let btn = egui::Button::new(
        egui::RichText::new(label)
            .color(text_color)
            .size(12.0)
            .strong(),
    )
    .fill(fill)
    .stroke(Stroke::new(1.0, stroke_color))
    .corner_radius(palette.small_radius());
    ui.add(btn)
}

/// Crisp small status chip (e.g. `48 kHz · 128 · 2.7 ms` or `RUNNING`).
pub fn badge(ui: &mut Ui, text: &str, bg: Color32, fg: Color32, palette: &AppPalette) {
    let padding = Vec2::new(7.0, 2.5);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), FontId::monospace(11.0), fg);
    let size = galley.size() + padding * 2.0;
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter().rect_filled(rect, palette.small_radius(), bg);
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            text,
            FontId::monospace(11.0),
            fg,
        );
    }
}

/// Card container respecting the active Omarchy/Hyprland corner radius and borders.
pub fn card_frame(palette: &AppPalette, highlighted: bool) -> egui::Frame {
    let stroke = if highlighted {
        Stroke::new(1.25, palette.accent)
    } else {
        Stroke::new(1.0, palette.border.gamma_multiply(0.55))
    };
    egui::Frame::NONE
        .fill(palette.card_bg)
        .stroke(stroke)
        .corner_radius(palette.card_radius())
        .inner_margin(egui::Margin::symmetric(12, 10))
}
