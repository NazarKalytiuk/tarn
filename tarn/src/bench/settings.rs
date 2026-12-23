//! What a `bench:` block and the flags of `tarn bench` say: how many
//! requests, how they are paced, and which limits the results must keep.
//!
//! Every source is a [`BenchSettings`] layer. [`BenchSettings::over`]
//! puts one layer on top of another and [`Plan::new`] reads the result.

use crate::duration::{parse_duration_ms, parse_ms};
use crate::model::{BenchSettings, BenchStage, LatencyLimits};
use indexmap::IndexMap;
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

/// A fixed rate that is kept for some time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stage {
    /// Requests started per second.
    pub rate: f64,
    pub lasts: Duration,
}

/// A percentile a limit can be about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Percentile {
    P50,
    P90,
    P95,
    P99,
}

impl Percentile {
    /// Its name in a `bench:` block and in results.
    pub fn name(self) -> &'static str {
        match self {
            Percentile::P50 => "p50",
            Percentile::P90 => "p90",
            Percentile::P95 => "p95",
            Percentile::P99 => "p99",
        }
    }

    pub fn percent(self) -> f64 {
        match self {
            Percentile::P50 => 50.0,
            Percentile::P90 => 90.0,
            Percentile::P95 => 95.0,
            Percentile::P99 => 99.0,
        }
    }
}

/// Measured value a limit is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Metric {
    Latency(Percentile),
    /// A metric of the `Server-Timing` header.
    ServerTiming(String, Percentile),
    ErrorRate,
    Throughput,
}

impl Metric {
    /// Its name in the gates of a result.
    pub fn gate(&self) -> String {
        match self {
            Metric::Latency(percentile) => format!("latency_{}_ms", percentile.name()),
            Metric::ServerTiming(name, percentile) => {
                format!("server_timing_{name}_{}_ms", percentile.name())
            }
            Metric::ErrorRate => "error_rate".into(),
            Metric::Throughput => "throughput_rps".into(),
        }
    }

    /// A value of the metric as results show it.
    pub fn show(&self, value: f64) -> String {
        match self {
            Metric::Throughput | Metric::ErrorRate => format!("{value:.2}"),
            _ => value.to_string(),
        }
    }
}

/// A limit such as `p95: "< 800ms"`.
#[derive(Debug, Clone, PartialEq)]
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
    /// Rates one after another, for `amount` together; empty without
    /// stages.
    pub stages: Vec<Stage>,
    pub warmup: Option<Amount>,
    /// How many times to measure.
    pub repeat: u64,
    /// Whether a broken limit ends the run.
    pub bail: bool,
    pub thresholds: Vec<Threshold>,
}

impl Plan {
    /// Read `settings`, with the defaults for what they leave open.
    pub fn new(settings: &BenchSettings) -> Result<Self, String> {
        if let Some((field, problem)) = settings.problems().into_iter().next() {
            return Err(format!("{field}: {problem}"));
        }
        let stages = settings.stages.iter().flatten();
        let stages: Vec<Stage> = stages.map(parse_stage).collect::<Result<_, _>>()?;
        let amount = match &settings.duration {
            _ if !stages.is_empty() => Amount::For(stages.iter().map(|s| s.lasts).sum()),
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
            stages,
            warmup: match &settings.warmup {
                Some(value) => parse_warmup(value)?,
                None => None,
            },
            repeat: settings.repeat.unwrap_or(1),
            bail: settings.bail.unwrap_or(false),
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
    /// rate and a ramp-up. Stages replace all four, and any of the four
    /// replaces the stages.
    pub fn over(self, base: &BenchSettings) -> BenchSettings {
        let mut base = base.clone();
        let own_amount = self.requests.is_some() || self.duration.is_some();
        let own_pace = self.rate.is_some() || self.ramp_up.is_some();
        if self.stages.is_some() {
            (base.requests, base.duration) = (None, None);
            (base.rate, base.ramp_up) = (None, None);
        } else if own_amount || own_pace {
            base.stages = None;
        }
        let (requests, duration) = if own_amount {
            (self.requests, self.duration)
        } else {
            (base.requests, base.duration)
        };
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
            stages: self.stages.or(base.stages),
            warmup: self.warmup.or(base.warmup),
            repeat: self.repeat.or(base.repeat),
            bail: self.bail.or(base.bail),
            p50: self.p50.or(base.p50),
            p90: self.p90.or(base.p90),
            p95: self.p95.or(base.p95),
            p99: self.p99.or(base.p99),
            error_rate: self.error_rate.or(base.error_rate),
            rps: self.rps.or(base.rps),
            server_timing: server_timing_over(self.server_timing, base.server_timing),
            data: self.data.or(base.data),
            mix: self.mix.or(base.mix),
        }
    }

    /// The limits that are set, as (field, metric, text).
    fn limits(&self) -> Vec<(String, Metric, &str)> {
        let mut limits = Vec::new();
        for (field, metric, spec) in [
            ("rps", Metric::Throughput, &self.rps),
            ("error_rate", Metric::ErrorRate, &self.error_rate),
            ("p50", Metric::Latency(Percentile::P50), &self.p50),
            ("p90", Metric::Latency(Percentile::P90), &self.p90),
            ("p95", Metric::Latency(Percentile::P95), &self.p95),
            ("p99", Metric::Latency(Percentile::P99), &self.p99),
        ] {
            limits.extend(spec.as_deref().map(|spec| (field.into(), metric, spec)));
        }
        for (name, own) in self.server_timing.iter().flatten() {
            for (percentile, spec) in own.set() {
                limits.push((
                    format!("server_timing.{name}.{}", percentile.name()),
                    Metric::ServerTiming(name.clone(), percentile),
                    spec,
                ));
            }
        }
        limits
    }

    /// What is wrong with the values, as (field, message).
    pub fn problems(&self) -> Vec<(String, String)> {
        let mut problems = Vec::new();
        let mut check = |field: &str, result: Result<(), String>| {
            if let Err(problem) = result {
                problems.push((field.to_string(), problem));
            }
        };
        let at_least_one = |value: Option<u64>| match value {
            Some(0) => Err("must be at least 1".to_string()),
            _ => Ok(()),
        };
        check("requests", at_least_one(self.requests));
        check("concurrency", at_least_one(self.concurrency));
        check("repeat", at_least_one(self.repeat));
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
        if let Some(stages) = &self.stages {
            if stages.is_empty() {
                check("stages", Err("needs at least one stage".into()));
            }
            for (index, stage) in stages.iter().enumerate() {
                check(&format!("stages[{index}]"), parse_stage(stage).map(drop));
            }
            let replaced = [
                ("requests", self.requests.is_some()),
                ("duration", self.duration.is_some()),
                ("rate", self.rate.is_some()),
                ("ramp_up", self.ramp_up.is_some()),
            ];
            for (field, _) in replaced.into_iter().filter(|(_, is_set)| *is_set) {
                let problem = format!(
                    "cannot be combined with `{field}`: each stage has its own rate and time"
                );
                check("stages", Err(problem));
            }
        }
        if let Some(warmup) = &self.warmup {
            check("warmup", parse_warmup(warmup).map(drop));
        }
        for (field, metric, spec) in self.limits() {
            check(&field, parse_threshold(metric, spec).map(drop));
        }
        for (name, own) in self.server_timing.iter().flatten() {
            if own.set().next().is_none() {
                let problem = "needs a limit: p50, p90, p95 or p99".to_string();
                check(&format!("server_timing.{name}"), Err(problem));
            }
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

impl LatencyLimits {
    /// The limits that are set.
    fn set(&self) -> impl Iterator<Item = (Percentile, &str)> {
        [
            (Percentile::P50, &self.p50),
            (Percentile::P90, &self.p90),
            (Percentile::P95, &self.p95),
            (Percentile::P99, &self.p99),
        ]
        .into_iter()
        .filter_map(|(percentile, spec)| Some((percentile, spec.as_deref()?)))
    }
}

/// The limits of `own` on top of those of `base`, one by one.
fn server_timing_over(
    own: Option<IndexMap<String, LatencyLimits>>,
    base: Option<IndexMap<String, LatencyLimits>>,
) -> Option<IndexMap<String, LatencyLimits>> {
    let (Some(own), Some(mut merged)) = (own.clone(), base.clone()) else {
        return own.or(base);
    };
    for (name, limits) in own {
        let base = merged.entry(name).or_default();
        *base = LatencyLimits {
            p50: limits.p50.or(base.p50.take()),
            p90: limits.p90.or(base.p90.take()),
            p95: limits.p95.or(base.p95.take()),
            p99: limits.p99.or(base.p99.take()),
        };
    }
    Some(merged)
}

impl std::str::FromStr for BenchStage {
    type Err = String;

    /// `50/s:1m`.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (rate, lasts) = s
            .split_once(':')
            .ok_or_else(|| format!("'{s}' is not RATE:TIME, such as 50/s:1m"))?;
        let stage = BenchStage {
            rate: rate.trim().into(),
            lasts: lasts.trim().into(),
        };
        parse_stage(&stage).map(|_| stage)
    }
}

fn parse_stage(stage: &BenchStage) -> Result<Stage, String> {
    Ok(Stage {
        rate: parse_rate(&stage.rate)?,
        lasts: parse_period(&stage.lasts)?,
    })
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
    let (example, wants_floor) = match &metric {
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
    let limit = match &metric {
        Metric::Throughput => value.parse::<f64>().map_err(|_| invalid())?,
        Metric::ErrorRate => value
            .strip_suffix('%')
            .unwrap_or(value)
            .trim()
            .parse::<f64>()
            .map_err(|_| invalid())?,
        _ => parse_ms(value).map_err(|_| invalid())?,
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
                stages: vec![],
                warmup: None,
                repeat: 1,
                bail: false,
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
                    metric: Metric::Latency(Percentile::P95),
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
            ("repeat: 0", "repeat"),
            ("stages: []", "stages"),
            (
                "stages: [{ rate: 5/s, for: 1s }, { rate: x, for: 1s }]",
                "stages[1]",
            ),
            ("stages: [{ rate: 5/s, for: 0s }]", "stages[0]"),
            ("requests: 5\nstages: [{ rate: 5/s, for: 1s }]", "stages"),
            ("duration: 5s\nstages: [{ rate: 5/s, for: 1s }]", "stages"),
            ("rate: 5/s\nstages: [{ rate: 5/s, for: 1s }]", "stages"),
            ("ramp_up: 5s\nstages: [{ rate: 5/s, for: 1s }]", "stages"),
            ("server_timing: { db: {} }", "server_timing.db"),
            (
                "server_timing: { db: { p95: 5ms } }",
                "server_timing.db.p95",
            ),
        ] {
            let settings = settings(yaml);
            let problems = settings.problems();
            let fields: Vec<_> = problems.iter().map(|(f, _)| f.as_str()).collect();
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

    #[test]
    fn stages_are_read_and_last_as_long_as_all_of_them() {
        let plan = Plan::new(&settings(
            "stages: [{ rate: 50/s, for: 1m }, { rate: 90/m, for: 500ms }]\nrepeat: 3\nbail: true",
        ))
        .unwrap();
        let stage = |rate, ms| Stage {
            rate,
            lasts: Duration::from_millis(ms),
        };
        assert_eq!(plan.stages, [stage(50.0, 60_000), stage(1.5, 500)]);
        assert_eq!(plan.amount, Amount::For(Duration::from_millis(60_500)));
        assert_eq!((plan.repeat, plan.bail), (3, true));

        let flag: BenchStage = " 50/s : 1m".parse().unwrap();
        assert_eq!((flag.rate.as_str(), flag.lasts.as_str()), ("50/s", "1m"));
        for bad in ["", "50/s", "50/s:", "fast:1m", "50/s:0s"] {
            assert!(bad.parse::<BenchStage>().is_err(), "{bad}");
        }
    }

    #[test]
    fn stages_replace_the_amount_and_the_pace_and_the_other_way_round() {
        let stages = "stages: [{ rate: 5/s, for: 1s }]\nconcurrency: 7";
        let merged = settings(stages).over(&settings("duration: 5s\nramp_up: 1s"));
        assert!(merged.problems().is_empty(), "{:?}", merged.problems());
        assert_eq!((&merged.duration, &merged.ramp_up), (&None, &None));
        for own in ["requests: 5", "duration: 5s", "rate: 5/s", "ramp_up: 5s"] {
            let merged = settings(own).over(&settings(stages));
            assert_eq!(merged.stages, None, "{own}");
            assert_eq!(merged.concurrency, Some(7), "{own}");
        }
        let kept = settings("concurrency: 1").over(&settings(stages));
        assert_eq!(kept.stages.unwrap().len(), 1);
    }

    #[test]
    fn limits_of_the_server_timing_are_merged_one_by_one() {
        let base = settings(
            "server_timing: { db: { p50: '< 1ms', p95: '< 2ms' }, app: { p99: '< 3ms' } }",
        );
        let merged = settings("server_timing: { db: { p95: '< 0.5ms' } }").over(&base);
        let limits: Vec<_> = Plan::new(&merged)
            .unwrap()
            .thresholds
            .iter()
            .map(|t| (t.metric.gate(), t.limit))
            .collect();
        assert_eq!(
            limits,
            [
                ("server_timing_db_p50_ms".to_string(), 1.0),
                ("server_timing_db_p95_ms".to_string(), 0.5),
                ("server_timing_app_p99_ms".to_string(), 3.0),
            ]
        );
        let kept = settings("requests: 5").over(&base);
        assert_eq!(kept.server_timing, base.server_timing);
    }
}
