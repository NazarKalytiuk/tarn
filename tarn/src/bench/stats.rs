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

/// How many different `Server-Timing` metrics are kept: a server that
/// puts an id into the name must not fill the memory.
const MAX_SERVER_METRICS: usize = 50;

/// How often each latency was seen. Kept in microseconds with four
/// significant digits, so that a long run does not fill the memory; the
/// smallest, the largest and the sum are exact.
#[derive(Debug, Clone, Default)]
pub struct Histogram {
    counts: BTreeMap<u64, u64>,
    total: u64,
    min_us: u64,
    max_us: u64,
    sum_us: u64,
}

impl Histogram {
    pub fn record(&mut self, latency: Duration) {
        let us = latency.as_micros() as u64;
        *self.counts.entry(four_digits(us)).or_insert(0) += 1;
        self.min_us = if self.total == 0 {
            us
        } else {
            self.min_us.min(us)
        };
        self.max_us = self.max_us.max(us);
        self.sum_us += us;
        self.total += 1;
    }

    pub fn len(&self) -> u64 {
        self.total
    }

    pub fn is_empty(&self) -> bool {
        self.total == 0
    }

    /// The value at the nearest rank in milliseconds; 0 when nothing was
    /// recorded.
    pub fn percentile(&self, percent: f64) -> f64 {
        let rank = (percent / 100.0 * self.total.saturating_sub(1) as f64).round() as u64;
        let mut seen = 0;
        for (&us, &count) in &self.counts {
            seen += count;
            if seen > rank {
                return to_ms(us.clamp(self.min_us, self.max_us));
            }
        }
        0.0
    }

    pub fn summary(&self) -> LatencyStats {
        let total = self.total.max(1) as f64;
        let mean = self.sum_us as f64 / total;
        let squares = self
            .counts
            .iter()
            .map(|(&us, &count)| (us as f64 - mean).powi(2) * count as f64)
            // `sum` of nothing is -0.0.
            .fold(0.0, |sum, square| sum + square);
        LatencyStats {
            min_ms: to_ms(self.min_us),
            max_ms: to_ms(self.max_us),
            mean_ms: round3(mean / 1000.0),
            median_ms: self.percentile(50.0),
            p90_ms: self.percentile(90.0),
            p95_ms: self.percentile(95.0),
            p99_ms: self.percentile(99.0),
            p999_ms: (self.total >= MIN_REQUESTS_FOR_P999).then(|| self.percentile(99.9)),
            stdev_ms: round3((squares / total).sqrt() / 1000.0),
        }
    }
}

/// `value` rounded to four significant digits.
fn four_digits(value: u64) -> u64 {
    let mut step = 1;
    while value / step >= 10_000 {
        step *= 10;
    }
    (value + step / 2) / step * step
}

fn to_ms(us: u64) -> f64 {
    us as f64 / 1000.0
}

/// Milliseconds to the microsecond.
fn round3(ms: f64) -> f64 {
    (ms * 1000.0).round() / 1000.0
}

/// The middle value, or the mean of the two in the middle.
fn median(mut values: Vec<f64>) -> Option<f64> {
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    match values.len() {
        0 => None,
        n if n % 2 == 1 => Some(values[middle]),
        _ => Some((values[middle - 1] + values[middle]) / 2.0),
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
    pub min_ms: f64,
    pub max_ms: f64,
    pub mean_ms: f64,
    pub median_ms: f64,
    pub p90_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    /// Left out below 1000 requests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p999_ms: Option<f64>,
    pub stdev_ms: f64,
}

impl LatencyStats {
    /// The runs of a repeated benchmark as one, each with its number of
    /// requests: the medians of their percentiles, and the extremes, mean
    /// and deviation of all requests.
    pub fn merge(runs: &[(u64, &LatencyStats)]) -> LatencyStats {
        // A run without a request has no percentiles.
        let runs: Vec<_> = runs.iter().filter(|(count, _)| *count > 0).collect();
        let middle = |of: fn(&LatencyStats) -> f64| {
            let values = runs.iter().map(|(_, stats)| of(stats)).collect();
            round3(median(values).unwrap_or_default())
        };
        let requests = runs.iter().map(|(count, _)| count).sum::<u64>().max(1) as f64;
        let mean_of = |of: &dyn Fn(&LatencyStats) -> f64| {
            let sum = |sum, (count, stats): &&(u64, &LatencyStats)| sum + *count as f64 * of(stats);
            runs.iter().fold(0.0, sum) / requests
        };
        let mean = mean_of(&|s| s.mean_ms);
        let square = mean_of(&|s| s.stdev_ms.powi(2) + (s.mean_ms - mean).powi(2));
        let p999: Option<Vec<f64>> = runs.iter().map(|(_, stats)| stats.p999_ms).collect();
        LatencyStats {
            min_ms: runs
                .iter()
                .map(|(_, s)| s.min_ms)
                .reduce(f64::min)
                .unwrap_or(0.0),
            max_ms: runs
                .iter()
                .map(|(_, s)| s.max_ms)
                .reduce(f64::max)
                .unwrap_or(0.0),
            mean_ms: round3(mean),
            median_ms: middle(|s| s.median_ms),
            p90_ms: middle(|s| s.p90_ms),
            p95_ms: middle(|s| s.p95_ms),
            p99_ms: middle(|s| s.p99_ms),
            p999_ms: p999.and_then(median).map(round3),
            stdev_ms: round3(square.sqrt()),
        }
    }
}

/// One metric of the `Server-Timing` header.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ServerTiming {
    /// Successful responses that had the metric.
    pub responses: u64,
    #[serde(flatten)]
    pub stats: LatencyStats,
}

/// Key numbers of one run of a repeated benchmark. No percentiles when
/// no request succeeded.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunStats {
    pub total_requests: u64,
    pub failed: u64,
    pub throughput_rps: f64,
    pub p50_ms: Option<f64>,
    pub p95_ms: Option<f64>,
    pub p99_ms: Option<f64>,
}

/// How well a fixed rate was kept.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RateResult {
    pub target_rps: f64,
    pub achieved_rps: f64,
    /// Started behind schedule, because no worker was free.
    pub late: u64,
    /// Scheduled but never started.
    pub dropped: u64,
}

impl RateResult {
    /// The rate of the runs of a repeated benchmark.
    pub fn merge(runs: Vec<RateResult>) -> Option<RateResult> {
        let achieved = median(runs.iter().map(|run| run.achieved_rps).collect())?;
        Some(RateResult {
            target_rps: runs[0].target_rps,
            achieved_rps: round2(achieved),
            late: runs.iter().map(|run| run.late).sum(),
            dropped: runs.iter().map(|run| run.dropped).sum(),
        })
    }
}

/// Size of the response bodies in bytes.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ResponseSize {
    /// As received, compressed or not.
    pub wire: SizeStats,
    /// After decompression.
    pub decoded: SizeStats,
}

impl ResponseSize {
    fn merge(runs: &[Summary]) -> Option<ResponseSize> {
        let sizes: Vec<_> = runs
            .iter()
            .filter_map(|run| {
                let responses = run.status_codes.values().sum::<u64>();
                Some((responses, run.response_size.as_ref()?))
            })
            .collect();
        let responses: u64 = sizes.iter().map(|(count, _)| count).sum();
        let merge = |of: fn(&ResponseSize) -> &SizeStats| {
            let bytes = |(count, size): &(u64, &ResponseSize)| count * of(size).avg_bytes;
            let largest = |(_, size): &(u64, &ResponseSize)| of(size).max_bytes;
            SizeStats {
                avg_bytes: sizes.iter().map(bytes).sum::<u64>() / responses,
                max_bytes: sizes.iter().map(largest).max().unwrap_or(0),
            }
        };
        (responses > 0).then(|| ResponseSize {
            wire: merge(|size| &size.wire),
            decoded: merge(|size| &size.decoded),
        })
    }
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
    pub latency: Duration,
    /// From the send to the end of the response or the failure.
    pub service: Duration,
    pub ttfb: Duration,
    pub body_read: Duration,
    pub wire_bytes: u64,
    pub decoded_bytes: u64,
    /// Position of the request's row in the data file, from 1.
    pub data_row: Option<u64>,
    /// Metrics of the `Server-Timing` header, in milliseconds.
    pub server_timings: Vec<(String, f64)>,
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
    pub p50_ms: Option<f64>,
    pub p95_ms: Option<f64>,
    pub p99_ms: Option<f64>,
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
            self.latencies.record(sample.latency);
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
#[derive(Debug, Default)]
pub struct Recorder {
    ok: Histogram,
    failed: Histogram,
    service: Histogram,
    ttfb: Histogram,
    body_read: Histogram,
    server: BTreeMap<String, Histogram>,
    wire: SizeSum,
    decoded: SizeSum,
    status_codes: BTreeMap<u16, u64>,
    errors: Vec<String>,
    series: Option<Series>,
    /// The requests of each stage, when the run has stages.
    stages: Vec<Recorder>,
    /// When every worker has started; results from then on are counted
    /// apart.
    ramped_at: Duration,
    after_ramp: u64,
}

/// How long a run, and each of its stages, lasted.
#[derive(Debug, Clone, Default)]
pub struct Span {
    pub elapsed: Duration,
    pub concurrency: u64,
    /// The stages that began.
    pub stages: Vec<(Duration, RateResult)>,
}

impl Recorder {
    pub fn new(interval: Duration, ramped_at: Duration, stages: usize) -> Self {
        Self {
            series: Some(Series {
                interval,
                done: Vec::new(),
                latencies: Histogram::default(),
                requests: 0,
                errors: 0,
            }),
            stages: (0..stages).map(|_| Recorder::default()).collect(),
            ramped_at,
            ..Self::default()
        }
    }

    /// Count a request that finished `at` after the start and was due in
    /// `stage`. Calls come in the order of time.
    pub fn record(&mut self, at: Duration, stage: usize, sample: &Sample) {
        if let Some(stage) = self.stages.get_mut(stage) {
            stage.record(at, 0, sample);
        }
        if let Some(series) = &mut self.series {
            series.record(at, sample);
        }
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
                self.failed.record(sample.latency);
                keep_error(&mut self.errors, error);
            }
            None => {
                self.ok.record(sample.latency);
                self.service.record(sample.service);
                self.ttfb.record(sample.ttfb);
                self.body_read.record(sample.body_read);
                self.record_server_timings(&sample.server_timings);
            }
        }
    }

    fn record_server_timings(&mut self, metrics: &[(String, f64)]) {
        for (name, ms) in metrics {
            let time = Duration::try_from_secs_f64(ms / 1000.0).unwrap_or(Duration::MAX);
            // Years are a mistake of the server, and would overflow.
            let time = time.min(Duration::from_secs(86_400));
            let known = self.server.contains_key(name);
            if known || self.server.len() < MAX_SERVER_METRICS {
                self.server.entry(name.clone()).or_default().record(time);
            }
        }
    }

    pub fn requests(&self) -> u64 {
        self.ok.len() + self.failed.len()
    }

    pub fn failures(&self) -> u64 {
        self.failed.len()
    }

    pub fn errors(&self) -> &[String] {
        &self.errors
    }

    pub fn latencies(&self) -> &Histogram {
        &self.ok
    }

    /// Times of a metric of the `Server-Timing` header.
    pub fn server_timing(&self, name: &str) -> Option<&Histogram> {
        self.server.get(name)
    }

    /// The requests that were due in `stage`; all of them in a run
    /// without stages.
    pub fn stage(&self, stage: usize) -> &Recorder {
        self.stages.get(stage).unwrap_or(self)
    }

    /// The numbers of a run that lasted `span`. Throughput is taken once
    /// every worker runs, when at least `concurrency` requests finished
    /// after that; before it, workers are still being added.
    pub fn finish(self, span: &Span) -> Summary {
        let elapsed = span.elapsed;
        let requests = self.requests();
        let steady = !self.ramped_at.is_zero()
            && self.after_ramp >= span.concurrency
            && elapsed > self.ramped_at;
        let throughput_rps = if steady {
            per_second(self.after_ramp, elapsed - self.ramped_at)
        } else {
            per_second(requests, elapsed)
        };
        let stage = |(recorder, (lasted, rate)): (Recorder, &(Duration, RateResult))| {
            let span = Span {
                elapsed: *lasted,
                concurrency: span.concurrency,
                stages: Vec::new(),
            };
            (rate.clone(), recorder.finish(&span))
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
            server_timings: self
                .server
                .iter()
                .map(|(name, histogram)| {
                    let timing = ServerTiming {
                        responses: histogram.len(),
                        stats: histogram.summary(),
                    };
                    (name.clone(), timing)
                })
                .collect(),
            response_size: (self.wire.count > 0).then(|| ResponseSize {
                wire: self.wire.stats(),
                decoded: self.decoded.stats(),
            }),
            status_codes: self.status_codes,
            errors: self.errors,
            intervals: self
                .series
                .map(|series| series.finish(elapsed))
                .unwrap_or_default(),
            stages: self
                .stages
                .into_iter()
                .zip(&span.stages)
                .map(stage)
                .collect(),
            runs: Vec::new(),
        }
    }
}

fn keep_error(errors: &mut Vec<String>, error: &str) {
    if errors.len() < MAX_ERRORS && !errors.iter().any(|known| known == error) {
        errors.push(error.to_string());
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
    pub server_timings: BTreeMap<String, ServerTiming>,
    pub response_size: Option<ResponseSize>,
    pub status_codes: BTreeMap<u16, u64>,
    pub errors: Vec<String>,
    pub intervals: Vec<IntervalStats>,
    pub stages: Vec<(RateResult, Summary)>,
    /// The runs these numbers are the medians of; empty for one run.
    pub runs: Vec<RunStats>,
}

impl Summary {
    fn run_stats(&self) -> RunStats {
        let latency = |ms: f64| (self.requests > self.failed).then_some(ms);
        RunStats {
            total_requests: self.requests,
            failed: self.failed,
            throughput_rps: self.throughput_rps,
            p50_ms: latency(self.latency.median_ms),
            p95_ms: latency(self.latency.p95_ms),
            p99_ms: latency(self.latency.p99_ms),
        }
    }

    /// The runs of a repeated benchmark as one: percentiles and
    /// throughput are the medians of the runs, the counts are of all
    /// requests, and the time series follow each other.
    ///
    /// Panics without a run.
    pub fn merge(mut runs: Vec<Summary>) -> Summary {
        if runs.len() == 1 {
            return runs.remove(0);
        }
        let merged = |count: &dyn Fn(&Summary) -> u64, of: &dyn Fn(&Summary) -> LatencyStats| {
            let stats: Vec<_> = runs.iter().map(|run| (count(run), of(run))).collect();
            let stats: Vec<_> = stats.iter().map(|(count, stats)| (*count, stats)).collect();
            LatencyStats::merge(&stats)
        };
        let succeeded = |run: &Summary| run.requests - run.failed;
        let failed = runs.iter().map(|run| run.failed).sum();
        let throughputs = runs.iter().map(|run| run.throughput_rps).collect();

        let mut server_timings = BTreeMap::new();
        for name in runs.iter().flat_map(|run| run.server_timings.keys()) {
            let of = |run: &Summary| run.server_timings.get(name).cloned().unwrap_or_default();
            let timing = ServerTiming {
                responses: runs.iter().map(|run| of(run).responses).sum(),
                stats: merged(&|run| of(run).responses, &|run| of(run).stats),
            };
            server_timings.insert(name.clone(), timing);
        }
        let mut status_codes = BTreeMap::new();
        let mut errors = Vec::new();
        let mut intervals = Vec::new();
        let mut elapsed = Duration::ZERO;
        for run in &runs {
            for (code, count) in &run.status_codes {
                *status_codes.entry(*code).or_insert(0) += count;
            }
            run.errors.iter().for_each(|e| keep_error(&mut errors, e));
            intervals.extend(run.intervals.iter().map(|interval| IntervalStats {
                start_ms: interval.start_ms + elapsed.as_millis() as u64,
                ..interval.clone()
            }));
            elapsed += run.elapsed;
        }
        // A run that was stopped may lack the last stages.
        let stages = runs.iter().map(|run| run.stages.len()).max().unwrap_or(0);
        let stages = (0..stages)
            .filter_map(|index| {
                let of_runs = runs.iter().filter_map(|run| run.stages.get(index));
                let (rates, summaries) = of_runs.cloned().unzip();
                Some((RateResult::merge(rates)?, Summary::merge(summaries)))
            })
            .collect();
        Summary {
            requests: runs.iter().map(|run| run.requests).sum(),
            failed,
            elapsed,
            throughput_rps: round2(median(throughputs).unwrap_or_default()),
            steady: runs.iter().all(|run| run.steady),
            latency: merged(&succeeded, &|run| run.latency.clone()),
            failed_latency: (failed > 0).then(|| {
                merged(&|run| run.failed, &|run| {
                    run.failed_latency.clone().unwrap_or_default()
                })
            }),
            service: merged(&succeeded, &|run| run.service.clone()),
            ttfb: merged(&succeeded, &|run| run.ttfb.clone()),
            body_read: merged(&succeeded, &|run| run.body_read.clone()),
            server_timings,
            response_size: ResponseSize::merge(&runs),
            status_codes,
            errors,
            intervals,
            stages,
            runs: runs.iter().map(Summary::run_stats).collect(),
        }
    }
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
            latency: ms(latency_ms),
            service: ms(latency_ms),
            wire_bytes: 10,
            decoded_bytes: 40,
            ..Sample::default()
        }
    }

    fn failed(latency_ms: u64, error: &str) -> Sample {
        Sample {
            error: Some(error.into()),
            latency: ms(latency_ms),
            ..Sample::default()
        }
    }

    fn histogram(values: impl IntoIterator<Item = u64>) -> Histogram {
        let mut histogram = Histogram::default();
        values.into_iter().for_each(|v| histogram.record(ms(v)));
        histogram
    }

    fn recorder() -> Recorder {
        Recorder::new(SECOND, Duration::ZERO, 0)
    }

    fn lasting(elapsed: Duration, concurrency: u64) -> Span {
        Span {
            elapsed,
            concurrency,
            stages: Vec::new(),
        }
    }

    /// A run of a second with these latencies, and `failures` more.
    fn run(latencies: &[u64], failures: usize) -> Summary {
        let mut recorder = recorder();
        latencies
            .iter()
            .for_each(|v| recorder.record(ms(100), 0, &ok(*v)));
        (0..failures).for_each(|_| recorder.record(ms(200), 0, &failed(50, "down")));
        recorder.finish(&lasting(SECOND, 1))
    }

    #[test]
    fn percentiles_take_the_nearest_rank() {
        let hundred = histogram((1..=100).rev());
        assert_eq!(hundred.percentile(50.0), 51.0);
        assert_eq!(hundred.percentile(90.0), 90.0);
        assert_eq!(hundred.percentile(95.0), 95.0);
        assert_eq!(hundred.percentile(99.0), 99.0);
        assert_eq!(hundred.percentile(100.0), 100.0);
        assert_eq!(histogram([7]).percentile(99.0), 7.0);
        assert_eq!(Histogram::default().percentile(50.0), 0.0);
    }

    #[test]
    fn latencies_below_a_millisecond_are_kept_apart() {
        // They used to be 0 ms all of them.
        let mut histogram = Histogram::default();
        for us in [105, 110, 152] {
            histogram.record(Duration::from_micros(us));
        }
        let stats = histogram.summary();
        assert_eq!((stats.min_ms, stats.max_ms), (0.105, 0.152));
        assert_eq!((stats.median_ms, stats.p99_ms), (0.11, 0.152));
        assert_eq!((stats.mean_ms, stats.stdev_ms), (0.122, 0.021));
    }

    #[test]
    fn long_latencies_are_kept_to_four_digits_and_within_the_extremes() {
        for (us, kept) in [
            (0, 0),
            (9_999, 9_999),
            (10_004, 10_000),
            (10_005, 10_010),
            (99_996, 100_000),
            (30_123_456, 30_120_000),
        ] {
            assert_eq!(four_digits(us), kept, "{us}");
        }
        let mut histogram = Histogram::default();
        histogram.record(Duration::from_micros(99_996));
        assert_eq!(histogram.percentile(99.0), 99.996, "not above the largest");
        for us in 0..200_000 {
            histogram.record(Duration::from_micros(us));
        }
        assert!(
            histogram.counts.len() < 21_000,
            "{}",
            histogram.counts.len()
        );
    }

    #[test]
    fn a_summary_weighs_repeated_values() {
        let stats = histogram([10, 10, 10, 50]).summary();
        assert_eq!((stats.min_ms, stats.max_ms), (10.0, 50.0));
        assert_eq!(stats.mean_ms, 20.0);
        assert_eq!(stats.stdev_ms, 17.321);
        let empty = Histogram::default().summary();
        assert_eq!(empty, LatencyStats::default());
        assert!(empty.mean_ms.is_sign_positive() && empty.stdev_ms.is_sign_positive());
    }

    #[test]
    fn p999_needs_a_thousand_requests() {
        assert_eq!(histogram(1..=999).summary().p999_ms, None);
        assert_eq!(histogram(1..=1000).summary().p999_ms, Some(999.0));
        let json = serde_json::to_value(histogram([1]).summary()).unwrap();
        assert!(json.get("p999_ms").is_none());
    }

    #[test]
    fn failed_requests_are_timed_apart_from_successful_ones() {
        let mut recorder = recorder();
        recorder.record(ms(10), 0, &ok(10));
        recorder.record(ms(5000), 0, &failed(5000, "timed out"));
        recorder.record(ms(5001), 0, &failed(4000, "timed out"));
        let summary = recorder.finish(&lasting(ms(5001), 1));
        assert_eq!((summary.requests, summary.failed), (3, 2));
        assert_eq!(summary.latency.max_ms, 10.0);
        let failures = summary.failed_latency.unwrap();
        assert_eq!((failures.min_ms, failures.max_ms), (4000.0, 5000.0));
        assert_eq!(summary.errors, ["timed out"]);
        assert_eq!(summary.status_codes, BTreeMap::from([(200, 1)]));
        let size = summary.response_size.unwrap();
        assert_eq!(size.wire.avg_bytes, 10);
        assert_eq!(size.decoded.max_bytes, 40);
    }

    #[test]
    fn at_most_ten_different_errors_are_kept() {
        let mut recorder = recorder();
        for i in 0..20 {
            recorder.record(ms(i), 0, &failed(1, &format!("error {i}")));
        }
        assert_eq!(recorder.finish(&lasting(SECOND, 1)).errors.len(), 10);
    }

    #[test]
    fn throughput_is_taken_after_the_ramp_up() {
        let mut recorder = Recorder::new(SECOND, SECOND, 0);
        recorder.record(ms(500), 0, &ok(1));
        for i in 0..20 {
            recorder.record(ms(1000 + i * 50), 0, &ok(1));
        }
        let summary = recorder.finish(&lasting(ms(2000), 2));
        assert!(summary.steady);
        assert_eq!(summary.throughput_rps, 20.0);
    }

    #[test]
    fn a_run_that_ends_with_its_ramp_up_counts_as_a_whole() {
        let mut recorder = Recorder::new(SECOND, ms(900), 0);
        for i in 0..10 {
            recorder.record(ms(i * 100), 0, &ok(1));
        }
        let summary = recorder.finish(&lasting(ms(1000), 10));
        assert!(!summary.steady);
        assert_eq!(summary.throughput_rps, 10.0);
    }

    #[test]
    fn the_series_has_every_interval_even_an_empty_one() {
        let mut recorder = recorder();
        recorder.record(ms(100), 0, &ok(5));
        recorder.record(ms(999), 0, &failed(9, "x"));
        recorder.record(ms(2000), 0, &ok(7));
        let intervals = recorder.finish(&lasting(ms(2500), 1)).intervals;
        let shape: Vec<_> = intervals
            .iter()
            .map(|i| (i.start_ms, i.requests, i.errors, i.rps, i.p50_ms))
            .collect();
        assert_eq!(
            shape,
            [
                (0, 2, 1, 2.0, Some(5.0)),
                (1000, 0, 0, 0.0, None),
                (2000, 1, 0, 2.0, Some(7.0)),
            ]
        );
    }

    #[test]
    fn no_time_and_no_requests_do_not_divide_by_zero() {
        assert_eq!(per_second(5, Duration::ZERO), 0.0);
        assert_eq!(percent(1, 0), 0.0);
        assert_eq!(percent(1, 4), 25.0);
    }

    fn rate(target_rps: f64, achieved_rps: f64) -> RateResult {
        RateResult {
            target_rps,
            achieved_rps,
            late: 1,
            dropped: 2,
        }
    }

    #[test]
    fn a_request_counts_in_its_stage_and_in_the_whole() {
        let mut recorder = Recorder::new(SECOND, Duration::ZERO, 3);
        recorder.record(ms(500), 0, &ok(5));
        // Due in the first stage, done during the second.
        recorder.record(ms(1200), 0, &ok(700));
        recorder.record(ms(1300), 1, &ok(9));
        assert_eq!(recorder.stage(1).requests(), 1);
        let summary = recorder.finish(&Span {
            elapsed: ms(1500),
            concurrency: 1,
            stages: vec![(SECOND, rate(2.0, 2.0)), (ms(500), rate(4.0, 4.0))],
        });
        assert_eq!(summary.requests, 3);
        assert_eq!(summary.stages.len(), 2, "the third did not begin");
        let (first, second) = (&summary.stages[0].1, &summary.stages[1].1);
        assert_eq!((first.requests, first.latency.max_ms), (2, 700.0));
        assert_eq!(first.throughput_rps, 2.0);
        assert_eq!((second.requests, second.latency.max_ms), (1, 9.0));
        assert_eq!(second.throughput_rps, 2.0, "over its own half second");
        assert!(second.intervals.is_empty());
    }

    #[test]
    fn without_stages_every_request_is_in_the_one_stage() {
        let mut recorder = recorder();
        recorder.record(ms(1), 0, &ok(5));
        assert_eq!(recorder.stage(0).requests(), 1);
    }

    fn with_metrics(metrics: &[(&str, f64)]) -> Sample {
        let own = |(name, ms): &(&str, f64)| (name.to_string(), *ms);
        Sample {
            server_timings: metrics.iter().map(own).collect(),
            ..ok(10)
        }
    }

    #[test]
    fn metrics_of_the_server_count_only_where_they_were_sent() {
        let mut recorder = recorder();
        recorder.record(ms(1), 0, &with_metrics(&[("db", 4.0), ("app", 0.25)]));
        recorder.record(ms(2), 0, &with_metrics(&[("db", 6.0)]));
        recorder.record(ms(3), 0, &ok(10));
        let refused = Sample {
            error: Some("HTTP 500".into()),
            ..with_metrics(&[("db", 900.0)])
        };
        recorder.record(ms(4), 0, &refused);
        let timings = recorder.finish(&lasting(SECOND, 1)).server_timings;
        assert_eq!(timings["db"].responses, 2);
        assert_eq!(timings["db"].stats.max_ms, 6.0, "not of a failed request");
        assert_eq!(timings["app"].stats.median_ms, 0.25);
        let json = serde_json::to_value(&timings["app"]).unwrap();
        assert_eq!(
            (&json["responses"], &json["p95_ms"]),
            (&1.into(), &0.25.into())
        );
    }

    #[test]
    fn a_server_cannot_fill_the_memory_with_names_or_overflow_a_sum() {
        let mut recorder = recorder();
        for i in 0..60 {
            let name = format!("id-{i}");
            recorder.record(ms(i), 0, &with_metrics(&[(&name, f64::MAX)]));
        }
        recorder.record(ms(60), 0, &with_metrics(&[("id-0", 1.0)]));
        let timings = recorder.finish(&lasting(SECOND, 1)).server_timings;
        assert_eq!(timings.len(), MAX_SERVER_METRICS);
        assert_eq!(timings["id-0"].responses, 2, "a known one still counts");
        assert_eq!(timings["id-1"].stats.max_ms, 86_400_000.0);
    }

    #[test]
    fn one_noisy_run_does_not_decide() {
        let merged = Summary::merge(vec![run(&[10; 9], 0), run(&[900; 9], 0), run(&[12; 9], 0)]);
        assert_eq!(merged.latency.p95_ms, 12.0);
        assert_eq!(
            (merged.latency.min_ms, merged.latency.max_ms),
            (10.0, 900.0)
        );
        assert_eq!(merged.latency.mean_ms, 307.333, "of all requests");
        assert_eq!((merged.requests, merged.elapsed), (27, SECOND * 3));
        assert_eq!(merged.throughput_rps, 9.0);
        let p95: Vec<_> = merged.runs.iter().map(|run| run.p95_ms).collect();
        assert_eq!(p95, [Some(10.0), Some(900.0), Some(12.0)]);
    }

    #[test]
    fn merged_deviation_is_that_of_all_requests() {
        let apart = Summary::merge(vec![run(&[10, 20], 0), run(&[40, 90, 70], 0)]);
        let together = histogram([10, 20, 40, 90, 70]).summary();
        assert_eq!(apart.latency.mean_ms, together.mean_ms);
        assert!((apart.latency.stdev_ms - together.stdev_ms).abs() < 0.01);
    }

    #[test]
    fn a_run_without_a_success_has_no_latency_to_count() {
        let merged = Summary::merge(vec![run(&[10; 4], 1), run(&[], 5)]);
        assert_eq!((merged.requests, merged.failed), (10, 6));
        assert_eq!(merged.latency.median_ms, 10.0, "not the mean with 0");
        assert_eq!(merged.failed_latency.unwrap().max_ms, 50.0);
        assert_eq!(merged.errors, ["down"]);
        assert_eq!(merged.status_codes, BTreeMap::from([(200, 4)]));
        assert_eq!(merged.response_size.unwrap().decoded.avg_bytes, 40);
        assert_eq!(merged.runs[1].p95_ms, None);
        let nothing = Summary::merge(vec![run(&[], 1), run(&[], 1)]);
        assert_eq!(nothing.latency, LatencyStats::default());
        assert_eq!(nothing.response_size, None);
    }

    #[test]
    fn the_time_series_of_the_runs_follow_each_other() {
        let merged = Summary::merge(vec![run(&[1], 0), run(&[2], 0)]);
        let starts: Vec<_> = merged.intervals.iter().map(|i| i.start_ms).collect();
        assert_eq!(starts, [0, 1000]);
    }

    #[test]
    fn stages_and_metrics_are_merged_across_runs() {
        let of = |latency, db, achieved, stages: usize| {
            let mut recorder = Recorder::new(SECOND, Duration::ZERO, 2);
            for stage in 0..stages {
                let sample = Sample {
                    latency: ms(latency),
                    ..with_metrics(&[("db", db)])
                };
                recorder.record(ms(1), stage, &sample);
            }
            recorder.finish(&Span {
                elapsed: SECOND,
                concurrency: 1,
                stages: vec![(SECOND, rate(5.0, achieved)); stages],
            })
        };
        let merged = Summary::merge(vec![
            of(10, 1.0, 5.0, 2),
            of(30, 3.0, 4.0, 2),
            of(20, 2.0, 1.0, 1),
        ]);
        assert_eq!(merged.stages.len(), 2);
        let (first, summary) = &merged.stages[0];
        assert_eq!((first.target_rps, first.achieved_rps), (5.0, 4.0));
        assert_eq!((first.late, first.dropped), (3, 6));
        assert_eq!(summary.latency.median_ms, 20.0);
        assert_eq!(merged.stages[1].1.latency.median_ms, 20.0, "of 10 and 30");
        assert_eq!(merged.server_timings["db"].responses, 5);
        assert_eq!(merged.server_timings["db"].stats.median_ms, 2.0);
    }

    #[test]
    fn a_single_run_stays_as_it_is() {
        let merged = Summary::merge(vec![run(&[10, 20], 1)]);
        assert!(merged.runs.is_empty());
        assert_eq!(merged.requests, 3);
        assert_eq!(RateResult::merge(Vec::new()), None);
    }
}
