//! Numbers of a benchmark, gathered as the results arrive. Memory grows
//! with the spread of the latencies and the length of the run, not with
//! the number of requests.

use serde::Serialize;
use std::collections::BTreeMap;
use std::time::Duration;

/// Requests needed before the 99.9th percentile says anything.
const MIN_REQUESTS_FOR_P999: u64 = 1_000;

/// How many different error messages a report shows.
const MAX_ERRORS: usize = 10;

/// How often each latency, in whole milliseconds, was seen.
#[derive(Debug, Clone, Default)]
pub struct Histogram {
    counts: BTreeMap<u64, u64>,
    total: u64,
}

impl Histogram {
    pub fn record(&mut self, ms: u64) {
        *self.counts.entry(ms).or_insert(0) += 1;
        self.total += 1;
    }

    pub fn len(&self) -> u64 {
        self.total
    }

    pub fn is_empty(&self) -> bool {
        self.total == 0
    }

    /// The value at the nearest rank; 0 when nothing was recorded.
    pub fn percentile(&self, percent: f64) -> u64 {
        let rank = (percent / 100.0 * self.total.saturating_sub(1) as f64).round() as u64;
        let mut seen = 0;
        for (&ms, &count) in &self.counts {
            seen += count;
            if seen > rank {
                return ms;
            }
        }
        0
    }

    pub fn summary(&self) -> LatencyStats {
        let total = self.total.max(1) as f64;
        let weighted = |value: &dyn Fn(f64) -> f64| {
            self.counts
                .iter()
                .map(|(&ms, &count)| value(ms as f64) * count as f64)
                // `sum` of nothing is -0.0.
                .fold(0.0, |sum, value| sum + value)
                / total
        };
        let mean = weighted(&|ms| ms);
        let variance = weighted(&|ms| (ms - mean).powi(2));
        LatencyStats {
            min_ms: self.counts.keys().next().copied().unwrap_or(0),
            max_ms: self.counts.keys().next_back().copied().unwrap_or(0),
            mean_ms: round2(mean),
            median_ms: self.percentile(50.0),
            p90_ms: self.percentile(90.0),
            p95_ms: self.percentile(95.0),
            p99_ms: self.percentile(99.0),
            p999_ms: (self.total >= MIN_REQUESTS_FOR_P999).then(|| self.percentile(99.9)),
            stdev_ms: round2(variance.sqrt()),
        }
    }
}

pub fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

/// `count` per second over `duration`, 0 for no time at all.
pub fn per_second(count: u64, duration: Duration) -> f64 {
    if duration.is_zero() {
        0.0
    } else {
        round2(count as f64 / duration.as_secs_f64())
    }
}

pub fn percent(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        0.0
    } else {
        part as f64 / whole as f64 * 100.0
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct LatencyStats {
    pub min_ms: u64,
    pub max_ms: u64,
    pub mean_ms: f64,
    pub median_ms: u64,
    pub p90_ms: u64,
    pub p95_ms: u64,
    pub p99_ms: u64,
    /// Left out below 1000 requests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p999_ms: Option<u64>,
    pub stdev_ms: f64,
}

/// Size of the response bodies in bytes.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ResponseSize {
    /// As received, compressed or not.
    pub wire: SizeStats,
    /// After decompression.
    pub decoded: SizeStats,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SizeStats {
    pub avg_bytes: u64,
    pub max_bytes: u64,
}

#[derive(Debug, Clone, Default)]
struct SizeSum {
    count: u64,
    sum: u64,
    max: u64,
}

impl SizeSum {
    fn record(&mut self, bytes: u64) {
        self.count += 1;
        self.sum += bytes;
        self.max = self.max.max(bytes);
    }

    fn stats(&self) -> SizeStats {
        SizeStats {
            avg_bytes: self.sum / self.count.max(1),
            max_bytes: self.max,
        }
    }
}

/// One finished request.
#[derive(Debug, Clone, Default)]
pub struct Sample {
    /// 0 when there was no response.
    pub status: u16,
    pub error: Option<String>,
    /// From the send, or from the scheduled start at a fixed rate, to the
    /// end of the response or the failure.
    pub latency_ms: u64,
    /// From the send to the end of the response or the failure.
    pub service_ms: u64,
    pub ttfb_ms: u64,
    pub body_read_ms: u64,
    pub wire_bytes: u64,
    pub decoded_bytes: u64,
}

/// One interval of the time series. Latencies are of the successful
/// requests that finished in it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IntervalStats {
    /// Start of the interval, from the start of the benchmark.
    pub start_ms: u64,
    pub requests: u64,
    pub errors: u64,
    pub rps: f64,
    pub p50_ms: Option<u64>,
    pub p95_ms: Option<u64>,
    pub p99_ms: Option<u64>,
}

/// Cuts the run into intervals of equal length as results arrive.
#[derive(Debug)]
struct Series {
    interval: Duration,
    done: Vec<IntervalStats>,
    latencies: Histogram,
    requests: u64,
    errors: u64,
}

impl Series {
    fn record(&mut self, at: Duration, sample: &Sample) {
        self.close_until(at);
        self.requests += 1;
        if sample.error.is_some() {
            self.errors += 1;
        } else {
            self.latencies.record(sample.latency_ms);
        }
    }

    /// Finish every interval that ends at or before `at`.
    fn close_until(&mut self, at: Duration) {
        while self.current_start() + self.interval <= at {
            self.close(self.interval);
        }
    }

    fn current_start(&self) -> Duration {
        self.interval * self.done.len() as u32
    }

    fn close(&mut self, length: Duration) {
        let latencies = std::mem::take(&mut self.latencies);
        let requests = std::mem::take(&mut self.requests);
        let at = |percent| (!latencies.is_empty()).then(|| latencies.percentile(percent));
        self.done.push(IntervalStats {
            start_ms: self.current_start().as_millis() as u64,
            requests,
            errors: std::mem::take(&mut self.errors),
            rps: per_second(requests, length),
            p50_ms: at(50.0),
            p95_ms: at(95.0),
            p99_ms: at(99.0),
        });
    }

    fn finish(mut self, end: Duration) -> Vec<IntervalStats> {
        self.close_until(end);
        let rest = end.saturating_sub(self.current_start());
        if self.requests > 0 {
            self.close(rest);
        }
        self.done
    }
}

/// Everything known about the requests of one step, or of a whole run.
#[derive(Debug)]
pub struct Recorder {
    ok: Histogram,
    failed: Histogram,
    service: Histogram,
    ttfb: Histogram,
    body_read: Histogram,
    wire: SizeSum,
    decoded: SizeSum,
    status_codes: BTreeMap<u16, u64>,
    errors: Vec<String>,
    series: Series,
    /// When every worker has started; results from then on are counted
    /// apart.
    ramped_at: Duration,
    after_ramp: u64,
}

impl Recorder {
    pub fn new(interval: Duration, ramped_at: Duration) -> Self {
        Self {
            ok: Histogram::default(),
            failed: Histogram::default(),
            service: Histogram::default(),
            ttfb: Histogram::default(),
            body_read: Histogram::default(),
            wire: SizeSum::default(),
            decoded: SizeSum::default(),
            status_codes: BTreeMap::new(),
            errors: Vec::new(),
            series: Series {
                interval,
                done: Vec::new(),
                latencies: Histogram::default(),
                requests: 0,
                errors: 0,
            },
            ramped_at,
            after_ramp: 0,
        }
    }

    /// Count a request that finished `at` after the start. Calls come in
    /// the order of time.
    pub fn record(&mut self, at: Duration, sample: &Sample) {
        self.series.record(at, sample);
        if at >= self.ramped_at {
            self.after_ramp += 1;
        }
        if sample.status > 0 {
            *self.status_codes.entry(sample.status).or_insert(0) += 1;
            self.wire.record(sample.wire_bytes);
            self.decoded.record(sample.decoded_bytes);
        }
        match &sample.error {
            Some(error) => {
                self.failed.record(sample.latency_ms);
                if self.errors.len() < MAX_ERRORS && !self.errors.contains(error) {
                    self.errors.push(error.clone());
                }
            }
            None => {
                self.ok.record(sample.latency_ms);
                self.service.record(sample.service_ms);
                self.ttfb.record(sample.ttfb_ms);
                self.body_read.record(sample.body_read_ms);
            }
        }
    }

    pub fn requests(&self) -> u64 {
        self.ok.len() + self.failed.len()
    }

    pub fn failures(&self) -> u64 {
        self.failed.len()
    }

    pub fn latencies(&self) -> &Histogram {
        &self.ok
    }

    /// The numbers of a run that lasted `elapsed`. Throughput is taken
    /// once every worker runs, when at least `concurrency` requests
    /// finished after that; before it, workers are still being added.
    pub fn finish(self, elapsed: Duration, concurrency: u64) -> Summary {
        let requests = self.requests();
        let steady =
            !self.ramped_at.is_zero() && self.after_ramp >= concurrency && elapsed > self.ramped_at;
        let throughput_rps = if steady {
            per_second(self.after_ramp, elapsed - self.ramped_at)
        } else {
            per_second(requests, elapsed)
        };
        Summary {
            requests,
            failed: self.failed.len(),
            elapsed,
            throughput_rps,
            steady,
            latency: self.ok.summary(),
            failed_latency: (!self.failed.is_empty()).then(|| self.failed.summary()),
            service: self.service.summary(),
            ttfb: self.ttfb.summary(),
            body_read: self.body_read.summary(),
            response_size: (self.wire.count > 0).then(|| ResponseSize {
                wire: self.wire.stats(),
                decoded: self.decoded.stats(),
            }),
            status_codes: self.status_codes,
            errors: self.errors,
            intervals: self.series.finish(elapsed),
        }
    }
}

/// What a [`Recorder`] adds up to.
#[derive(Debug, Clone)]
pub struct Summary {
    pub requests: u64,
    pub failed: u64,
    pub elapsed: Duration,
    pub throughput_rps: f64,
    /// Whether the throughput leaves the ramp-up out.
    pub steady: bool,
    pub latency: LatencyStats,
    pub failed_latency: Option<LatencyStats>,
    pub service: LatencyStats,
    pub ttfb: LatencyStats,
    pub body_read: LatencyStats,
    pub response_size: Option<ResponseSize>,
    pub status_codes: BTreeMap<u16, u64>,
    pub errors: Vec<String>,
    pub intervals: Vec<IntervalStats>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    fn ok(latency_ms: u64) -> Sample {
        Sample {
            status: 200,
            latency_ms,
            service_ms: latency_ms,
            wire_bytes: 10,
            decoded_bytes: 40,
            ..Sample::default()
        }
    }

    fn failed(latency_ms: u64, error: &str) -> Sample {
        Sample {
            error: Some(error.into()),
            latency_ms,
            ..Sample::default()
        }
    }

    fn histogram(values: impl IntoIterator<Item = u64>) -> Histogram {
        let mut histogram = Histogram::default();
        values.into_iter().for_each(|ms| histogram.record(ms));
        histogram
    }

    #[test]
    fn percentiles_take_the_nearest_rank() {
        let hundred = histogram((1..=100).rev());
        assert_eq!(hundred.percentile(50.0), 51);
        assert_eq!(hundred.percentile(90.0), 90);
        assert_eq!(hundred.percentile(95.0), 95);
        assert_eq!(hundred.percentile(99.0), 99);
        assert_eq!(hundred.percentile(100.0), 100);
        assert_eq!(histogram([7]).percentile(99.0), 7);
        assert_eq!(Histogram::default().percentile(50.0), 0);
    }

    #[test]
    fn a_summary_weighs_repeated_values() {
        let stats = histogram([10, 10, 10, 50]).summary();
        assert_eq!((stats.min_ms, stats.max_ms), (10, 50));
        assert_eq!(stats.mean_ms, 20.0);
        assert_eq!(stats.stdev_ms, 17.32);
        let empty = Histogram::default().summary();
        assert_eq!(empty, LatencyStats::default());
        assert!(empty.mean_ms.is_sign_positive() && empty.stdev_ms.is_sign_positive());
    }

    #[test]
    fn p999_needs_a_thousand_requests() {
        assert_eq!(histogram(1..=999).summary().p999_ms, None);
        assert_eq!(histogram(1..=1000).summary().p999_ms, Some(999));
        let json = serde_json::to_value(histogram([1]).summary()).unwrap();
        assert!(json.get("p999_ms").is_none());
    }

    #[test]
    fn failed_requests_are_timed_apart_from_successful_ones() {
        let mut recorder = Recorder::new(SECOND, Duration::ZERO);
        recorder.record(ms(10), &ok(10));
        recorder.record(ms(5000), &failed(5000, "timed out"));
        recorder.record(ms(5001), &failed(4000, "timed out"));
        let summary = recorder.finish(ms(5001), 1);
        assert_eq!((summary.requests, summary.failed), (3, 2));
        assert_eq!(summary.latency.max_ms, 10);
        let failures = summary.failed_latency.unwrap();
        assert_eq!((failures.min_ms, failures.max_ms), (4000, 5000));
        assert_eq!(summary.errors, ["timed out"]);
        assert_eq!(summary.status_codes, BTreeMap::from([(200, 1)]));
        let size = summary.response_size.unwrap();
        assert_eq!(size.wire.avg_bytes, 10);
        assert_eq!(size.decoded.max_bytes, 40);
    }

    #[test]
    fn at_most_ten_different_errors_are_kept() {
        let mut recorder = Recorder::new(SECOND, Duration::ZERO);
        for i in 0..20 {
            recorder.record(ms(i), &failed(1, &format!("error {i}")));
        }
        assert_eq!(recorder.finish(SECOND, 1).errors.len(), 10);
    }

    #[test]
    fn throughput_is_taken_after_the_ramp_up() {
        let mut recorder = Recorder::new(SECOND, SECOND);
        recorder.record(ms(500), &ok(1));
        for i in 0..20 {
            recorder.record(ms(1000 + i * 50), &ok(1));
        }
        let summary = recorder.finish(ms(2000), 2);
        assert!(summary.steady);
        assert_eq!(summary.throughput_rps, 20.0);
    }

    #[test]
    fn a_run_that_ends_with_its_ramp_up_counts_as_a_whole() {
        let mut recorder = Recorder::new(SECOND, ms(900));
        for i in 0..10 {
            recorder.record(ms(i * 100), &ok(1));
        }
        let summary = recorder.finish(ms(1000), 10);
        assert!(!summary.steady);
        assert_eq!(summary.throughput_rps, 10.0);
    }

    #[test]
    fn the_series_has_every_interval_even_an_empty_one() {
        let mut recorder = Recorder::new(SECOND, Duration::ZERO);
        recorder.record(ms(100), &ok(5));
        recorder.record(ms(999), &failed(9, "x"));
        recorder.record(ms(2000), &ok(7));
        let intervals = recorder.finish(ms(2500), 1).intervals;
        let shape: Vec<_> = intervals
            .iter()
            .map(|i| (i.start_ms, i.requests, i.errors, i.rps, i.p50_ms))
            .collect();
        assert_eq!(
            shape,
            [
                (0, 2, 1, 2.0, Some(5)),
                (1000, 0, 0, 0.0, None),
                (2000, 1, 0, 2.0, Some(7)),
            ]
        );
    }

    #[test]
    fn no_time_and_no_requests_do_not_divide_by_zero() {
        assert_eq!(per_second(5, Duration::ZERO), 0.0);
        assert_eq!(percent(1, 0), 0.0);
        assert_eq!(percent(1, 4), 25.0);
    }
}
