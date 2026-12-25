pub mod body;
pub mod certificate;
pub mod duration;
pub mod headers;
pub mod hints;
pub mod redirect;
pub mod status;
pub mod types;

use types::AssertionResult;

use crate::http::HttpResponse;
use crate::model::Assertion;

/// Run all assertions for a step and return results.
pub fn run_assertions(assertion: &Assertion, response: &HttpResponse) -> Vec<AssertionResult> {
    let mut results = Vec::new();

    // Status assertion
    if let Some(ref expected_status) = assertion.status {
        results.push(status::assert_status(expected_status, response.status));
    }

    // Duration assertion
    if let Some(ref duration_spec) = assertion.duration {
        results.push(duration::assert_duration(
            duration_spec,
            response.duration_ms,
        ));
    }

    // Time to first byte assertion
    if let Some(ref ttfb_spec) = assertion.ttfb {
        results.push(duration::assert_ttfb(
            ttfb_spec,
            response.timings.ttfb.as_millis() as u64,
        ));
    }

    // Redirect assertions
    if let Some(ref expected_redirect) = assertion.redirect {
        results.extend(redirect::assert_redirect(
            expected_redirect,
            &response.url,
            response.redirect_count,
        ));
    }

    // Certificate assertions
    if let Some(ref expected_certificate) = assertion.certificate {
        results.extend(certificate::assert_certificate(
            expected_certificate,
            response.certificate.as_deref(),
            chrono::Utc::now(),
        ));
    }

    // Header assertions
    if let Some(ref expected_headers) = assertion.headers {
        results.extend(headers::assert_headers(expected_headers, &response.headers));
    }

    // Body assertions
    if let Some(ref body_assertions) = assertion.body {
        results.extend(body::assert_body(
            &response.body,
            &response.body_bytes,
            body_assertions,
        ));
    }

    results
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::http::{HttpResponse, ResponseTimings};
    use crate::model::StatusAssertion;
    use std::collections::HashMap;

    /// An empty JSON-less response, for tests of other modules too.
    pub(crate) fn mock_response(status: u16) -> HttpResponse {
        HttpResponse {
            status,
            method: "GET".into(),
            certificate: None,
            url: String::new(),
            redirect_count: 0,
            headers: HashMap::new(),
            raw_headers: vec![],
            body_bytes: vec![],
            wire_bytes: 0,
            body: serde_json::Value::Null,
            duration_ms: 100,
            timings: ResponseTimings {
                ttfb: std::time::Duration::from_millis(50),
                body_read: std::time::Duration::from_millis(50),
            },
        }
    }

    #[test]
    fn run_assertions_status_only() {
        let assertion = Assertion {
            status: Some(StatusAssertion::Exact(200)),
            ..Assertion::default()
        };
        let response = mock_response(200);
        let results = run_assertions(&assertion, &response);
        assert_eq!(results.len(), 1);
        assert!(results[0].passed);
    }

    #[test]
    fn run_assertions_status_fails() {
        let assertion = Assertion {
            status: Some(StatusAssertion::Exact(200)),
            ..Assertion::default()
        };
        let response = mock_response(404);
        let results = run_assertions(&assertion, &response);
        assert_eq!(results.len(), 1);
        assert!(!results[0].passed);
    }

    #[test]
    fn run_assertions_no_assertions() {
        let assertion = Assertion::default();
        let response = mock_response(200);
        let results = run_assertions(&assertion, &response);
        assert!(results.is_empty());
    }

    #[test]
    fn run_assertions_ttfb_is_the_time_to_the_headers_not_the_total() {
        let assertion = Assertion {
            duration: Some("< 60ms".into()),
            ttfb: Some("< 60ms".into()),
            ..Assertion::default()
        };
        let results = run_assertions(&assertion, &mock_response(200));
        let outcome: Vec<(&str, bool)> = results
            .iter()
            .map(|r| (r.assertion.as_str(), r.passed))
            .collect();
        assert_eq!(outcome, [("duration", false), ("ttfb", true)]);
    }
}
