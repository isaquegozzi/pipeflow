use crate::error::{CoreError, CoreResult};

/// Maximum perceptual (cubic) volume allowed in the UI and CLI (150% overdrive).
pub const MAX_UI_VOLUME: f32 = 1.5;

/// Convert a PipeWire linear amplitude gain into a perceptual cubic slider value.
///
/// PipeWire `SPA_PROP_channelVolumes` stores linear amplitude (`0.533` for `81%`),
/// while `wpctl` and desktop mixers expose the perceptual cube root (`0.81`).
pub fn linear_to_cubic(linear: f32) -> f32 {
    if !linear.is_finite() || linear <= 0.0 {
        0.0
    } else {
        linear.cbrt().clamp(0.0, MAX_UI_VOLUME)
    }
}

/// Convert a perceptual cubic slider value (`0.0..=1.5`) into PipeWire linear gain.
pub fn cubic_to_linear(cubic: f32) -> f32 {
    if !cubic.is_finite() || cubic <= 0.0 {
        0.0
    } else {
        let clamped = cubic.clamp(0.0, MAX_UI_VOLUME);
        clamped * clamped * clamped
    }
}

/// Convert linear amplitude to decibels (dBFS). Returns `f32::NEG_INFINITY` at silence.
pub fn linear_to_db(linear: f32) -> f32 {
    if !linear.is_finite() || linear <= 1e-6 {
        f32::NEG_INFINITY
    } else {
        20.0 * linear.log10()
    }
}

/// Convert perceptual cubic volume to decibels (dB).
pub fn cubic_to_db(cubic: f32) -> f32 {
    linear_to_db(cubic_to_linear(cubic))
}

/// Format cubic volume as a whole percentage string (e.g. `"81%"`).
pub fn format_percent(cubic: f32) -> String {
    format!(
        "{}%",
        (cubic.clamp(0.0, MAX_UI_VOLUME) * 100.0).round() as u32
    )
}

/// Format cubic volume in decibels (e.g. `"-5.5 dB"`, `"0.0 dB"`, `"-∞ dB"`).
pub fn format_db(cubic: f32) -> String {
    let db = cubic_to_db(cubic);
    if !db.is_finite() {
        "-∞ dB".to_string()
    } else if db.abs() < 0.05 {
        "0.0 dB".to_string()
    } else {
        format!("{db:+.1} dB")
    }
}

/// Parse an absolute or relative volume specification into a clamped cubic value.
///
/// Supported forms:
/// - Percentages: `"80%"`, `"+5%"`, `"-10%"`
/// - Unit floats: `"0.8"`, `"+0.05"`, `"-0.1"`
/// - Whole numbers >= 2 (interpreted as percent): `"80"`, `"100"`
pub fn parse_volume_adjustment(spec: &str, current_cubic: f32) -> CoreResult<f32> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidVolume(spec.to_string()));
    }

    let (sign, rest) = if let Some(r) = trimmed.strip_prefix('+') {
        (Some(1.0_f32), r.trim())
    } else if let Some(r) = trimmed.strip_prefix('-') {
        (Some(-1.0_f32), r.trim())
    } else {
        (None, trimmed)
    };

    let (raw_num, is_percent) = if let Some(r) = rest.strip_suffix('%') {
        (r.trim(), true)
    } else {
        (rest, false)
    };

    let parsed: f32 = raw_num
        .parse()
        .map_err(|_| CoreError::InvalidVolume(spec.to_string()))?;
    if !parsed.is_finite() || parsed < 0.0 {
        return Err(CoreError::InvalidVolume(spec.to_string()));
    }

    let delta_or_val = if is_percent || (sign.is_none() && parsed > MAX_UI_VOLUME) {
        parsed / 100.0
    } else {
        parsed
    };

    let result = match sign {
        Some(s) => current_cubic + s * delta_or_val,
        None => delta_or_val,
    };

    Ok(result.clamp(0.0, MAX_UI_VOLUME))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cubic_linear_roundtrip_matches_wpctl() {
        // Real observation from pw-dump / wpctl: 0.81 UI == ~0.531441 linear
        let linear = cubic_to_linear(0.81);
        assert!((linear - 0.531441).abs() < 1e-4);
        assert!((linear_to_cubic(linear) - 0.81).abs() < 1e-5);
        assert_eq!(format_percent(0.81), "81%");
    }

    #[test]
    fn parse_volume_formats() {
        assert!((parse_volume_adjustment("80%", 0.5).unwrap() - 0.80).abs() < 1e-5);
        assert!((parse_volume_adjustment("0.75", 0.5).unwrap() - 0.75).abs() < 1e-5);
        assert!((parse_volume_adjustment("+10%", 0.75).unwrap() - 0.85).abs() < 1e-5);
        assert!((parse_volume_adjustment("-20%", 0.10).unwrap() - 0.0).abs() < 1e-5);
        assert!((parse_volume_adjustment("+100%", 0.90).unwrap() - MAX_UI_VOLUME).abs() < 1e-5);
        assert!((parse_volume_adjustment("120", 0.5).unwrap() - 1.20).abs() < 1e-5);
        assert!(parse_volume_adjustment("loud", 0.5).is_err());
    }

    #[test]
    fn decibel_formatting() {
        assert_eq!(format_db(0.0), "-∞ dB");
        assert_eq!(format_db(1.0), "0.0 dB");
        assert!(format_db(0.5).starts_with('-'));
        assert!(format_db(1.25).starts_with('+'));
    }
}
