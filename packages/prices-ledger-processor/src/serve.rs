//! The reconcile as a long-running service (task 0367): [`run`] in place of the
//! Lambda's doorbell. The same [`Reconciler::run`], one runner at a time: two
//! would race the cursor. That is not checked here; the cutover stops the Lambda
//! before it starts this.
//!
//! What the Lambda gets for free and a service does not: a limit on each run,
//! a wait between attempts, and a cold start now and then. There is no
//! background task, so none can end unnoticed: a panic ends the process.

use std::future::Future;
use std::pin::pin;
use std::time::{Duration, SystemTime};

use tokio::time::{Instant, sleep, timeout};
use tracing::{error, info, warn};

use crate::cursor::Cursor;
use crate::metrics::{Metric, ingestion_lag_metric, lag_seconds, run_metrics};
use crate::object_fetcher::{LakeRun, ObjectFetcher};
use crate::reconcile::Reconciler;
use crate::sink::{CandleSink, ColdStart, SinkError};

/// The most ledgers one run reads: production's `ledgerProcessor.maxIterations`.
/// It must stay above the ledgers of one minute (12 at most), or a run writes a
/// PARTIAL minute (task 0282).
const MAX_ITERATIONS: usize = 32;

/// The longest one run may take: the Lambda's function timeout. A run cut here
/// is a kill before the cursor write, so the next one starts where it did.
const RUN_TIMEOUT: Duration = Duration::from_secs(60);

/// The longest one metric publish may take. The CloudWatch client gives up
/// after 6 s by itself; this holds whatever it does.
const PUBLISH_TIMEOUT: Duration = Duration::from_secs(10);

/// The lag is sent at most this often: while runs succeed, still at least once in
/// each minute, the period of the alarm planned on it.
const LAG_EVERY: Duration = Duration::from_secs(30);

/// Wait after a run that moved nothing: about one ledger's time, the pace of the
/// Lambda's doorbells.
// ponytail: each run reads the whole open minute again, up to 12 files. If this
// wait must get shorter, ask for the next file alone before starting a run.
const IDLE_WAIT: Duration = Duration::from_secs(5);

/// Wait after a failed run, doubled for each failure in a row. At most 20 s: the
/// two-minute rule sees the store only when a run asks it, so waits up to a
/// minute would read the lake after three.
const RETRY_WAIT: Duration = Duration::from_secs(5);
const RETRY_WAIT_MAX: Duration = Duration::from_secs(20);

/// How often the registries are loaded again. The Lambda's cold starts did it,
/// every ~2 h: without it a token flagged `is_sac` after the start is never a
/// candidate (task 0242), and decimals added by hand are never read (task 0329).
const REFRESH_EVERY: Duration = Duration::from_secs(2 * 60 * 60);

/// The longest one load of the registries may take, at the start and after it.
pub const LOAD_TIMEOUT: Duration = Duration::from_secs(60);

/// Reconcile until `stop` resolves. A failed run is logged and tried again from
/// the cursor; it never ends the service, and no ledger is skipped.
///
/// A stop is taken between runs, so it can take as long as one run and one
/// publish: 70 s at most. A kill inside a run is safe too: the cursor is
/// written last.
pub async fn run<F, C, S>(
    reconciler: &Reconciler<F, C, S>,
    lake_run: &LakeRun,
    mut sac_candidates_loaded: bool,
    load: impl AsyncFn() -> Result<ColdStart, SinkError>,
    publish: impl AsyncFn(Vec<Metric>),
    stop: impl Future<Output = ()>,
) where
    F: ObjectFetcher + Sync,
    C: Cursor + Sync,
    S: CandleSink + Sync,
{
    let mut stop = pin!(stop);
    let mut failures_in_a_row = 0;
    let mut loaded_at = Instant::now();
    // The lag at the end of the last run that succeeded, and when that was. It
    // grows from there by itself; a run that failed does not touch it.
    let mut lag: Option<(f64, Instant)> = None;
    let mut lag_sent_at: Option<Instant> = None;
    loop {
        // Per run, so a failed run's lake reads are not counted in the next.
        lake_run.start();
        let (wait, mut metrics) = match timeout(RUN_TIMEOUT, reconciler.run(MAX_ITERATIONS)).await {
            Ok(Ok(stats)) => {
                failures_in_a_row = 0;
                lake_run.succeeded();
                // A run that found no file read no ledger: the one before it is
                // still the newest, and its lag goes on growing.
                if let Some(close_time) = stats.newest_close_time {
                    lag = Some((lag_seconds(close_time, SystemTime::now()), Instant::now()));
                }
                let wait = if stats.end_cursor == stats.start_cursor {
                    IDLE_WAIT
                } else {
                    Duration::ZERO
                };
                (wait, run_metrics(&stats, lake_run, sac_candidates_loaded))
            }
            failed => {
                failures_in_a_row += 1;
                let wait = retry_wait(failures_in_a_row);
                match failed {
                    Ok(Err(error)) => {
                        error!(%error, failures_in_a_row, ?wait, "reconcile failed — will retry")
                    }
                    _ => {
                        error!(limit = ?RUN_TIMEOUT, failures_in_a_row, ?wait, "reconcile cut — will retry")
                    }
                }
                (wait, Vec::new())
            }
        };
        if let Some((seconds, since)) = lag
            && lag_sent_at.is_none_or(|at| at.elapsed() >= LAG_EVERY)
        {
            lag_sent_at = Some(Instant::now());
            metrics.push(ingestion_lag_metric(
                seconds + since.elapsed().as_secs_f64(),
            ));
        }
        if timeout(PUBLISH_TIMEOUT, publish(metrics)).await.is_err() {
            warn!(limit = ?PUBLISH_TIMEOUT, "metric publish cut (non-fatal)");
        }
        tokio::select! {
            biased;
            () = &mut stop => return,
            () = sleep(wait) => {}
        }

        if loaded_at.elapsed() < REFRESH_EVERY {
            continue;
        }
        loaded_at = Instant::now();
        let fresh = tokio::select! {
            biased;
            () = &mut stop => return,
            fresh = timeout(LOAD_TIMEOUT, load()) => fresh,
        };
        match fresh {
            // A load without the `is_sac` set must not replace one that has it.
            Ok(Ok(fresh)) if fresh.sac_candidates_loaded || !sac_candidates_loaded => {
                sac_candidates_loaded = fresh.sac_candidates_loaded;
                reconciler.refresh(fresh.assets, fresh.pools).await;
                info!(sac_candidates_loaded, "registries loaded again");
            }
            Ok(Ok(_)) => warn!("is_sac set unreadable — keeping the registries as they are"),
            Ok(Err(error)) => warn!(%error, "registry load failed — keeping them as they are"),
            Err(_) => warn!(limit = ?LOAD_TIMEOUT, "registry load cut — keeping them as they are"),
        }
    }
}

/// The wait after the `failures_in_a_row`-th failure: 5, 10, 20, 20 s.
fn retry_wait(failures_in_a_row: u32) -> Duration {
    let doublings = failures_in_a_row.saturating_sub(1).min(8);
    (RETRY_WAIT * 2u32.pow(doublings)).min(RETRY_WAIT_MAX)
}
