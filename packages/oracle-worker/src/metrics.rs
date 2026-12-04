//! Oracle telemetry — the CloudWatch metrics behind task 0231's dark-feed
//! alarms, derived from a completed pass's [`OracleStats`].
//!
//! ## Why this exists
//!
//! [`crate::reflector_timestamp_to_epoch_seconds`] (task 0227) made the worker
//! **refuse** an implausible Reflector reading instead of writing it. That is
//! correct and it is only half the requirement: the rejection increments a
//! counter and logs at `error`, but [`crate::run_oracle`] still returns `Ok`,
//! the Lambda reports success, and nothing watches. If Reflector changes
//! `lastprice`'s unit again, every reading is refused — correctly — and the
//! poll feed goes 100% dark with a green Lambda in front of it. That trades
//! five months of silently *wrong* rows for an indefinite silently *absent*
//! feed: the same defect wearing different clothes.
//!
//! ## Shape
//!
//! Deliberately copied from `enrichment-worker/src/metrics.rs` rather than
//! reinvented: the mapping ([`pass_metrics`] / [`failure_metrics`]) is a pure
//! function compiled into every build, so it is unit-testable without the AWS
//! SDK, and the publish ([`publish`]) is gated behind the `lambda` feature (it
//! pulls `aws-sdk-cloudwatch`) and is best-effort — a CloudWatch failure logs a
//! warning rather than failing the poll.
//!
//! ## The three states an operator must be able to tell apart
//!
//! This is task 0218's lesson applied to a second worker: `Ok`-only publishing
//! makes a *failed* run indistinguishable from a run that *never happened* —
//! both emit nothing.
//!
//! | state | signal |
//! |---|---|
//! | never invoked | **no datapoint at all** — `-dark-feed` fires (missing is breaching; task 0346) |
//! | ran, wrote nothing | AWS/Lambda `Invocations`, no `Errors`; `OracleRowsWritten=0` |
//! | ran, failed | AWS/Lambda `Errors`; `OracleRowsWritten=0` |
//!
//! Runs and failed runs were custom series until task 0347; they repeated
//! AWS/Lambda `Invocations` and `Errors` and nothing read them.
//!
//! No pass-duration metric is published. The oracle Lambda does exactly one
//! thing per invocation, so `AWS/Lambda` `Duration` already measures the pass
//! with nothing else folded into it — unlike the enrichment worker, where three
//! stages share an invocation and the split is the whole point.

use crate::OracleStats;

/// CloudWatch namespace for all oracle metrics. Must match the
/// `cloudwatch:namespace` condition on the Lambda role's `PutMetricData` grant
/// and the alarm wiring in `infra/`, or the publish fails closed at runtime
/// while the deploy stays green.
pub const METRIC_NAMESPACE: &str = "Prices/Oracle";

/// CloudWatch unit for a [`Metric`]. Every oracle metric is a count — see the
/// module docs on why no duration is published.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Count,
}

/// One CloudWatch datum: a metric name, its value, and unit.
#[derive(Debug, Clone, PartialEq)]
pub struct Metric {
    pub name: &'static str,
    pub value: f64,
    pub unit: Unit,
}

/// Map a completed pass's [`OracleStats`] to its CloudWatch metrics.
///
///   * `OracleRowsWritten` — rows written to `oracle_prices` this pass. **The
///     dark-feed series.** Sustained zero is the symptom that catches every
///     cause, including ones not yet imagined; alarm on this one first.
///   * `OracleTimestampRejected` — readings refused by the 0227 plausibility
///     guard. Its own series because, among the pass's ordinary skips, a
///     Reflector unit change would look like nothing at all. Here, any
///     non-zero value names the cause directly. The skip total and the symbols
///     queried are in the log line and the Lambda response only (task 0347).
///   * `OracleUsdRatesSnapshotted` — rows copied into `prices.usd_rate` for the
///     PEG set, canonical USDC (task 0167). Zero is normal on a steady-state
///     pass, which is exactly why it needs a series rather than an alarm:
///     [`OracleStats`] already records that zero *forever* while `written`
///     climbs is the failure, and that is a shape only a plotted history shows.
///     ⚠️ Peg set only — see [`OracleStats::rates_snapshotted`] for why the
///     measured set must not be folded in (task 0228).
///   * `OracleMeasuredRatesSnapshotted` — the same for the MEASURED set, the
///     native asset (task 0228). The same zero-forever shape is its failure.
pub fn pass_metrics(stats: &OracleStats) -> Vec<Metric> {
    let count = |name: &'static str, value: f64| Metric {
        name,
        value,
        unit: Unit::Count,
    };
    vec![
        count("OracleRowsWritten", stats.written as f64),
        count("OracleTimestampRejected", stats.timestamp_rejected as f64),
        count("OracleUsdRatesSnapshotted", stats.rates_snapshotted as f64),
        count(
            "OracleMeasuredRatesSnapshotted",
            stats.measured_rates_snapshotted as f64,
        ),
    ]
}

/// Metrics for a pass that failed before producing an [`OracleStats`] — i.e.
/// [`crate::run_oracle`] returned [`crate::OracleFailure`], so the per-symbol
/// totals were never assembled.
///
/// `OracleRowsWritten` is published as an explicit `0` rather than omitted: a
/// failed pass genuinely wrote nothing, and the dark-feed alarm must see it as
/// a breaching datapoint instead of as missing data it might treat as
/// `notBreaching`.
///
/// `OracleTimestampRejected` carries `rejected` — the count the failed pass had
/// **already measured**, since rejections happen in the per-symbol loop, ahead
/// of the ClickHouse writes that are the likely reason a pass dies. Publishing
/// it here is the same principle as publishing at all on the error path: the
/// signal was measured, so it must not be lost because something later broke.
pub fn failure_metrics(rejected: usize) -> Vec<Metric> {
    let count = |name: &'static str, value: f64| Metric {
        name,
        value,
        unit: Unit::Count,
    };
    vec![
        count("OracleRowsWritten", 0.0),
        count("OracleTimestampRejected", rejected as f64),
    ]
}

/// Publish `metrics` to CloudWatch under [`METRIC_NAMESPACE`], tagged with an
/// `Environment` dimension. One `PutMetricData` call for the whole batch.
///
/// ⚠️ The `Environment` dimension is part of the metric's identity: an alarm
/// that omits it, or spells it differently, watches a series that does not
/// exist and returns 0 datapoints rather than an error (task 0204 shipped 10 of
/// 13 alarms blind this way). Whatever `infra/` declares must match the
/// `ENV_NAME` the Lambda actually runs with.
#[cfg(feature = "lambda")]
pub async fn publish(
    client: &aws_sdk_cloudwatch::Client,
    environment: &str,
    metrics: &[Metric],
) -> Result<(), aws_sdk_cloudwatch::Error> {
    use aws_sdk_cloudwatch::types::{Dimension, MetricDatum, StandardUnit};

    let dimension = Dimension::builder()
        .name("Environment")
        .value(environment)
        .build();

    let data = metrics
        .iter()
        .map(|m| {
            MetricDatum::builder()
                .metric_name(m.name)
                .value(m.value)
                .unit(match m.unit {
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

    fn by<'a>(metrics: &'a [Metric], name: &str) -> &'a Metric {
        metrics
            .iter()
            .find(|m| m.name == name)
            .unwrap_or_else(|| panic!("metric {name} present"))
    }

    #[test]
    fn maps_every_pass_stat() {
        let stats = OracleStats {
            queried: 30,
            written: 27,
            skipped: 3,
            timestamp_rejected: 1,
            rates_snapshotted: 12,
            measured_rates_snapshotted: 0,
        };
        let m = pass_metrics(&stats);

        assert_eq!(by(&m, "OracleRowsWritten").value, 27.0);
        assert_eq!(by(&m, "OracleUsdRatesSnapshotted").value, 12.0);
        assert_eq!(by(&m, "OracleTimestampRejected").value, 1.0);
        assert_eq!(by(&m, "OracleMeasuredRatesSnapshotted").value, 0.0);
        // Runs, failures, skips and symbols queried are not series (task 0347).
        assert_eq!(m.len(), 4);
    }

    /// 0228 review finding 1. The measured set (XLM) snapshots rows on every
    /// pass, so if its count were folded into `OracleUsdRatesSnapshotted` a
    /// stalled USDC snapshot — non-fatal, logged only — would never show the
    /// "zero forever while `OracleRowsWritten` climbs" shape this series exists
    /// for. And since 0228 the pivot's only post-epoch rate is USDC's `oracle`
    /// rows. So the peg series stays peg-only, and the measured set gets its own.
    #[test]
    fn a_stalled_peg_snapshot_reads_zero_however_many_measured_rows_land() {
        let stats = OracleStats {
            queried: 30,
            written: 28,
            skipped: 2,
            timestamp_rejected: 0,
            rates_snapshotted: 0,
            measured_rates_snapshotted: 1,
        };
        let m = pass_metrics(&stats);
        assert_eq!(by(&m, "OracleUsdRatesSnapshotted").value, 0.0);
        assert_eq!(by(&m, "OracleMeasuredRatesSnapshotted").value, 1.0);
    }

    /// The dark-feed case: the guard refuses every reading, so nothing is
    /// written and the Lambda still succeeds. `OracleRowsWritten` must be an
    /// explicit `0` datapoint — if this were omitted, the alarm would see
    /// missing data instead of a breach, which is the whole failure 0231
    /// exists to close.
    #[test]
    fn a_wholly_dark_pass_publishes_an_explicit_zero_written() {
        let stats = OracleStats {
            queried: 30,
            written: 0,
            skipped: 30,
            timestamp_rejected: 30,
            rates_snapshotted: 0,
            measured_rates_snapshotted: 0,
        };
        let m = pass_metrics(&stats);
        let written = by(&m, "OracleRowsWritten");
        assert_eq!(written.value, 0.0);
        assert_eq!(written.unit, Unit::Count);
        // …and the cause is named on its own series, not buried in the skips.
        assert_eq!(by(&m, "OracleTimestampRejected").value, 30.0);
    }

    /// A single rejection among otherwise healthy readings must still be
    /// visible. Read off the skip total alone this is 3 vs 2 — noise; on its
    /// own series it is a step off zero.
    #[test]
    fn one_rejection_is_visible_apart_from_ordinary_skips() {
        let healthy = OracleStats {
            queried: 30,
            written: 28,
            skipped: 2,
            timestamp_rejected: 0,
            rates_snapshotted: 4,
            measured_rates_snapshotted: 0,
        };
        let one_bad = OracleStats {
            written: 27,
            skipped: 3,
            timestamp_rejected: 1,
            ..healthy
        };
        assert_eq!(
            by(&pass_metrics(&healthy), "OracleTimestampRejected").value,
            0.0
        );
        assert_eq!(
            by(&pass_metrics(&one_bad), "OracleTimestampRejected").value,
            1.0
        );
    }

    /// A failed run wrote nothing, and the dark-feed alarm must see that as a
    /// breaching zero, not as missing data.
    #[test]
    fn a_failed_run_publishes_an_explicit_zero_written() {
        let m = failure_metrics(0);
        assert_eq!(by(&m, "OracleRowsWritten").value, 0.0);
        assert_eq!(m.len(), 2);
    }

    /// A pass that refused a reading and THEN died must still report the
    /// rejection. The rejections happen in the per-symbol loop, ahead of the
    /// ClickHouse writes that are the likely failure — so this is a real
    /// ordering, not a hypothetical, and dropping the count would lose the one
    /// signal task 0231 exists to produce on exactly the invocation that had
    /// something to say.
    #[test]
    fn a_failed_run_still_reports_rejections_it_had_already_measured() {
        let m = failure_metrics(2);
        assert_eq!(by(&m, "OracleTimestampRejected").value, 2.0);
    }

    /// Both mappings publish the dark-feed series, or the alarm reads one
    /// shape from success and another from failure.
    #[test]
    fn both_mappings_publish_rows_written() {
        for m in [pass_metrics(&OracleStats::default()), failure_metrics(0)] {
            assert!(m.iter().any(|x| x.name == "OracleRowsWritten"));
        }
    }
}
