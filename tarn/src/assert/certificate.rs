//! `certificate:` assertions, on the certificate the server presented.
//!
//! Whether the certificate is trusted, valid today and for the right
//! host is checked by the connection itself; these look further, such as
//! at the time left until it expires. With `insecure: true` the
//! connection accepts any certificate, and they are the only check.

use super::duration::DurationOp;
use super::headers::evaluate_text_spec;
use super::types::AssertionResult;
use crate::model::CertificateAssertion;
use chrono::{DateTime, Utc};
use std::net::IpAddr;
use x509_parser::certificate::X509Certificate;
use x509_parser::extensions::GeneralName;
use x509_parser::prelude::FromDer;

const HOUR: i64 = 3_600;
const DAY: i64 = 24 * HOUR;

/// Assert the certificate `der` as it is at `now`.
pub fn assert_certificate(
    expected: &CertificateAssertion,
    der: Option<&[u8]>,
    now: DateTime<Utc>,
) -> Vec<AssertionResult> {
    let certificate = match der.map(X509Certificate::from_der) {
        Some(Ok((_, certificate))) => certificate,
        Some(Err(e)) => {
            let message = format!("The server's certificate cannot be read: {e}");
            return fail_all(expected, "an unreadable certificate", &message);
        }
        None => {
            return fail_all(
                expected,
                "no certificate",
                "The response did not come over TLS, so there is no certificate to check",
            )
        }
    };

    let mut results = Vec::new();
    if let Some(spec) = &expected.expires_in {
        let expires_at = certificate.validity().not_after.timestamp();
        results.push(assert_expires_in(spec, expires_at - now.timestamp()));
    }
    if let Some(spec) = &expected.subject {
        let subject = certificate.subject().to_string();
        results.push(evaluate_text_spec("certificate.subject", spec, &subject));
    }
    if let Some(spec) = &expected.issuer {
        let issuer = certificate.issuer().to_string();
        results.push(evaluate_text_spec("certificate.issuer", spec, &issuer));
    }
    if let Some(host) = &expected.dns_name {
        results.push(assert_dns_name(host, &alternative_names(&certificate)));
    }
    results
}

/// Every check fails the same way when there is no certificate to read.
fn fail_all(expected: &CertificateAssertion, actual: &str, message: &str) -> Vec<AssertionResult> {
    [
        ("certificate.expires_in", &expected.expires_in),
        ("certificate.subject", &expected.subject),
        ("certificate.issuer", &expected.issuer),
        ("certificate.dns_name", &expected.dns_name),
    ]
    .into_iter()
    .filter_map(|(label, spec)| {
        let spec = spec.as_ref()?;
        Some(AssertionResult::fail(label, spec, actual, message))
    })
    .collect()
}

fn assert_expires_in(spec: &str, seconds_left: i64) -> AssertionResult {
    let label = "certificate.expires_in";
    let actual = time_left(seconds_left);
    match parse_expires_in(spec) {
        Ok((op, threshold)) if op.holds(seconds_left, threshold) => {
            AssertionResult::pass(label, spec, actual)
        }
        Ok(_) => {
            let message = if seconds_left < 0 {
                format!("The certificate {actual}; expected {spec} left")
            } else {
                format!("The certificate expires in {actual}; expected {spec}")
            };
            AssertionResult::fail(label, spec, actual, message)
        }
        Err(problem) => AssertionResult::fail(
            label,
            spec,
            actual,
            format!("Invalid expires_in spec \"{spec}\": {problem}"),
        ),
    }
}

/// `>= 30d` as its operator and seconds.
fn parse_expires_in(spec: &str) -> Result<(DurationOp, i64), String> {
    let (op, rest) = DurationOp::split(spec)?;
    let invalid = || format!("'{rest}' is not a number of days (30d) or hours (12h)");
    let (number, unit) = if let Some(number) = rest.strip_suffix('d') {
        (number, DAY)
    } else if let Some(number) = rest.strip_suffix('h') {
        (number, HOUR)
    } else {
        return Err(invalid());
    };
    let number: u32 = number.trim().parse().map_err(|_| invalid())?;
    Ok((op, i64::from(number) * unit))
}

/// What is wrong with an `expires_in` spec.
pub(crate) fn expires_in_problem(spec: &str) -> Option<String> {
    parse_expires_in(spec).err()
}

/// `89d 23h`, `5h`, or `expired 2d 1h ago`.
fn time_left(seconds: i64) -> String {
    let hours = seconds.abs() / HOUR;
    let text = match (hours / 24, hours % 24) {
        (0, 0) => "less than 1h".to_string(),
        (0, hours) => format!("{hours}h"),
        (days, hours) => format!("{days}d {hours}h"),
    };
    if seconds < 0 {
        format!("expired {text} ago")
    } else {
        text
    }
}

/// The DNS names and IP addresses the certificate is for.
fn alternative_names(certificate: &X509Certificate<'_>) -> Vec<String> {
    let Ok(Some(extension)) = certificate.subject_alternative_name() else {
        return Vec::new();
    };
    extension
        .value
        .general_names
        .iter()
        .filter_map(|name| match name {
            GeneralName::DNSName(name) => Some((*name).to_string()),
            GeneralName::IPAddress(bytes) => ip_address(bytes).map(|ip| ip.to_string()),
            _ => None,
        })
        .collect()
}

fn ip_address(bytes: &[u8]) -> Option<IpAddr> {
    <[u8; 4]>::try_from(bytes)
        .map(IpAddr::from)
        .or_else(|_| <[u8; 16]>::try_from(bytes).map(IpAddr::from))
        .ok()
}

fn assert_dns_name(host: &str, names: &[String]) -> AssertionResult {
    let label = "certificate.dns_name";
    let actual = if names.is_empty() {
        "no alternative names".to_string()
    } else {
        names.join(", ")
    };
    if names.iter().any(|name| covers(name, host)) {
        return AssertionResult::pass(label, host, actual);
    }
    let message = format!("The certificate does not cover '{host}'; it is for: {actual}");
    AssertionResult::fail(label, host, actual, message)
}

/// Whether the alternative name `name` is for `host`, as browsers decide
/// it: without regard to case, `*.` standing for exactly one label.
fn covers(name: &str, host: &str) -> bool {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return name.parse() == Ok(ip);
    }
    let host = host.trim_end_matches('.');
    if name.eq_ignore_ascii_case(host) {
        return true;
    }
    match (name.strip_prefix("*."), host.split_once('.')) {
        (Some(suffix), Some((label, rest))) => {
            !label.is_empty() && suffix.eq_ignore_ascii_case(rest)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    /// A self-signed certificate valid through 2030-01-01T00:00:00Z.
    fn der() -> Vec<u8> {
        let mut params = rcgen::CertificateParams::new(vec![
            "api.example.com".to_string(),
            "*.dev.example.com".to_string(),
            "127.0.0.1".to_string(),
        ])
        .unwrap();
        params.not_before = rcgen::date_time_ymd(2020, 1, 1);
        params.not_after = rcgen::date_time_ymd(2030, 1, 1);
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "api.example.com");
        params
            .distinguished_name
            .push(rcgen::DnType::OrganizationName, "Example Ltd");
        let key = rcgen::KeyPair::generate().unwrap();
        params.self_signed(&key).unwrap().der().to_vec()
    }

    fn at(year: i32, month: u32, day: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(year, month, day, 0, 0, 0).unwrap()
    }

    fn check(yaml: &str, now: DateTime<Utc>) -> Vec<AssertionResult> {
        let expected: CertificateAssertion = serde_yaml::from_str(yaml).unwrap();
        assert_certificate(&expected, Some(&der()), now)
    }

    #[test]
    fn expires_in_compares_the_time_left() {
        for (spec, passes) in [
            (">= 31d", true),
            ("> 31d", false),
            ("<= 744h", true),
            ("< 744h", false),
            (">= 32d", false),
        ] {
            let results = check(&format!("expires_in: \"{spec}\""), at(2029, 12, 1));
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].passed, passes, "{spec}: {results:?}");
            assert_eq!(results[0].actual, "31d 0h");
        }
        let failed = &check("expires_in: \">= 60d\"", at(2029, 12, 1))[0];
        assert_eq!(
            failed.message,
            "The certificate expires in 31d 0h; expected >= 60d"
        );
    }

    #[test]
    fn an_expired_certificate_says_since_when() {
        let result = &check("expires_in: \">= 0d\"", at(2030, 1, 3))[0];
        assert!(!result.passed);
        assert_eq!(result.actual, "expired 2d 0h ago");
        assert_eq!(
            result.message,
            "The certificate expired 2d 0h ago; expected >= 0d left"
        );
    }

    #[test]
    fn time_left_picks_the_units() {
        for (seconds, text) in [
            (0, "less than 1h"),
            (HOUR - 1, "less than 1h"),
            (5 * HOUR, "5h"),
            (DAY + 2 * HOUR, "1d 2h"),
            (-1, "expired less than 1h ago"),
        ] {
            assert_eq!(time_left(seconds), text, "{seconds}");
        }
    }

    #[test]
    fn a_malformed_expires_in_fails_with_why() {
        for (spec, problem) in [
            ("30d", "Must start with"),
            (">= 30", "'30' is not a number of days"),
            (">= soon", "'soon' is not"),
            (">= -1d", "'-1d' is not"),
            (">= 1.5d", "'1.5d' is not"),
        ] {
            let result = &check(&format!("expires_in: \"{spec}\""), at(2029, 1, 1))[0];
            assert!(!result.passed);
            assert!(result.message.contains(problem), "{}", result.message);
            assert!(expires_in_problem(spec).unwrap().contains(problem));
        }
        assert_eq!(expires_in_problem(">= 30d"), None);
    }

    #[test]
    fn subject_and_issuer_take_text_specs() {
        let results = check(
            "subject: \"CN=api.example.com, O=Example Ltd\"\nissuer: 'matches \"O=Example\"'",
            at(2029, 1, 1),
        );
        let labels: Vec<&str> = results.iter().map(|r| r.assertion.as_str()).collect();
        assert_eq!(labels, ["certificate.subject", "certificate.issuer"]);
        assert!(results.iter().all(|r| r.passed), "{results:?}");

        let failed = &check("issuer: 'contains \"Let us Encrypt\"'", at(2029, 1, 1))[0];
        assert!(!failed.passed);
        assert_eq!(failed.actual, "CN=api.example.com, O=Example Ltd");
    }

    #[test]
    fn dns_name_must_be_covered_by_an_alternative_name() {
        for (host, passes) in [
            ("api.example.com", true),
            ("API.Example.com.", true),
            ("a.dev.example.com", true),
            ("a.b.dev.example.com", false),
            ("dev.example.com", false),
            (".dev.example.com", false),
            ("example.com", false),
            ("127.0.0.1", true),
            ("127.0.0.2", false),
        ] {
            let result = &check(&format!("dns_name: \"{host}\""), at(2029, 1, 1))[0];
            assert_eq!(result.passed, passes, "{host}");
            assert_eq!(
                result.actual,
                "api.example.com, *.dev.example.com, 127.0.0.1"
            );
        }
        let failed = assert_dns_name("x.com", &[]);
        assert_eq!(
            failed.message,
            "The certificate does not cover 'x.com'; it is for: no alternative names"
        );
    }

    #[test]
    fn ip_addresses_are_read_by_their_length() {
        assert_eq!(ip_address(&[10, 0, 0, 1]), "10.0.0.1".parse().ok());
        let mut v6 = [0u8; 16];
        v6[15] = 1;
        assert_eq!(ip_address(&v6), "::1".parse().ok());
        assert_eq!(ip_address(&[1, 2, 3]), None);
    }

    #[test]
    fn without_a_readable_certificate_every_check_fails() {
        let expected: CertificateAssertion =
            serde_yaml::from_str("{ expires_in: \">= 1d\", subject: a, issuer: b, dns_name: c }")
                .unwrap();
        for (der, message) in [
            (None, "did not come over TLS"),
            (Some(b"junk".as_slice()), "cannot be read"),
        ] {
            let results = assert_certificate(&expected, der, at(2029, 1, 1));
            assert_eq!(results.len(), 4);
            for result in results {
                assert!(!result.passed);
                assert!(result.message.contains(message), "{}", result.message);
            }
        }
    }
}
