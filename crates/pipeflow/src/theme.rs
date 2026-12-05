use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, RwLock};

use egui::{Color32, CornerRadius, Stroke, Visuals};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use tracing::debug;

/// Live desktop color palette synchronized with Omarchy (`colors.toml`) and Hyprland rounding,
/// falling back cleanly to a curated Tokyo Night dark theme on other Linux/Wayland desktops.
#[derive(Debug, Clone, PartialEq)]
pub struct AppPalette {
    pub is_light: bool,
    pub background: Color32,
    pub panel_bg: Color32,
    pub card_bg: Color32,
    pub recessed_bg: Color32,
    pub border: Color32,
    pub foreground: Color32,
    pub muted_fg: Color32,
    pub bright_fg: Color32,
    pub accent: Color32,
    pub accent_fg: Color32,
    pub selection: Color32,
    pub green: Color32,
    pub yellow: Color32,
    pub red: Color32,
    pub cyan: Color32,
    pub rounding: f32,
}

impl Default for AppPalette {
    fn default() -> Self {
        Self::tokyo_night_dark()
    }
}

impl AppPalette {
    pub fn tokyo_night_dark() -> Self {
        let accent = hex("#7aa2f7").unwrap();
        Self {
            is_light: false,
            background: hex("#1a1b26").unwrap(),
            panel_bg: hex("#13141c").unwrap(),
            card_bg: hex("#24283b").unwrap(),
            recessed_bg: hex("#0e0e14").unwrap(),
            border: hex("#414868").unwrap(),
            foreground: hex("#a9b1d6").unwrap(),
            muted_fg: hex("#565f89").unwrap(),
            bright_fg: hex("#c0caf5").unwrap(),
            accent,
            accent_fg: contrast_fg(accent),
            selection: hex("#292e42").unwrap(),
            green: hex("#9ece6a").unwrap(),
            yellow: hex("#e0af68").unwrap(),
            red: hex("#f7768e").unwrap(),
            cyan: hex("#449dab").unwrap(),
            rounding: 6.0,
        }
    }

    pub fn load_system() -> Self {
        let mut palette = omarchy_colors_path()
            .and_then(|p| Self::load_from_omarchy_toml(&p))
            .unwrap_or_else(Self::tokyo_night_dark);

        if let Some(r) = query_hyprland_rounding() {
            palette.rounding = r.clamp(0.0, 12.0);
        }
        palette
    }

    /// Parse Omarchy's `colors.toml` (supports quoted, bare, or inline-commented hex values).
    pub fn load_from_omarchy_toml(path: &Path) -> Option<Self> {
        let raw = std::fs::read_to_string(path).ok()?;
        let mut map = HashMap::<String, String>::new();
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
                continue;
            }
            let Some((k, v)) = trimmed.split_once('=') else {
                continue;
            };
            let val_clean = v.trim();
            // Handle quoted strings (`"#7aa2f7" # comment`) and bare values
            let value = if let Some(stripped) = val_clean.strip_prefix('"') {
                stripped.split('"').next().unwrap_or("").trim()
            } else if let Some(stripped) = val_clean.strip_prefix('\'') {
                stripped.split('\'').next().unwrap_or("").trim()
            } else {
                val_clean.split('#').next().unwrap_or("").trim()
            };
            map.insert(k.trim().to_string(), value.to_string());
        }

        let mut p = Self::tokyo_night_dark();
        let bg = map
            .get("background")
            .and_then(|s| hex(s))
            .unwrap_or(p.background);
        let is_light = map
            .get("mode")
            .map(|m| m.eq_ignore_ascii_case("light"))
            .unwrap_or_else(|| luminance(bg) > 0.45);
        p.is_light = is_light;
        p.background = bg;
        if let Some(c) = map.get("dark_background").and_then(|s| hex(s)) {
            p.panel_bg = c;
        } else {
            p.panel_bg = shift_color(bg, if is_light { -10 } else { -8 });
        }
        if let Some(c) = map.get("lighter_background").and_then(|s| hex(s)) {
            p.card_bg = c;
        } else {
            p.card_bg = shift_color(bg, if is_light { -6 } else { 12 });
        }
        if let Some(c) = map.get("darker_background").and_then(|s| hex(s)) {
            p.recessed_bg = c;
        } else {
            p.recessed_bg = shift_color(bg, if is_light { -16 } else { -14 });
        }
        if let Some(c) = map.get("muted").and_then(|s| hex(s)) {
            p.border = c;
        }
        if let Some(c) = map.get("foreground").and_then(|s| hex(s)) {
            p.foreground = c;
        }
        if let Some(c) = map.get("dark_foreground").and_then(|s| hex(s)) {
            p.muted_fg = c;
        }
        if let Some(c) = map.get("bright_foreground").and_then(|s| hex(s)) {
            p.bright_fg = c;
        } else {
            p.bright_fg = p.foreground;
        }
        if let Some(c) = map.get("accent").and_then(|s| hex(s)) {
            p.accent = c;
            p.accent_fg = contrast_fg(c);
        }
        if let Some(c) = map.get("selection").and_then(|s| hex(s)) {
            p.selection = c;
        }
        if let Some(c) = map.get("green").and_then(|s| hex(s)) {
            p.green = c;
        }
        if let Some(c) = map.get("yellow").and_then(|s| hex(s)) {
            p.yellow = c;
        }
        if let Some(c) = map.get("red").and_then(|s| hex(s)) {
            p.red = c;
        }
        if let Some(c) = map.get("cyan").and_then(|s| hex(s)) {
            p.cyan = c;
        }
        Some(p)
    }

    pub fn card_radius(&self) -> CornerRadius {
        CornerRadius::same(self.rounding.round() as u8)
    }

    pub fn small_radius(&self) -> CornerRadius {
        CornerRadius::same(self.rounding.min(4.0).round() as u8)
    }

    /// Apply this palette cleanly to an `egui::Context`.
    pub fn apply_to_egui(&self, ctx: &egui::Context) {
        let mut visuals = if self.is_light {
            Visuals::light()
        } else {
            Visuals::dark()
        };

        visuals.panel_fill = self.background;
        visuals.window_fill = self.panel_bg;
        visuals.extreme_bg_color = self.recessed_bg;
        visuals.faint_bg_color = self.card_bg;
        visuals.override_text_color = Some(self.foreground);
        visuals.selection.bg_fill = self.accent.gamma_multiply(0.32);
        visuals.selection.stroke = Stroke::new(1.0, self.accent);
        visuals.hyperlink_color = self.accent;
        visuals.warn_fg_color = self.yellow;
        visuals.error_fg_color = self.red;

        let r_small = self.small_radius();
        let r_card = self.card_radius();

        visuals.window_corner_radius = r_card;
        visuals.window_stroke = Stroke::new(1.0, self.border);
        visuals.menu_corner_radius = r_small;

        visuals.widgets.noninteractive.bg_fill = self.card_bg;
        visuals.widgets.noninteractive.weak_bg_fill = self.panel_bg;
        visuals.widgets.noninteractive.bg_stroke =
            Stroke::new(1.0, self.border.gamma_multiply(0.6));
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, self.foreground);
        visuals.widgets.noninteractive.corner_radius = r_small;

        visuals.widgets.inactive.bg_fill = self.card_bg;
        visuals.widgets.inactive.weak_bg_fill = self.card_bg;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, self.border.gamma_multiply(0.75));
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, self.bright_fg);
        visuals.widgets.inactive.corner_radius = r_small;

        visuals.widgets.hovered.bg_fill = self.selection;
        visuals.widgets.hovered.weak_bg_fill = self.selection;
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, self.accent);
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, self.bright_fg);
        visuals.widgets.hovered.corner_radius = r_small;

        visuals.widgets.active.bg_fill = self.accent;
        visuals.widgets.active.weak_bg_fill = self.accent;
        visuals.widgets.active.bg_stroke = Stroke::new(1.0, self.accent);
        visuals.widgets.active.fg_stroke = Stroke::new(1.5, self.accent_fg);
        visuals.widgets.active.corner_radius = r_small;

        visuals.widgets.open.bg_fill = self.selection;
        visuals.widgets.open.weak_bg_fill = self.selection;
        visuals.widgets.open.bg_stroke = Stroke::new(1.0, self.accent);
        visuals.widgets.open.fg_stroke = Stroke::new(1.0, self.bright_fg);
        visuals.widgets.open.corner_radius = r_small;

        ctx.set_visuals(visuals);
    }
}

/// Watches `~/.local/state/omarchy/current/theme` live so theme switches take effect immediately.
pub struct LiveTheme {
    palette: Arc<RwLock<AppPalette>>,
    _watcher: Option<RecommendedWatcher>,
}

impl LiveTheme {
    pub fn start(egui_ctx: egui::Context) -> Self {
        let initial = AppPalette::load_system();
        initial.apply_to_egui(&egui_ctx);
        let palette = Arc::new(RwLock::new(initial));

        let watch_dir = omarchy_watch_dir();
        let watcher = watch_dir.and_then(|dir| {
            let pal = Arc::clone(&palette);
            let ctx = egui_ctx.clone();
            let mut w = notify::recommended_watcher(move |res: notify::Result<Event>| {
                if res.is_ok() {
                    let updated = AppPalette::load_system();
                    if let Ok(mut guard) = pal.write()
                        && *guard != updated
                    {
                        *guard = updated;
                        ctx.request_repaint();
                    }
                }
            })
            .ok()?;
            if let Err(err) = w.watch(&dir, RecursiveMode::NonRecursive) {
                debug!("theme watch unavailable for {}: {err}", dir.display());
                return None;
            }
            Some(w)
        });

        Self {
            palette,
            _watcher: watcher,
        }
    }

    pub fn current(&self) -> AppPalette {
        self.palette.read().map(|p| p.clone()).unwrap_or_default()
    }
}

fn omarchy_colors_path() -> Option<PathBuf> {
    let home = std::env::var("HOME").ok()?;
    let candidates = [
        PathBuf::from(&home).join(".local/state/omarchy/current/theme/colors.toml"),
        PathBuf::from(&home).join(".config/omarchy/current/theme/colors.toml"),
    ];
    candidates.into_iter().find(|p| p.exists())
}

fn omarchy_watch_dir() -> Option<PathBuf> {
    let home = std::env::var("HOME").ok()?;
    let candidates = [
        PathBuf::from(&home).join(".local/state/omarchy/current/theme"),
        PathBuf::from(&home).join(".local/state/omarchy/current"),
        PathBuf::from(&home).join(".config/omarchy/current/theme"),
    ];
    candidates.into_iter().find(|p| p.exists())
}

fn query_hyprland_rounding() -> Option<f32> {
    std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    let output = Command::new("hyprctl")
        .args(["-j", "getoption", "decoration:rounding"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    val.get("int")?.as_i64().map(|v| v as f32)
}

fn hex(s: &str) -> Option<Color32> {
    let clean = s.trim().trim_start_matches('#');
    if clean.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&clean[0..2], 16).ok()?;
    let g = u8::from_str_radix(&clean[2..4], 16).ok()?;
    let b = u8::from_str_radix(&clean[4..6], 16).ok()?;
    Some(Color32::from_rgb(r, g, b))
}

fn luminance(c: Color32) -> f32 {
    (0.2126 * c.r() as f32 + 0.7152 * c.g() as f32 + 0.0722 * c.b() as f32) / 255.0
}

fn contrast_fg(bg: Color32) -> Color32 {
    if luminance(bg) > 0.52 {
        Color32::from_rgb(18, 20, 28)
    } else {
        Color32::from_rgb(245, 247, 255)
    }
}

fn shift_color(c: Color32, delta: i16) -> Color32 {
    let clamp = |v: u8| (v as i16 + delta).clamp(0, 255) as u8;
    Color32::from_rgb(clamp(c.r()), clamp(c.g()), clamp(c.b()))
}
