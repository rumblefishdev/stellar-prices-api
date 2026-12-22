//! Ingest telemetry — `ClickHouseWriteLatencyMs`, the one ClickHouse-side
//! figure the Tranche 3 overview dashboard needs and the cluster cannot give us
//! (task 0125, ratified Decision B2).
//!
//! ClickHouse sits on Hetzner behind mTLS and streams no metrics of its own, and
//! the runtime identities hold no grant on `system.*` — so the write path is
//! measured where we already stand in it: at the candle-INSERT call sites in
//! [`crate::reconcile`]. One invocation makes 1+N INSERTs (SDEX plus one per AMM
//! source), and every one of those timings is published as a RAW value.
//!
//! Raw values, not a StatisticSet: CloudWatch cannot compute a percentile from
//! an aggregated statistic set (SampleCount/Sum/Minimum/Maximum discard the
//! distribution), and the dashboard queries `p95` in the row-0 acceptance strip
//! and `p50`/`p95` in the ingestion trend row. Published as a StatisticSet those
//! panels render "No data" forever, which on a dashboard whose audience is a
//! Stellar reviewer reads as an unmonitored system. Publishing the samples
//! themselves keeps the 1+N INSERTs inside ONE `PutMetricData` call — the
//! `Values` array on a single datum — so the batching rationale survives; it is
//! only the encoding that changes.
//!
//! Same split as `enrichment-worker::metrics`: the mapping
//! ([`write_latency_metrics`]) is a pure function compiled in every build, so it
//! is unit-testable without the AWS SDK, while the actual [`publish`] is gated
//! behind the `aws` feature (it pulls `aws-sdk-cloudwatch`) and the default
//! build / prototype CLI never links it. Publish is best-effort: the Lambda logs
//! a warning rather than failing the invocation, and it runs only after the
//! cursor commit, so a CloudWatch outage can never redeliver a doorbell.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::object_fetcher::LakeRun;
use crate::reconcile::RunStats;

/// CloudWatch namespace for the ingest metrics. Matches the
/// `cloudwatch:namespace` condition on the ledger-processor role's
/// `PutMetricData` grant (`infra/src/lib/stacks/compute-stack.ts`) — a mismatch
/// makes every publish fail with AccessDenied and nothing fails loudly.
pub const METRIC_NAMESPACE: &str = "Prices/Ingest";

/// The single metric this crate publishes. Milliseconds spent inside one
/// `write_candles` call, published as raw values so percentiles resolve.
pub const CH_WRITE_LATENCY: &str = "ClickHouseWriteLatencyMs";

/// Count of reconcile runs that hit the task-0282 forced-progress escape hatch:
/// the iteration budget was spent entirely inside ONE minute, so the run flushed
/// a PARTIAL minute to keep the cursor moving.
///
/// ⚠️ **This is the one path where the hold-back re-creates the very data loss it
/// exists to prevent**, and nothing else can see it happen: the doorbell is
/// consumed successfully, the queue drains, no error is raised and the candle it
/// writes looks entirely plausible. Without this datapoint the only trace is a
/// WARN line nobody is watching.
///
/// Emitted ONLY when it fires (never as a 0), so the alarm on it is
/// `>= 1` with `treatMissingData: NOT_BREACHING` and a normal run adds nothing
/// to the wire. Firing means `maxIterations` is now below the chain's
/// ledgers-per-minute rate — raise `ledgerProcessor.maxIterations`.
pub const FORCED_PARTIAL_FLUSH: &str = "ForcedPartialFlushes";

/// Trades a reconcile run dropped because they came from a contract shaped like
/// a pool we index (Aquarius `trade`, Soroswap pair `swap`, Phoenix swap,
/// SushiSwap V3 pool `swap`, Comet `POOL/swap` — task 0300, Curve 2-coin
/// `exchange` — task 0369) that is missing from
/// `prices.pool_registry` (task 0291).
///
/// Emitted ONLY when non-zero, so the alarm on it is `>= 1` over
/// `NOT_BREACHING`. With the live processor persisting the pools it learns, a
/// non-zero value means a pool reached the chain by a path we never saw — a new
/// factory, or a factory event missed before a cold start.
pub const UNREGISTERED_POOL_EVENTS: &str = "UnregisteredPoolEvents";

/// Trades a reconcile run skipped because a leg is a contract BE flags `is_sac`
/// that no SAC proof in its transaction resolved (task 0242 D2). Minting it as
/// a `Contract` identity would split one asset in two, so the trade is dropped.
///
/// Emitted ONLY when non-zero, so the alarm on it is `>= 1` over
/// `NOT_BREACHING`. Non-zero means a SAC traded without a transfer naming its
/// asset in the same transaction, a shape the resolver does not cover.
pub const SAC_UNPROVEN_SKIPPED: &str = "SacUnprovenSkipped";

/// One per run of a container whose cold start could not read BE's `is_sac`
/// set (task 0242). Such a container mints an unproven SAC as a `Contract`
/// identity instead of skipping it, until its next cold start.
///
/// Emitted ONLY while the set is missing, so the alarm on it is `>= 1` over
/// `NOT_BREACHING`.
pub const SAC_CANDIDATES_UNAVAILABLE: &str = "SacCandidatesUnavailable";
/// AMM trades a reconcile run dropped because a leg's Soroban token decimals
/// did not resolve over RPC (task 0329) — the RPC was down, or the token has no
/// usable `decimals()`. Emitted ONLY when non-zero, like
/// [`UNREGISTERED_POOL_EVENTS`].
pub const TRADES_MISSING_DECIMALS: &str = "TradesMissingDecimals";
/// Ledger files a reconcile run read from SDF's public data lake because BE's
/// bucket had none (task 0366). Emitted ONLY when non-zero. Near the chain tip
/// an occasional 1 is normal (SDF's file landed before ours); a steady stream
/// means BE's bucket is not getting files, or a restored `prices` is refilling.
/// It counts reads, not ledgers: each run re-reads the minute the previous one
/// held back (task 0282), so in a refill each run counts again up to a minute
/// of files the run before it counted.
pub const LAKE_FALLBACK_READS: &str = "LakeFallbackReads";
/// Reads from SDF's public lake that failed or were cut (task 0366), published
/// only for a run whose cursor did not move. Emitted ONLY when non-zero; no
/// alarm. Behind the tip, a steady stream means a refill is stuck on the lake.
/// At the tip, where runs hold by design until the minute turns, it means only
/// that the lake is down: harmless to the candles while BE's bucket has the
/// files, though a lake that hangs rather than refuses adds up to 6 s to every
/// run. `RollupLagSeconds` tells the two apart.
pub const LAKE_GAPS: &str = "LakeGaps";
/// Now, minus the close time of the newest ledger read by the last run that
/// succeeded (task 0367). A run that fails does not move it, so a processor that
/// keeps failing shows as a growing lag. Unlike the counts above it is sent while
/// healthy too: the alarm planned on it takes missing data for a stall.
///
/// The Lambda sends it with [`run_lag_metric`], `serve` from its loop.
pub const INGESTION_LAG: &str = "IngestionLagSeconds";

/// `PutMetricData` accepts at most 150 entries in a datum's `Values` array, so
/// a run with more INSERTs than that spills into further datums of the same
/// metric rather than being truncated (or, worse, aggregated back into
/// something percentiles cannot read).
/// In production a run records `1 + <AMM sources>` samples — a handful — so
/// the spill into a second datum is a defence against the API limit, not a
/// path that is expected to run. Do not size anything against it.
pub const MAX_VALUES_PER_DATUM: usize = 150;

/// CloudWatch unit for a [`Metric`]. Only the ones the ingest path emits — a
/// wider enum would be dead code here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Milliseconds,
    Seconds,
    /// A plain occurrence count — used by [`FORCED_PARTIAL_FLUSH`], which is a
    /// tally of events, not a duration.
    Count,
}

/// Accumulated candle-write latency for one reconcile run.
///
/// Holds the individual measurements rather than an aggregate: that is what
/// makes `p50`/`p95` answerable on the dashboard, and it removes the old
/// `Default`-initialised-to-0.0 minimum trap by construction. A run that wrote
/// nothing must publish *no datapoint*, not a 0 ms sample — hence the carrier
/// is held as an `Option` on [`crate::reconcile::RunStats`] and an empty
/// `samples_ms` maps to no [`Metric`] at all.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WriteLatency {
    /// One entry per measured `write_candles` call, in milliseconds.
    pub samples_ms: Vec<f64>,
}

impl WriteLatency {
    /// Record one successful write of `ms` milliseconds.
    pub fn record(&mut self, ms: f64) {
        self.samples_ms.push(ms);
    }
}

/// One CloudWatch datum, SDK-free: a metric name, its unit and the raw values
/// measured for it (at most [`MAX_VALUES_PER_DATUM`] of them).
#[derive(Debug, Clone, PartialEq)]
pub struct Metric {
    pub name: &'static str,
    pub unit: Unit,
    pub values: Vec<f64>,
}

/// Map a run's accumulated write latency to its CloudWatch metrics.
///
/// Returns an **empty** list when the run made no INSERT (or, defensively, when
/// the carrier holds no sample): CloudWatch rejects a `PutMetricData` with no
/// data, and a zero datapoint would poison the p50 of a metric whose whole
/// purpose is to show how long a real write takes.
///
/// Samples are chunked at [`MAX_VALUES_PER_DATUM`]; the chunks are datums of the
/// same metric inside the same publish call, so the "one `PutMetricData` per
/// invocation" property holds for any realistic run.
pub fn write_latency_metrics(latency: Option<WriteLatency>) -> Vec<Metric> {
    match latency {
        Some(l) if !l.samples_ms.is_empty() => l
            .samples_ms
            .chunks(MAX_VALUES_PER_DATUM)
            .map(|chunk| Metric {
                name: CH_WRITE_LATENCY,
                unit: Unit::Milliseconds,
                values: chunk.to_vec(),
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// The forced-progress datapoint for one run, or an empty list when the run did
/// not force.
///
/// Deliberately emits nothing on the healthy path rather than a `0`: a metric
/// that is absent while healthy lets the alarm be a simple `>= 1` over
/// `NOT_BREACHING`, and keeps `publish` a no-op on an ordinary run — which,
/// after task 0282, is most runs (they hold back and write no candles either).
pub fn forced_partial_flush_metrics(forced: bool) -> Vec<Metric> {
    if forced {
        vec![Metric {
            name: FORCED_PARTIAL_FLUSH,
            unit: Unit::Count,
            values: vec![1.0],
        }]
    } else {
        Vec::new()
    }
}

/// The dropped-trade datapoint for one run (task 0291): the total across
/// sources, or nothing when the run dropped none. Same absent-while-healthy rule
/// as [`forced_partial_flush_metrics`].
pub fn unregistered_pool_event_metrics(total: u64) -> Vec<Metric> {
    if total == 0 {
        return Vec::new();
    }
    vec![Metric {
        name: UNREGISTERED_POOL_EVENTS,
        unit: Unit::Count,
        values: vec![total as f64],
    }]
}

/// The unproven-SAC datapoint for one run (task 0242), or nothing when the run
/// skipped none. Same absent-while-healthy rule as
/// [`forced_partial_flush_metrics`].
pub fn sac_unproven_metrics(total: u64) -> Vec<Metric> {
    if total == 0 {
        return Vec::new();
    }
    vec![Metric {
        name: SAC_UNPROVEN_SKIPPED,
        unit: Unit::Count,
        values: vec![total as f64],
    }]
}

/// The dropped-for-decimals datapoint for one run (task 0329), or nothing when
/// the run dropped none.
pub fn trades_missing_decimals_metrics(total: u64) -> Vec<Metric> {
    if total == 0 {
        return Vec::new();
    }
    vec![Metric {
        name: TRADES_MISSING_DECIMALS,
        unit: Unit::Count,
        values: vec![total as f64],
    }]
}

/// The lake-fallback datapoint for one run (task 0366), or nothing when every
/// file came from BE's bucket.
pub fn lake_fallback_read_metrics(total: u64) -> Vec<Metric> {
    if total == 0 {
        return Vec::new();
    }
    vec![Metric {
        name: LAKE_FALLBACK_READS,
        unit: Unit::Count,
        values: vec![total as f64],
    }]
}

/// The lake-gap datapoint for one run (task 0366), or nothing when the lake
/// did not fail or the run moved its cursor anyway.
pub fn lake_gap_metrics(gaps: u64, cursor_moved: bool) -> Vec<Metric> {
    if gaps == 0 || cursor_moved {
        return Vec::new();
    }
    vec![Metric {
        name: LAKE_GAPS,
        unit: Unit::Count,
        values: vec![gaps as f64],
    }]
}

/// The missing-candidates datapoint for one run (task 0242), or nothing when
/// the cold start read BE's `is_sac` set.
pub fn sac_candidates_unavailable_metrics(unavailable: bool) -> Vec<Metric> {
    if !unavailable {
        return Vec::new();
    }
    vec![Metric {
        name: SAC_CANDIDATES_UNAVAILABLE,
        unit: Unit::Count,
        values: vec![1.0],
    }]
}

/// Every datapoint of one successful run, for one [`publish`]. Shared by the
/// Lambda and `serve` (task 0367), so both feed the same alarms.
pub fn run_metrics(stats: &RunStats, lake: &LakeRun, sac_candidates_loaded: bool) -> Vec<Metric> {
    // Task 0125 — the candle-write latency.
    let mut m = write_latency_metrics(stats.ch_write.clone());
    // Task 0282 — the forced-progress escape hatch is the one path that
    // re-creates the loss that fix exists to prevent, and it is invisible from
    // outside: the run succeeds and the partial candle looks plausible.
    m.extend(forced_partial_flush_metrics(stats.forced_partial_flush));
    // Task 0291 — trades dropped because their pool is missing from
    // `prices.pool_registry`. Silent otherwise: the run succeeds.
    m.extend(unregistered_pool_event_metrics(
        stats.unregistered_pool_events.values().sum(),
    ));
    // Task 0242 — trades skipped on a SAC no proof resolved, and a processor
    // that runs without BE's `is_sac` set.
    m.extend(sac_unproven_metrics(stats.sac_unproven_skipped));
    m.extend(sac_candidates_unavailable_metrics(!sac_candidates_loaded));
    // Task 0329 — trades dropped because a token's decimals did not resolve.
    // Silent otherwise: the run succeeds without them.
    m.extend(trades_missing_decimals_metrics(
        stats.trades_missing_decimals,
    ));
    // Task 0366 — files this run read from the public lake, and its lake
    // failures when it did not move.
    m.extend(lake_fallback_read_metrics(lake.reads()));
    m.extend(lake_gap_metrics(
        lake.gaps(),
        stats.end_cursor != stats.start_cursor,
    ));
    m
}

/// Seconds from a ledger's close (Unix seconds) to `now`. Never below 0: a
/// validator's clock can be a little ahead of ours.
pub fn lag_seconds(close_time: i64, now: SystemTime) -> f64 {
    let now = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    (now.as_secs_f64() - close_time as f64).max(0.0)
}

/// One [`INGESTION_LAG`] datapoint.
pub fn ingestion_lag_metric(seconds: f64) -> Metric {
    Metric {
        name: INGESTION_LAG,
        unit: Unit::Seconds,
        values: vec![seconds],
    }
}

/// The Lambda's lag datapoint (task 0367): only for a run that wrote candles,
/// about once a minute, whose [`publish`] goes out anyway.
pub fn run_lag_metric(stats: &RunStats, now: SystemTime) -> Option<Metric> {
    stats.ch_write.as_ref()?;
    Some(ingestion_lag_metric(lag_seconds(
        stats.newest_close_time?,
        now,
    )))
}

/// The CloudWatch client for [`publish`], bounded on purpose: the publish is
/// best-effort, but without a timeout a stalled endpoint would hold the run
/// loop, and that is ingestion lag, not a dropped metric. Worst case ~6 s
/// (2 attempts x 3 s).
///
/// The bounds live on this client's own config, not on the shared `aws_cfg`, so
/// they never apply to the S3 ledger downloads or to credential resolution.
#[cfg(feature = "aws")]
pub fn cloudwatch_client(aws_cfg: &aws_config::SdkConfig) -> aws_sdk_cloudwatch::Client {
    use aws_sdk_cloudwatch::config::{Builder, retry::RetryConfig, timeout::TimeoutConfig};
    use std::time::Duration;

    aws_sdk_cloudwatch::Client::from_conf(
        Builder::from(aws_cfg)
            .timeout_config(
                TimeoutConfig::builder()
                    .connect_timeout(Duration::from_secs(1))
                    .operation_attempt_timeout(Duration::from_secs(3))
                    .operation_timeout(Duration::from_secs(6))
                    .build(),
            )
            .retry_config(RetryConfig::standard().with_max_attempts(2))
            .build(),
    )
}

/// Publish `metrics` to CloudWatch under [`METRIC_NAMESPACE`], tagged with an
/// `Environment` dimension. One `PutMetricData` call for the whole batch.
///
/// Each datum carries its raw `Values` (no `Counts`, which defaults to 1 per
/// value) rather than a `StatisticValues` set — a statistic set cannot be read
/// back as a percentile, and the dashboard asks this metric for `p50`/`p95`.
///
/// A no-op on an empty slice: `PutMetricData` with no data is an API error, so
/// an idle run must not reach the wire at all.
#[cfg(feature = "aws")]
pub async fn publish(
    client: &aws_sdk_cloudwatch::Client,
    environment: &str,
    metrics: &[Metric],
) -> Result<(), aws_sdk_cloudwatch::Error> {
    use aws_sdk_cloudwatch::types::{Dimension, MetricDatum, StandardUnit};

    if metrics.is_empty() {
        return Ok(());
    }

    let dimension = Dimension::builder()
        .name("Environment")
        .value(environment)
        .build();

    let data = metrics
        .iter()
        .map(|m| {
            MetricDatum::builder()
                .metric_name(m.name)
                .set_values(Some(m.values.clone()))
                .unit(match m.unit {
                    Unit::Milliseconds => StandardUnit::Milliseconds,
                    Unit::Seconds => StandardUnit::Seconds,
                    Unit::Count => StandardUnit::Count,
                })
                .dimensions(dimension.clone())
                .build()
        })
        .collect::<Vec<_>>();

    client
        .put_metric_data()
        .namespace(METRIC_NAMESPACE)
        .set_metric_data(Some(data))
        .send()
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Task 0282: the alarm on this metric is `>= 1` over `NOT_BREACHING`, which
    /// is only correct while a healthy run emits NOTHING. A `0` datapoint here
    /// would make "missing" and "healthy" different states and re-open the gap
    /// the alarm exists to close.
    #[test]
    fn a_run_that_did_not_force_publishes_no_datapoint() {
        assert!(
            forced_partial_flush_metrics(false).is_empty(),
            "the healthy path must put nothing on the wire, not a 0"
        );
    }

    /// Task 0291: same absent-while-healthy contract as the forced flush.
    #[test]
    fn a_run_that_dropped_no_unregistered_trades_publishes_no_datapoint() {
        assert!(unregistered_pool_event_metrics(0).is_empty());
    }

    /// Task 0329: same absent-while-healthy contract.
    #[test]
    fn trades_missing_decimals_publish_only_when_some_were_dropped() {
        assert!(trades_missing_decimals_metrics(0).is_empty());
        let m = trades_missing_decimals_metrics(3);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].name, TRADES_MISSING_DECIMALS);
        assert_eq!(m[0].values, vec![3.0]);
    }

    /// Task 0366: same absent-while-healthy contract.
    #[test]
    fn lake_fallback_reads_publish_only_when_the_lake_served_files() {
        assert!(lake_fallback_read_metrics(0).is_empty());
        let m = lake_fallback_read_metrics(2);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].name, LAKE_FALLBACK_READS);
        assert_eq!(m[0].values, vec![2.0]);
    }

    /// Task 0366: a lake gap counts only when it held the run.
    #[test]
    fn lake_gaps_publish_only_for_a_run_that_did_not_move() {
        assert!(lake_gap_metrics(0, false).is_empty());
        assert!(
            lake_gap_metrics(3, true).is_empty(),
            "the run moved: no stall"
        );
        let m = lake_gap_metrics(3, false);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].name, LAKE_GAPS);
        assert_eq!(m[0].values, vec![3.0]);
    }

    /// Task 0367: from the newest ledger read, not from the cursor.
    #[test]
    fn the_lambdas_lag_goes_out_only_with_a_run_that_wrote_candles() {
        let now = UNIX_EPOCH + std::time::Duration::from_millis(1_000_004_500);
        let held = RunStats {
            newest_close_time: Some(1_000_000),
            ..Default::default()
        };
        assert_eq!(run_lag_metric(&held, now), None, "no candle written");

        let wrote = RunStats {
            ch_write: Some(WriteLatency::default()),
            ..held
        };
        let m = run_lag_metric(&wrote, now).unwrap();
        assert_eq!(m.name, "IngestionLagSeconds");
        assert_eq!(m.unit, Unit::Seconds);
        assert_eq!(m.values, vec![4.5]);
    }

    #[test]
    fn a_ledger_closed_ahead_of_our_clock_is_no_lag() {
        assert_eq!(lag_seconds(1, UNIX_EPOCH), 0.0);
    }

    #[test]
    fn dropped_unregistered_trades_publish_one_count_of_the_total() {
        let m = unregistered_pool_event_metrics(7);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].name, UNREGISTERED_POOL_EVENTS);
        assert_eq!(m[0].unit, Unit::Count);
        assert_eq!(m[0].values, vec![7.0]);
    }

    /// Task 0242: absent while healthy, one count of the total otherwise.
    #[test]
    fn unproven_sac_skips_publish_only_when_non_zero() {
        assert!(sac_unproven_metrics(0).is_empty());
        let m = sac_unproven_metrics(3);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].name, SAC_UNPROVEN_SKIPPED);
        assert_eq!(m[0].unit, Unit::Count);
        assert_eq!(m[0].values, vec![3.0]);
    }

    /// Task 0242: absent while the set is loaded, one count per run otherwise.
    #[test]
    fn missing_sac_candidates_publish_one_per_run() {
        assert!(sac_candidates_unavailable_metrics(false).is_empty());
        let m = sac_candidates_unavailable_metrics(true);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].name, SAC_CANDIDATES_UNAVAILABLE);
        assert_eq!(m[0].unit, Unit::Count);
        assert_eq!(m[0].values, vec![1.0]);
    }

    #[test]
    fn a_forced_run_publishes_exactly_one_count_of_one() {
        let m = forced_partial_flush_metrics(true);
        assert_eq!(m.len(), 1, "one run that forced is one datapoint");
        assert_eq!(m[0].name, FORCED_PARTIAL_FLUSH);
        assert_eq!(m[0].unit, Unit::Count, "a tally of events, not a duration");
        assert_eq!(
            m[0].values,
            vec![1.0],
            "Sum over the alarm period counts runs, so each forced run contributes exactly 1"
        );
    }

    #[test]
    fn a_run_with_no_insert_publishes_no_datapoint() {
        assert!(
            write_latency_metrics(None).is_empty(),
            "an idle run must publish nothing at all — a zero would be a lie about write latency"
        );
    }

    #[test]
    fn a_single_insert_maps_to_one_datum_holding_one_value() {
        let mut l = WriteLatency::default();
        l.record(42.5);

        let m = write_latency_metrics(Some(l));
        assert_eq!(m.len(), 1, "exactly one datum, ever");

        let d = &m[0];
        assert_eq!(d.name, CH_WRITE_LATENCY);
        assert_eq!(d.unit, Unit::Milliseconds);
        assert_eq!(
            d.values,
            vec![42.5],
            "the raw measurement, not an aggregate — percentiles need the sample itself"
        );
    }

    #[test]
    fn several_inserts_fold_into_one_datum_of_raw_values() {
        let mut l = WriteLatency::default();
        l.record(30.0);
        l.record(10.0);
        l.record(20.0);

        let m = write_latency_metrics(Some(l));
        assert_eq!(
            m.len(),
            1,
            "1+N INSERTs are ONE datum carrying N values, not N datums"
        );

        let d = &m[0];
        assert_eq!(
            d.values,
            vec![30.0, 10.0, 20.0],
            "every sample survives to CloudWatch — an aggregate here would kill p50/p95"
        );
    }

    #[test]
    fn a_carrier_with_no_samples_maps_to_nothing() {
        // Defensive: PutMetricData with an empty datum list is an API error, so
        // the mapping must yield nothing for the publish to skip.
        assert!(write_latency_metrics(Some(WriteLatency::default())).is_empty());
    }

    #[test]
    fn the_smallest_value_is_the_smallest_measurement_never_zero() {
        // The `Default`-initialised-to-0.0 trap: every sample is well above
        // zero, so the smallest value published must be too.
        let mut l = WriteLatency::default();
        l.record(180.0);
        l.record(240.0);

        let m = write_latency_metrics(Some(l));
        let values = &m[0].values;
        let smallest = values.iter().cloned().fold(f64::INFINITY, f64::min);
        let largest = values.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        assert_eq!(smallest, 180.0);
        assert_eq!(largest, 240.0);
        assert!(
            m.iter().all(|d| d.values.iter().all(|v| *v != 0.0)),
            "no datum may carry a zero — a 0 ms write never happened"
        );
    }

    #[test]
    fn more_than_one_hundred_and_fifty_samples_split_across_datums() {
        // `Values` accepts at most 150 entries per datum (PutMetricData API
        // limit), so a long run spills into a second datum of the SAME metric
        // rather than being truncated or aggregated away.
        let mut l = WriteLatency::default();
        for i in 1..=151 {
            l.record(i as f64);
        }

        let m = write_latency_metrics(Some(l));
        assert_eq!(
            m.len(),
            2,
            "151 samples are 150 + 1, not one oversized datum"
        );
        assert_eq!(m[0].values.len(), MAX_VALUES_PER_DATUM);
        assert_eq!(m[1].values.len(), 1);
        assert_eq!(m[1].values, vec![151.0]);
        assert!(
            m.iter().all(|d| d.name == CH_WRITE_LATENCY
                && d.unit == Unit::Milliseconds
                && !d.values.is_empty()),
            "every datum is the same metric, same unit, and carries values"
        );
    }
}
