use crate::assert::types::AssertionResult;

/// Assert response duration against a spec like "< 500ms" or "<= 1000ms".
pub fn assert_duration(spec: &str, actual_ms: u64) -> AssertionResult {
    assert_time("duration", "Response time", spec, actual_ms)
}

/// Assert the time to the first byte: from sending the request to the
/// headers of the response, redirects included.
pub fn assert_ttfb(spec: &str, actual_ms: u64) -> AssertionResult {
    assert_time("ttfb", "Time to first byte", spec, actual_ms)
}

fn assert_time(label: &str, what: &str, spec: &str, actual_ms: u64) -> AssertionResult {
    let actual = format!("{actual_ms}ms");
    match parse_duration_spec(spec) {
        Ok((op, threshold_ms)) if op.holds(actual_ms, threshold_ms) => {
            AssertionResult::pass(label, spec, actual)
        }
        Ok(_) => {
            let message = format!("{what} {actual} does not satisfy {spec}");
            AssertionResult::fail(label, spec, actual, message)
        }
        Err(msg) => AssertionResult::fail(
            label,
            spec,
            actual,
            format!("Invalid {label} spec \"{spec}\": {msg}"),
        ),
    }
}

/// What is wrong with the spec of a `duration` or `ttfb` assertion.
pub(crate) fn spec_problem(spec: &str) -> Option<String> {
    parse_duration_spec(spec).err()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum DurationOp {
    Lt,
    Lte,
    Gt,
    Gte,
}

impl DurationOp {
    /// Split `>= 30d` into its operator and the rest.
    pub(super) fn split(spec: &str) -> Result<(Self, &str), String> {
        let spec = spec.trim();
        let (op, rest) = if let Some(rest) = spec.strip_prefix("<=") {
            (DurationOp::Lte, rest)
        } else if let Some(rest) = spec.strip_prefix('<') {
            (DurationOp::Lt, rest)
        } else if let Some(rest) = spec.strip_prefix(">=") {
            (DurationOp::Gte, rest)
        } else if let Some(rest) = spec.strip_prefix('>') {
            (DurationOp::Gt, rest)
        } else {
            return Err("Must start with <, <=, >, or >=".into());
        };
        Ok((op, rest.trim()))
    }

    pub(super) fn holds<T: PartialOrd>(self, actual: T, threshold: T) -> bool {
        match self {
            DurationOp::Lt => actual < threshold,
            DurationOp::Lte => actual <= threshold,
            DurationOp::Gt => actual > threshold,
            DurationOp::Gte => actual >= threshold,
        }
    }
}

fn parse_duration_spec(spec: &str) -> Result<(DurationOp, u64), String> {
    let (op, rest) = DurationOp::split(spec)?;

    // Parse the number and unit
    let (num_str, unit) = if let Some(stripped) = rest.strip_suffix("ms") {
        (stripped.trim(), "ms")
    } else if let Some(stripped) = rest.strip_suffix('s') {
        (stripped.trim(), "s")
    } else {
        // Default to ms if no unit
        (rest, "ms")
    };

    let value: u64 = num_str
        .parse()
        .map_err(|_| format!("Cannot parse '{}' as a number", num_str))?;

    let ms = match unit {
        "s" => value * 1000,
        _ => value,
    };

    Ok((op, ms))
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- Parsing ---

    #[test]
    fn parse_lt_ms() {
        let (op, ms) = parse_duration_spec("< 500ms").unwrap();
        assert_eq!(op, DurationOp::Lt);
        assert_eq!(ms, 500);
    }

    #[test]
    fn parse_lte_ms() {
        let (op, ms) = parse_duration_spec("<= 1000ms").unwrap();
        assert_eq!(op, DurationOp::Lte);
        assert_eq!(ms, 1000);
    }

    #[test]
    fn parse_gt_ms() {
        let (op, ms) = parse_duration_spec("> 100ms").unwrap();
        assert_eq!(op, DurationOp::Gt);
        assert_eq!(ms, 100);
    }

    #[test]
    fn parse_gte_ms() {
        let (op, ms) = parse_duration_spec(">= 200ms").unwrap();
        assert_eq!(op, DurationOp::Gte);
        assert_eq!(ms, 200);
    }

    #[test]
    fn parse_seconds() {
        let (op, ms) = parse_duration_spec("< 2s").unwrap();
        assert_eq!(op, DurationOp::Lt);
        assert_eq!(ms, 2000);
    }

    #[test]
    fn parse_no_unit_defaults_to_ms() {
        let (op, ms) = parse_duration_spec("< 300").unwrap();
        assert_eq!(op, DurationOp::Lt);
        assert_eq!(ms, 300);
    }

    #[test]
    fn parse_no_space() {
        let (op, ms) = parse_duration_spec("<500ms").unwrap();
        assert_eq!(op, DurationOp::Lt);
        assert_eq!(ms, 500);
    }

    #[test]
    fn parse_invalid_no_operator() {
        assert!(parse_duration_spec("500ms").is_err());
    }

    #[test]
    fn parse_invalid_number() {
        assert!(parse_duration_spec("< abcms").is_err());
    }

    // --- Assertion results ---

    #[test]
    fn ttfb_results_carry_their_own_label_and_wording() {
        let passed = assert_ttfb("< 200ms", 199);
        assert!(passed.passed);
        assert_eq!(passed.assertion, "ttfb");

        let failed = assert_ttfb("< 200ms", 200);
        assert!(!failed.passed);
        assert_eq!(
            (failed.expected.as_str(), failed.actual.as_str()),
            ("< 200ms", "200ms")
        );
        assert_eq!(
            failed.message,
            "Time to first byte 200ms does not satisfy < 200ms"
        );

        let invalid = assert_ttfb("fast", 1);
        assert!(!invalid.passed);
        assert_eq!(
            invalid.message,
            "Invalid ttfb spec \"fast\": Must start with <, <=, >, or >="
        );
    }

    #[test]
    fn spec_problem_is_none_for_a_valid_spec() {
        assert_eq!(spec_problem("<= 1s"), None);
        assert!(spec_problem("< soon").unwrap().contains("soon"));
    }

    #[test]
    fn lt_pass() {
        let r = assert_duration("< 500ms", 200);
        assert!(r.passed);
    }

    #[test]
    fn lt_fail_equal() {
        let r = assert_duration("< 500ms", 500);
        assert!(!r.passed);
    }

    #[test]
    fn lt_fail_over() {
        let r = assert_duration("< 500ms", 600);
        assert!(!r.passed);
        assert!(r.message.contains("600ms"));
    }

    #[test]
    fn lte_pass_equal() {
        let r = assert_duration("<= 500ms", 500);
        assert!(r.passed);
    }

    #[test]
    fn lte_pass_under() {
        let r = assert_duration("<= 500ms", 300);
        assert!(r.passed);
    }

    #[test]
    fn lte_fail() {
        let r = assert_duration("<= 500ms", 501);
        assert!(!r.passed);
    }

    #[test]
    fn gt_pass() {
        let r = assert_duration("> 100ms", 200);
        assert!(r.passed);
    }

    #[test]
    fn gt_fail() {
        let r = assert_duration("> 100ms", 50);
        assert!(!r.passed);
    }

    #[test]
    fn gte_pass_equal() {
        let r = assert_duration(">= 100ms", 100);
        assert!(r.passed);
    }

    #[test]
    fn seconds_conversion() {
        let r = assert_duration("< 2s", 1500);
        assert!(r.passed);
        let r = assert_duration("< 2s", 2500);
        assert!(!r.passed);
    }

    #[test]
    fn invalid_spec_returns_failure() {
        let r = assert_duration("invalid", 100);
        assert!(!r.passed);
        assert!(r.message.contains("Invalid duration spec"));
    }
}
