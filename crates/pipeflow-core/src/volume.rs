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
/// - Explicit percentages (absolute or relative): `"50%"`, `"80%"`, `"150%"`, `"+10%"`, `"-10%"`, `"+1%"`
/// - Absolute unit cubic values (`0.0..=1.5` without `%`): `"0"`, `"0.5"`, `"0.75"`, `"1.0"`, `"1.5"`
/// - Relative fractional unit cubic deltas (`< 1.0` without `%`): `"+0.1"`, `"-0.05"`
/// - Relative bare percentage points (`>= 1.0` without `%`): `"+1"`, `"-1"`, `"+1.5"`, `"-1.5"`, `"+2"`, `"-2"`, `"+5"`, `"+10"`, `"-10"`
/// - Absolute bare percentages (`> 1.5` without `%`): `"50"`, `"100"`, `"120"`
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

    if raw_num.is_empty() || raw_num.starts_with('+') || raw_num.starts_with('-') {
        return Err(CoreError::InvalidVolume(spec.to_string()));
    }

    let parsed: f32 = raw_num
        .parse()
        .map_err(|_| CoreError::InvalidVolume(spec.to_string()))?;
    if !parsed.is_finite() || parsed < 0.0 {
        return Err(CoreError::InvalidVolume(spec.to_string()));
    }

    let delta_or_val = if is_percent || (sign.is_some() && parsed >= 1.0) || parsed > MAX_UI_VOLUME
    {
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
        // Explicit percentages
        assert!((parse_volume_adjustment("50%", 0.8).unwrap() - 0.50).abs() < 1e-5);
        assert!((parse_volume_adjustment("80%", 0.5).unwrap() - 0.80).abs() < 1e-5);
        assert!((parse_volume_adjustment("150%", 0.5).unwrap() - MAX_UI_VOLUME).abs() < 1e-5);
        assert!((parse_volume_adjustment("+10%", 0.75).unwrap() - 0.85).abs() < 1e-5);
        assert!((parse_volume_adjustment("-20%", 0.10).unwrap() - 0.0).abs() < 1e-5);
        assert!((parse_volume_adjustment("+100%", 0.90).unwrap() - MAX_UI_VOLUME).abs() < 1e-5);

        // Signed bare percentage points (>= 1.0, monotonic with no cliff in 1.0..=1.5)
        assert!((parse_volume_adjustment("+1", 0.5).unwrap() - 0.51).abs() < 1e-5);
        assert!((parse_volume_adjustment("-1", 0.5).unwrap() - 0.49).abs() < 1e-5);
        assert!((parse_volume_adjustment("+1.5", 0.5).unwrap() - 0.515).abs() < 1e-5);
        assert!((parse_volume_adjustment("-1.5", 0.5).unwrap() - 0.485).abs() < 1e-5);
        assert!((parse_volume_adjustment("+2", 0.5).unwrap() - 0.52).abs() < 1e-5);
        assert!((parse_volume_adjustment("-2", 0.5).unwrap() - 0.48).abs() < 1e-5);
        assert!((parse_volume_adjustment("+5", 0.5).unwrap() - 0.55).abs() < 1e-5);
        assert!((parse_volume_adjustment("-5", 0.5).unwrap() - 0.45).abs() < 1e-5);
        assert!((parse_volume_adjustment("+10", 0.5).unwrap() - 0.60).abs() < 1e-5);
        assert!((parse_volume_adjustment("-10", 0.5).unwrap() - 0.40).abs() < 1e-5);

        // Unit cubic floats (absolute 0.0..=1.5 and relative fractional < 1.0)
        assert!((parse_volume_adjustment("0", 0.8).unwrap() - 0.0).abs() < 1e-5);
        assert!((parse_volume_adjustment("0.5", 0.8).unwrap() - 0.50).abs() < 1e-5);
        assert!((parse_volume_adjustment("0.75", 0.5).unwrap() - 0.75).abs() < 1e-5);
        assert!((parse_volume_adjustment("1", 0.5).unwrap() - 1.0).abs() < 1e-5);
        assert!((parse_volume_adjustment("1.5", 0.5).unwrap() - MAX_UI_VOLUME).abs() < 1e-5);
        assert!((parse_volume_adjustment("+0.1", 0.5).unwrap() - 0.60).abs() < 1e-5);
        assert!((parse_volume_adjustment("-0.05", 0.5).unwrap() - 0.45).abs() < 1e-5);
        assert!((parse_volume_adjustment("-0.1", 0.5).unwrap() - 0.40).abs() < 1e-5);

        // Unsigned bare percentages (> MAX_UI_VOLUME) and clamping
        assert!((parse_volume_adjustment("100", 0.5).unwrap() - 1.00).abs() < 1e-5);
        assert!((parse_volume_adjustment("120", 0.5).unwrap() - 1.20).abs() < 1e-5);
        assert!((parse_volume_adjustment("200", 0.5).unwrap() - MAX_UI_VOLUME).abs() < 1e-5);
        assert!((parse_volume_adjustment("+200", 0.5).unwrap() - MAX_UI_VOLUME).abs() < 1e-5);
        assert!((parse_volume_adjustment("-200", 0.5).unwrap() - 0.0).abs() < 1e-5);

        // Leading and trailing whitespace
        assert!((parse_volume_adjustment("  +10  ", 0.5).unwrap() - 0.60).abs() < 1e-5);
        assert!((parse_volume_adjustment("  -1.5  ", 0.5).unwrap() - 0.485).abs() < 1e-5);
        assert!((parse_volume_adjustment("  50%  ", 0.8).unwrap() - 0.50).abs() < 1e-5);

        // Invalid specifications
        assert!(parse_volume_adjustment("", 0.5).is_err());
        assert!(parse_volume_adjustment("   ", 0.5).is_err());
        assert!(parse_volume_adjustment("loud", 0.5).is_err());
        assert!(parse_volume_adjustment("%", 0.5).is_err());
        assert!(parse_volume_adjustment("+%", 0.5).is_err());
        assert!(parse_volume_adjustment("++10", 0.5).is_err());
        assert!(parse_volume_adjustment("+-10", 0.5).is_err());
        assert!(parse_volume_adjustment("--10", 0.5).is_err());
        assert!(parse_volume_adjustment("-+10", 0.5).is_err());
        assert!(parse_volume_adjustment("NaN", 0.5).is_err());
        assert!(parse_volume_adjustment("-NaN", 0.5).is_err());
        assert!(parse_volume_adjustment("inf", 0.5).is_err());
        assert!(parse_volume_adjustment("+inf", 0.5).is_err());
        assert!(parse_volume_adjustment("-inf", 0.5).is_err());
    }

    #[test]
    fn decibel_formatting() {
        assert_eq!(format_db(0.0), "-∞ dB");
        assert_eq!(format_db(1.0), "0.0 dB");
        assert!(format_db(0.5).starts_with('-'));
        assert!(format_db(1.25).starts_with('+'));
    }
}
