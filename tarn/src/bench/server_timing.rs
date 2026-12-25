//! The `Server-Timing` response header: how long the server says each of
//! its parts took.

use std::time::Duration;

/// The metric that stands for all the time the server spent.
const TOTAL: &str = "total";
/// The name under which the time outside the server is reported.
const OUTSIDE: &str = "outside";

/// The metrics of a response whose first byte came after `ttfb`. When the
/// server says how long it took in `total`, the rest of that time is
/// added as `outside`: network, gateways and waiting before the handler.
pub fn metrics(headers: &[(String, String)], ttfb: Duration) -> Vec<(String, f64)> {
    let mut metrics = parse(headers);
    let of = |name: &str| metrics.iter().find(|(n, _)| n == name).map(|(_, ms)| *ms);
    if let (Some(total), None) = (of(TOTAL), of(OUTSIDE)) {
        // Rounding on the server can put its total above our time.
        let outside = (ttfb.as_secs_f64() * 1000.0 - total).max(0.0);
        metrics.push((OUTSIDE.to_string(), outside));
    }
    metrics
}

/// The metrics with a `dur` of all `Server-Timing` headers of a response,
/// in milliseconds. A name given twice is summed. What cannot be read is
/// left out: a header must not fail a request.
fn parse(headers: &[(String, String)]) -> Vec<(String, f64)> {
    let mut metrics: Vec<(String, f64)> = Vec::new();
    let values = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("server-timing"))
        .flat_map(|(_, value)| split(value, ','));
    for entry in values {
        let Some((name, ms)) = parse_entry(entry) else {
            continue;
        };
        match metrics.iter_mut().find(|(known, _)| known == name) {
            Some((_, sum)) => *sum += ms,
            None => metrics.push((name.to_string(), ms)),
        }
    }
    metrics
}

/// `db;dur=53.2;desc="MongoDB"`.
fn parse_entry(entry: &str) -> Option<(&str, f64)> {
    let mut parts = split(entry, ';');
    let name = parts.next()?.trim();
    if name.is_empty() || !name.chars().all(is_token) {
        return None;
    }
    let ms = parts.find_map(|part| {
        let (key, value) = part.split_once('=')?;
        let value = value.trim().trim_matches('"');
        key.trim().eq_ignore_ascii_case("dur").then_some(value)
    })?;
    let ms: f64 = ms.parse().ok()?;
    (ms.is_finite() && ms >= 0.0).then_some((name, ms))
}

/// A character of an HTTP token (RFC 9110, 5.6.2).
fn is_token(c: char) -> bool {
    c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c)
}

/// Split at `separator` outside quoted strings.
fn split(text: &str, separator: char) -> impl Iterator<Item = &str> {
    let mut quoted = false;
    let mut escaped = false;
    text.split(move |c: char| {
        if escaped {
            escaped = false;
            return false;
        }
        match c {
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            _ => return c == separator && !quoted,
        }
        false
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(headers: &[&str]) -> Vec<(String, f64)> {
        let headers: Vec<_> = headers
            .iter()
            .map(|value| ("server-timing".to_string(), value.to_string()))
            .collect();
        parse(&headers)
    }

    fn named(expected: &[(&str, f64)]) -> Vec<(String, f64)> {
        expected
            .iter()
            .map(|(n, ms)| (n.to_string(), *ms))
            .collect()
    }

    #[test]
    fn the_metrics_of_all_headers_are_joined() {
        assert_eq!(
            read(&[
                "auth;dur=12.4, db;dur=842.1;desc=\"MongoDB\"",
                "total; Dur = \"950\"",
            ]),
            named(&[("auth", 12.4), ("db", 842.1), ("total", 950.0)])
        );
        let other = ("X-Server-Timing".to_string(), "db;dur=1".to_string());
        assert!(parse(&[other]).is_empty());
    }

    #[test]
    fn a_name_given_twice_is_summed_and_case_matters() {
        assert_eq!(
            read(&["db;dur=1.5, DB;dur=4", "db;dur=2"]),
            named(&[("db", 3.5), ("DB", 4.0)])
        );
    }

    #[test]
    fn a_quoted_description_may_hold_separators() {
        assert_eq!(
            read(&[r#"db;desc="a, b; \"c\", dur=9";dur=3, app;dur=1"#]),
            named(&[("db", 3.0), ("app", 1.0)])
        );
    }

    #[test]
    fn what_cannot_be_read_is_left_out() {
        for bad in [
            "",
            "miss",
            "db;desc=x",
            "db;dur=",
            "db;dur=fast",
            "db;dur=-1",
            "db;dur=NaN",
            "db;dur=inf",
            ";dur=5",
            "two words;dur=5",
            "db;desc=\"never closed;dur=5",
        ] {
            assert_eq!(read(&[bad, "app;dur=1"]), named(&[("app", 1.0)]), "{bad}");
        }
    }

    #[test]
    fn the_rest_of_the_time_is_outside_the_server() {
        let ttfb = Duration::from_micros(12_500);
        let of = |value: &str| {
            let metrics = metrics(&[("Server-Timing".into(), value.into())], ttfb);
            metrics.into_iter().find(|(name, _)| name == "outside")
        };
        let outside = |ms| Some(("outside".to_string(), ms));
        assert_eq!(of("db;dur=4, total;dur=10"), outside(2.5));
        assert_eq!(of("total;dur=13"), outside(0.0), "never negative");
        assert_eq!(of("db;dur=4"), None, "the server gives no total");
        assert_eq!(of("total;dur=10, outside;dur=7"), outside(7.0));
    }
}
