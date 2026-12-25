//! Duration specs used by `delay:`, `retry_delay:`, `poll.interval` /
//! `poll.timeout` and `tarn bench --ramp-up`, and how durations are shown.

/// A duration in the smallest unit that keeps meaningful precision:
/// `850ms`, `2.5s`, `1m05s`.
pub fn format_ms(ms: u64) -> String {
    if ms < 1_000 {
        format!("{}ms", ms)
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else {
        let total_seconds = ms / 1_000;
        let minutes = total_seconds / 60;
        let seconds = total_seconds % 60;
        format!("{}m{:02}s", minutes, seconds)
    }
}

/// Parse a duration such as `500ms`, `2s`, `1.5s`, `1m` or a bare number
/// of milliseconds into milliseconds.
pub fn parse_duration_ms(spec: &str) -> Result<u64, String> {
    let ms = parse_ms(spec)?;
    if ms.fract() != 0.0 || ms > u64::MAX as f64 {
        return Err(invalid(spec));
    }
    Ok(ms as u64)
}

/// Like [`parse_duration_ms`], for times a fraction of a millisecond
/// matters to: `0.5ms`.
pub fn parse_ms(spec: &str) -> Result<f64, String> {
    let trimmed = spec.trim();
    let (number, unit_ms) = if let Some(n) = trimmed.strip_suffix("ms") {
        (n, 1.0)
    } else if let Some(n) = trimmed.strip_suffix('s') {
        (n, 1000.0)
    } else if let Some(n) = trimmed.strip_suffix('m') {
        (n, 60_000.0)
    } else {
        (trimmed, 1.0)
    };
    let number = number.trim();
    if number.is_empty() || number.starts_with('-') || number.starts_with('+') {
        return Err(invalid(spec));
    }
    let value: f64 = number.parse().map_err(|_| invalid(spec))?;
    let ms = value * unit_ms;
    if ms.is_finite() {
        Ok(ms)
    } else {
        Err(invalid(spec))
    }
}

fn invalid(spec: &str) -> String {
    format!(
        "invalid duration '{}': use milliseconds (500 or 500ms), seconds (2s, 1.5s) or minutes (1m)",
        spec
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_ms_picks_the_unit() {
        for (ms, shown) in [
            (0, "0ms"),
            (999, "999ms"),
            (1_000, "1.0s"),
            (2_540, "2.5s"),
            (59_999, "60.0s"),
            (60_000, "1m00s"),
            (65_000, "1m05s"),
        ] {
            assert_eq!(format_ms(ms), shown, "{ms}");
        }
    }

    #[test]
    fn accepts_every_documented_unit() {
        for (spec, ms) in [
            ("500", 500),
            ("500ms", 500),
            (" 250 ms ", 250),
            ("2s", 2000),
            ("1.5s", 1500),
            ("1m", 60_000),
            ("0", 0),
        ] {
            assert_eq!(parse_duration_ms(spec), Ok(ms), "{spec}");
        }
    }

    #[test]
    fn rejects_malformed_specs() {
        for spec in [
            "",
            "ms",
            "-1s",
            "+5",
            "abc",
            "1h",
            "1.0005s",
            "5 seconds",
            "NaNs",
        ] {
            let err = parse_duration_ms(spec).unwrap_err();
            assert!(err.contains("invalid duration"), "{spec}: {err}");
        }
    }

    #[test]
    fn a_fraction_of_a_millisecond_is_kept_where_it_matters() {
        for (spec, ms) in [("0.5ms", 0.5), ("0.0005s", 0.5), ("2s", 2000.0), ("7", 7.0)] {
            assert_eq!(parse_ms(spec), Ok(ms), "{spec}");
        }
        assert!(parse_duration_ms("0.5ms").is_err());
        for spec in ["", "-1ms", "nanms", "infs"] {
            assert!(parse_ms(spec).is_err(), "{spec}");
        }
    }
}
