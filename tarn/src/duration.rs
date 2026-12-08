//! Duration specs used by `delay:`, `poll.interval` and `tarn bench --ramp-up`.

/// Parse a duration such as `500ms`, `2s`, `1.5s`, `1m` or a bare number
/// of milliseconds into milliseconds.
pub fn parse_duration_ms(spec: &str) -> Result<u64, String> {
    let trimmed = spec.trim();
    let invalid = || {
        format!(
            "invalid duration '{}': use milliseconds (500 or 500ms), seconds (2s, 1.5s) or minutes (1m)",
            spec
        )
    };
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
        return Err(invalid());
    }
    let value: f64 = number.parse().map_err(|_| invalid())?;
    let ms = value * unit_ms;
    if !ms.is_finite() || ms.fract() != 0.0 || ms > u64::MAX as f64 {
        return Err(invalid());
    }
    Ok(ms as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
