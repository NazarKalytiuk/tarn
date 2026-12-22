//! What a `bench:` block and the flags of `tarn bench` say: how many
//! requests, how they are paced, and which limits the results must keep.
//!
//! Every source is a [`BenchSettings`] layer. [`BenchSettings::over`]
//! puts one layer on top of another and [`Plan::new`] reads the result.

use crate::duration::parse_duration_ms;
use crate::model::BenchSettings;
use std::time::Duration;

/// Requests sent when nothing says how many.
pub const DEFAULT_REQUESTS: u64 = 100;
/// Requests in flight when nothing says how many.
pub const DEFAULT_CONCURRENCY: u64 = 10;

/// How much to send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Amount {
    Requests(u64),
    For(Duration),
}

/// Measured value a limit is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metric {
    P50,
    P90,
    P95,
    P99,
    ErrorRate,
    Throughput,
}

/// A limit such as `p95: "< 800ms"`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Threshold {
    pub metric: Metric,
    pub comparison: Comparison,
    pub limit: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
}

impl Comparison {
    pub fn holds(self, actual: f64, limit: f64) -> bool {
        match self {
            Comparison::Less => actual < limit,
            Comparison::LessOrEqual => actual <= limit,
            Comparison::Greater => actual > limit,
            Comparison::GreaterOrEqual => actual >= limit,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Comparison::Less => "<",
            Comparison::LessOrEqual => "<=",
            Comparison::Greater => ">",
            Comparison::GreaterOrEqual => ">=",
        }
    }
}

/// The load and limits of one benchmark.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub amount: Amount,
    pub concurrency: u64,
    /// Requests started per second, whatever the responses do.
    pub rate: Option<f64>,
    pub ramp_up: Option<Duration>,
    pub warmup: Option<Amount>,
    pub thresholds: Vec<Threshold>,
}

impl Plan {
    /// Read `settings`, with the defaults for what they leave open.
    pub fn new(settings: &BenchSettings) -> Result<Self, String> {
        if let Some((field, problem)) = settings.problems().into_iter().next() {
            return Err(format!("{field}: {problem}"));
        }
        let amount = match &settings.duration {
            Some(duration) => Amount::For(parse_period(duration)?),
            None => Amount::Requests(settings.requests.unwrap_or(DEFAULT_REQUESTS)),
        };
        let mut thresholds = Vec::new();
        for (_, metric, spec) in settings.limits() {
            thresholds.push(parse_threshold(metric, spec)?);
        }
        Ok(Self {
            amount,
            concurrency: settings.concurrency.unwrap_or(DEFAULT_CONCURRENCY),
            rate: settings.rate.as_deref().map(parse_rate).transpose()?,
            ramp_up: match settings.ramp_up.as_deref().map(parse_duration_ms) {
                None | Some(Ok(0)) => None,
                Some(ms) => Some(Duration::from_millis(ms?)),
            },
            warmup: match &settings.warmup {
                Some(value) => parse_warmup(value)?,
                None => None,
            },
            thresholds,
        })
    }

    /// Whether failed requests are for a limit to judge.
    pub fn limits_error_rate(&self) -> bool {
        self.thresholds
            .iter()
            .any(|threshold| threshold.metric == Metric::ErrorRate)
    }
}

impl BenchSettings {
    /// These settings, with `base` for what they leave open. The number
    /// of requests and the duration replace each other, and so do a fixed
    /// rate and a ramp-up.
    pub fn over(self, base: &BenchSettings) -> BenchSettings {
        let base = base.clone();
        let own_amount = self.requests.is_some() || self.duration.is_some();
        let (requests, duration) = if own_amount {
            (self.requests, self.duration)
        } else {
            (base.requests, base.duration)
        };
        let own_pace = self.rate.is_some() || self.ramp_up.is_some();
        let (rate, ramp_up) = if own_pace {
            (self.rate, self.ramp_up)
        } else {
            (base.rate, base.ramp_up)
        };
        BenchSettings {
            requests,
            duration,
            concurrency: self.concurrency.or(base.concurrency),
            rate,
            ramp_up,
            warmup: self.warmup.or(base.warmup),
            p50: self.p50.or(base.p50),
            p90: self.p90.or(base.p90),
            p95: self.p95.or(base.p95),
            p99: self.p99.or(base.p99),
            error_rate: self.error_rate.or(base.error_rate),
            rps: self.rps.or(base.rps),
            data: self.data.or(base.data),
            mix: self.mix.or(base.mix),
        }
    }

    /// The limits that are set, as (field, metric, text).
    fn limits(&self) -> Vec<(&'static str, Metric, &str)> {
        [
            ("rps", Metric::Throughput, &self.rps),
            ("error_rate", Metric::ErrorRate, &self.error_rate),
            ("p50", Metric::P50, &self.p50),
            ("p90", Metric::P90, &self.p90),
            ("p95", Metric::P95, &self.p95),
            ("p99", Metric::P99, &self.p99),
        ]
        .into_iter()
        .filter_map(|(field, metric, spec)| Some((field, metric, spec.as_deref()?)))
        .collect()
    }

    /// What is wrong with the values, as (field, message).
    pub fn problems(&self) -> Vec<(&'static str, String)> {
        let mut problems = Vec::new();
        let mut check = |field: &'static str, result: Result<(), String>| {
            if let Err(problem) = result {
                problems.push((field, problem));
            }
        };
        let at_least_one = |value: Option<u64>| match value {
            Some(0) => Err("must be at least 1".to_string()),
            _ => Ok(()),
        };
        check("requests", at_least_one(self.requests));
        check("concurrency", at_least_one(self.concurrency));
        if let Some(duration) = &self.duration {
            check("duration", parse_period(duration).map(drop));
            if self.requests.is_some() {
                check(
                    "duration",
                    Err("cannot be combined with `requests`; keep one of them".into()),
                );
            }
        }
        if let Some(rate) = &self.rate {
            check("rate", parse_rate(rate).map(drop));
            if self.ramp_up.is_some() {
                check(
                    "rate",
                    Err("cannot be combined with `ramp_up`; keep one of them".into()),
                );
            }
        }
        if let Some(ramp_up) = &self.ramp_up {
            check("ramp_up", parse_duration_ms(ramp_up).map(drop));
        }
        if let Some(warmup) = &self.warmup {
            check("warmup", parse_warmup(warmup).map(drop));
        }
        for (field, metric, spec) in self.limits() {
            check(field, parse_threshold(metric, spec).map(drop));
        }
        if let Some(mix) = &self.mix {
            if mix.is_empty() || mix.values().any(|weight| *weight == 0) {
                check(
                    "mix",
                    Err("needs at least one test, each with a weight of at least 1".into()),
                );
            }
        }
        problems
    }
}

/// A duration longer than zero.
fn parse_period(spec: &str) -> Result<Duration, String> {
    match parse_duration_ms(spec)? {
        0 => Err(format!("invalid duration '{spec}': must be longer than 0")),
        ms => Ok(Duration::from_millis(ms)),
    }
}

/// `20/s`, `90/m` or a bare number of requests per second.
fn parse_rate(spec: &str) -> Result<f64, String> {
    let trimmed = spec.trim();
    let (number, per_seconds) = if let Some(n) = trimmed.strip_suffix("/s") {
        (n, 1.0)
    } else if let Some(n) = trimmed.strip_suffix("/m") {
        (n, 60.0)
    } else {
        (trimmed, 1.0)
    };
    match number.trim().parse::<f64>() {
        Ok(value) if value.is_finite() && value > 0.0 => Ok(value / per_seconds),
        _ => Err(format!(
            "invalid rate '{spec}': use requests per second (20/s) or per minute (90/m)"
        )),
    }
}

/// A number of requests (`20`) or a time (`5s`). `0` means no warm-up.
fn parse_warmup(value: &serde_yaml::Value) -> Result<Option<Amount>, String> {
    let invalid = || {
        "invalid warmup: use a number of requests (20) or a duration with its unit (5s)".to_string()
    };
    let amount = match value {
        serde_yaml::Value::Number(number) => Amount::Requests(number.as_u64().ok_or_else(invalid)?),
        serde_yaml::Value::String(text) => match text.trim().parse::<u64>() {
            Ok(requests) => Amount::Requests(requests),
            Err(_) => Amount::For(Duration::from_millis(
                parse_duration_ms(text).map_err(|_| invalid())?,
            )),
        },
        _ => return Err(invalid()),
    };
    Ok(match amount {
        Amount::Requests(0) | Amount::For(Duration::ZERO) => None,
        amount => Some(amount),
    })
}

fn parse_threshold(metric: Metric, spec: &str) -> Result<Threshold, String> {
    let (example, wants_floor) = match metric {
        Metric::Throughput => ("\"> 50\"", true),
        Metric::ErrorRate => ("\"< 1%\"", false),
        _ => ("\"< 800ms\"", false),
    };
    let invalid = || format!("invalid limit '{spec}': write it like {example}");
    let trimmed = spec.trim();
    let (comparison, value) = [
        Comparison::LessOrEqual,
        Comparison::GreaterOrEqual,
        Comparison::Less,
        Comparison::Greater,
    ]
    .into_iter()
    .find_map(|c| Some((c, trimmed.strip_prefix(c.as_str())?.trim())))
    .ok_or_else(invalid)?;
    let is_floor = matches!(comparison, Comparison::Greater | Comparison::GreaterOrEqual);
    if is_floor != wants_floor {
        return Err(invalid());
    }
    let limit = match metric {
        Metric::Throughput => value.parse::<f64>().map_err(|_| invalid())?,
        Metric::ErrorRate => value
            .strip_suffix('%')
            .unwrap_or(value)
            .trim()
            .parse::<f64>()
            .map_err(|_| invalid())?,
        _ => parse_duration_ms(value).map_err(|_| invalid())? as f64,
    };
    if !limit.is_finite() || limit < 0.0 {
        return Err(invalid());
    }
    Ok(Threshold {
        metric,
        comparison,
        limit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(yaml: &str) -> BenchSettings {
        serde_yaml::from_str(yaml).unwrap()
    }

    #[test]
    fn nothing_set_gives_the_defaults() {
        assert_eq!(
            Plan::new(&BenchSettings::default()).unwrap(),
            Plan {
                amount: Amount::Requests(100),
                concurrency: 10,
                rate: None,
                ramp_up: None,
                warmup: None,
                thresholds: vec![],
            }
        );
    }

    #[test]
    fn every_field_is_read() {
        let plan = Plan::new(&settings(
            "duration: 5m\nconcurrency: 3\nrate: 90/m\nwarmup: 5s\np95: \"< 800ms\"\nerror_rate: \"<= 1%\"\nrps: \"> 50\"",
        ))
        .unwrap();
        assert_eq!(plan.amount, Amount::For(Duration::from_secs(300)));
        assert_eq!(plan.concurrency, 3);
        assert_eq!(plan.rate, Some(1.5));
        assert_eq!(plan.warmup, Some(Amount::For(Duration::from_secs(5))));
        assert_eq!(
            plan.thresholds,
            vec![
                Threshold {
                    metric: Metric::Throughput,
                    comparison: Comparison::Greater,
                    limit: 50.0
                },
                Threshold {
                    metric: Metric::ErrorRate,
                    comparison: Comparison::LessOrEqual,
                    limit: 1.0
                },
                Threshold {
                    metric: Metric::P95,
                    comparison: Comparison::Less,
                    limit: 800.0
                },
            ]
        );
        assert!(plan.limits_error_rate());
    }

    #[test]
    fn a_layer_replaces_the_amount_and_the_pace_as_a_whole() {
        let base = settings("requests: 200\nramp_up: 2s\nconcurrency: 5\np95: \"< 1s\"");
        let merged = settings("duration: 10s\nrate: 20/s").over(&base);
        assert_eq!(merged.requests, None);
        assert_eq!(merged.duration.as_deref(), Some("10s"));
        assert_eq!(merged.ramp_up, None);
        assert_eq!(merged.rate.as_deref(), Some("20/s"));
        assert_eq!(merged.concurrency, Some(5));
        assert_eq!(merged.p95.as_deref(), Some("< 1s"));

        let kept = settings("concurrency: 1").over(&base);
        assert_eq!(kept.requests, Some(200));
        assert_eq!(kept.ramp_up.as_deref(), Some("2s"));
        assert_eq!(kept.concurrency, Some(1));
    }

    #[test]
    fn each_bad_value_is_named() {
        for (yaml, field) in [
            ("requests: 0", "requests"),
            ("concurrency: 0", "concurrency"),
            ("duration: 0s", "duration"),
            ("duration: soon", "duration"),
            ("requests: 5\nduration: 5s", "duration"),
            ("rate: fast", "rate"),
            ("rate: 0/s", "rate"),
            ("rate: 5/s\nramp_up: 1s", "rate"),
            ("ramp_up: later", "ramp_up"),
            ("warmup: some", "warmup"),
            ("warmup: -1", "warmup"),
            ("warmup: [1]", "warmup"),
            ("p50: 800ms", "p50"),
            ("p90: \"> 800ms\"", "p90"),
            ("p95: \"< fast\"", "p95"),
            ("p99: \"<\"", "p99"),
            ("error_rate: \"< -1%\"", "error_rate"),
            ("rps: \"< 50\"", "rps"),
            ("mix: {}", "mix"),
            ("mix: { a: 0 }", "mix"),
        ] {
            let settings = settings(yaml);
            let fields: Vec<_> = settings.problems().iter().map(|(f, _)| *f).collect();
            assert_eq!(fields, [field], "{yaml}");
            assert!(Plan::new(&settings).unwrap_err().starts_with(field));
        }
    }

    #[test]
    fn a_warmup_is_a_count_or_a_time() {
        let warmup = |yaml| parse_warmup(&serde_yaml::from_str(yaml).unwrap()).unwrap();
        assert_eq!(warmup("10"), Some(Amount::Requests(10)));
        assert_eq!(warmup("\"10\""), Some(Amount::Requests(10)));
        assert_eq!(
            warmup("500ms"),
            Some(Amount::For(Duration::from_millis(500)))
        );
        assert_eq!(warmup("0"), None);
        assert_eq!(warmup("0s"), None);
    }

    #[test]
    fn comparisons_differ_at_the_limit() {
        assert!(!Comparison::Less.holds(5.0, 5.0));
        assert!(Comparison::LessOrEqual.holds(5.0, 5.0));
        assert!(!Comparison::Greater.holds(5.0, 5.0));
        assert!(Comparison::GreaterOrEqual.holds(5.0, 5.0));
        assert!(Comparison::Less.holds(4.0, 5.0) && !Comparison::Less.holds(6.0, 5.0));
        assert!(Comparison::Greater.holds(6.0, 5.0) && !Comparison::Greater.holds(4.0, 5.0));
    }
}
