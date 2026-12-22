//! Lambda entrypoint — SQS doorbell handler (built only with `--features lambda`).
//!
//! Cold start mirrors BE's indexer: eager config + connectivity validation, then
//! one shared [`Reconciler`] reused across invocations. The SQS message body is
//! **ignored** — production doorbells arrive via SNS fan-out
//! (`S3 ObjectCreated → SNS (BE-owned) → prices-ingest-{env} SQS + DLQ → here`,
//! 2026-06-10 cross-team decision); raw or SNS-wrapped, the handler just runs
//! the doorbell-cursor reconcile loop. `reservedConcurrency = 1` (set in CDK)
//! keeps runs serial, which is the ordering guarantee.
//!
//! Transport here is production: S3 object fetch + ClickHouse over mTLS (task
//! 0052). A file BE's bucket lacks is read from SDF's public data lake (task
//! 0366). The cursor is durable in `prices.ingest_cursor` (task 0064), sharing
//! the sink's mTLS client, so it survives execution-environment recycles instead
//! of rewinding to the `INITIAL_CURSOR` seed on every cold start.

use std::sync::Arc;

use aws_lambda_events::sqs::{BatchItemFailure, SqsBatchResponse, SqsEvent};
use lambda_runtime::{Error, LambdaEvent, run, service_fn};
use prices_ledger_processor::{
    cursor::{ClickHouseCursor, Cursor, CursorError, LIVE_CURSOR_ID},
    metrics,
    object_fetcher::{FallbackFetcher, LakeRun, READ_TIMEOUT, S3Fetcher},
    reconcile::{RUN_TIME_BUDGET, Reconciler},
    sink::ClickHouseSink,
};
use tracing::{error, info, warn};

const ENV_BUCKET: &str = "BUCKET_NAME";
const ENV_INITIAL_CURSOR: &str = "INITIAL_CURSOR";
const ENV_MAX_ITERATIONS: &str = "MAX_ITERATIONS";
/// Deployment environment, set on the function by CDK. Every custom metric in
/// this account carries it as its `Environment` dimension.
const ENV_NAME: &str = "ENV_NAME";
const DEFAULT_MAX_ITERATIONS: usize = 16;

type R = Reconciler<FallbackFetcher<S3Fetcher, S3Fetcher>, ClickHouseCursor, ClickHouseSink>;

#[tokio::main]
async fn main() -> Result<(), Error> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .json()
        .init();

    // Eager cold-start init — a missing env / unreachable cluster should be a
    // Lambda Init error, not a per-event panic.
    let bucket = std::env::var(ENV_BUCKET)
        .map_err(|_| Error::from(format!("{ENV_BUCKET} env var is required")))?;
    let max_iterations: usize = std::env::var(ENV_MAX_ITERATIONS)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_MAX_ITERATIONS);

    // Load the ambient AWS config ONCE and share it between every SDK client
    // in this binary (S3 below, CloudWatch further down): each load builds its
    // own credential-provider chain and HTTP client, and this Lambda runs at
    // reserved concurrency 1, so cold-start latency is ingestion lag. Joined
    // with the mTLS sink init — the two are independent (config load vs.
    // Secrets-extension fetch + mTLS handshake) — so they overlap.
    let (aws_cfg, sink, lake) = tokio::join!(
        aws_config::defaults(aws_config::BehaviorVersion::latest()).load(),
        ClickHouseSink::from_lambda_env(),
        S3Fetcher::public_lake()
    );
    let sink = sink?;
    // Task 0366: a file BE's bucket lacks is read from SDF's public data lake,
    // so a restored `prices` refills from any point. Started and read per run.
    let lake_run = Arc::new(LakeRun::default());
    let fetcher = FallbackFetcher::new(
        S3Fetcher::new(aws_sdk_s3::Client::new(&aws_cfg), &bucket),
        lake,
        lake_run.clone(),
        READ_TIMEOUT,
    );

    // Four independent ClickHouse reads on the cold path — the durable cursor
    // (task 0064), the two registries and BE's SAC set — joined so they overlap
    // instead of running serially (same reasoning as the fetcher+sink join
    // above). All use the sink's shared client; clients are cheap to clone and
    // pool-backed, so concurrent queries are safe. `load_ingest_registry` joins
    // the asset registry with BE's SAC set itself.
    //
    // - cursor.read(): last processed ledger from `prices.ingest_cursor`. Durable,
    //   so the loop resumes across execution-environment recycles instead of
    //   rewinding to INITIAL_CURSOR every cold start (the freeze this task fixes).
    // - load_ingest_registry: the identities already in `prices.assets`, armed
    //   with the contracts BE flags `is_sac` in `default.soroban_contracts`, read
    //   with prices_writer's SELECT on that table (task 0242). A flagged token no
    //   SAC proof resolves is skipped, not minted. A failed BE read does NOT fail
    //   Init: ingest runs without candidates and every invocation publishes
    //   `SacCandidatesUnavailable` until a cold start reads the set again.
    //   `tests/sac_identity.rs` pins this call.
    // - load_pool_registry: discovered AMM pool classification from
    //   `prices.pool_registry` (task 0078). The processor writes back only the
    //   pools it learns from factory events (task 0291; `prices_writer` holds
    //   INSERT on `prices.*`), and never applies schema — so the table MUST
    //   already exist (created by
    //   init.sql, applied out-of-band; task 0076). Present-but-empty (registry not
    //   yet seeded by the 0053 backfill) is fine: AMM swaps for pre-existing pools
    //   stay unresolved but SDEX is unaffected. ABSENT is NOT fine: the read errors
    //   and init fails (taking SDEX down too), so schema must be applied before deploy.
    let cursor = ClickHouseCursor::new(sink.client().clone(), LIVE_CURSOR_ID);
    let (cursor_state, registry, pool_registry) = tokio::join!(
        cursor.read(),
        sink.load_ingest_registry(),
        sink.load_pool_registry(),
    );
    let (registry, sac_candidates_loaded) = registry?;
    let pool_registry = pool_registry?;

    // Seed only on a genuinely empty table (true first run); any OTHER read error
    // (transient CH failure, or a missing table) must NOT be treated as empty —
    // seeding would clobber a healthy durable cursor with the floor value and
    // re-freeze the frontier. Fail Init loudly instead: the retry cold-starts and
    // reads cleanly once CH recovers, and a truly missing table stays a loud,
    // alarmable Init failure.
    match cursor_state {
        Ok(at) => info!(at, "resumed cursor from ClickHouse"),
        Err(CursorError::Empty) => match std::env::var(ENV_INITIAL_CURSOR)
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
        {
            Some(seed) => {
                cursor.write(seed).await?;
                info!(
                    seed,
                    "seeded cursor from INITIAL_CURSOR (empty ingest_cursor)"
                );
            }
            // No seed configured: leave the table empty; the first reconcile run's
            // read errors and DLQs (recoverable once a seed is set).
            None => {
                info!("ingest_cursor empty and no INITIAL_CURSOR set — first doorbell will DLQ")
            }
        },
        Err(e) => {
            return Err(Error::from(format!(
                "ingest_cursor read failed at init: {e}"
            )));
        }
    }

    info!(
        %bucket,
        max_iterations,
        cursor_id = LIVE_CURSOR_ID,
        "prices-ledger-processor cold start ready"
    );

    let reconciler: Arc<R> = Arc::new(
        Reconciler::new(fetcher, cursor, sink, registry, pool_registry)
            .with_time_budget(RUN_TIME_BUDGET),
    );

    // Built once at cold start; the publish itself is best-effort per
    // invocation and runs only after the cursor commit, so a CloudWatch failure
    // never redelivers a doorbell.
    let cw = Arc::new(metrics::cloudwatch_client(&aws_cfg));
    let env_name = Arc::new(std::env::var(ENV_NAME).unwrap_or_else(|_| {
        // Every datapoint would land on `Environment=unknown`, a dimension no
        // widget or alarm reads. Loud, but not fatal: ingestion must not stop
        // over telemetry.
        tracing::error!(
            var = ENV_NAME,
            "environment variable missing — write-latency metrics will be tagged Environment=unknown and no dashboard will show them"
        );
        "unknown".to_string()
    }));

    run(service_fn(move |event: LambdaEvent<SqsEvent>| {
        let r = reconciler.clone();
        let cw = cw.clone();
        let env_name = env_name.clone();
        let lake_run = lake_run.clone();
        async move {
            handler(
                event,
                r,
                max_iterations,
                cw,
                env_name,
                lake_run,
                sac_candidates_loaded,
            )
            .await
        }
    }))
    .await
}

async fn handler(
    event: LambdaEvent<SqsEvent>,
    reconciler: Arc<R>,
    max_iterations: usize,
    cw: Arc<aws_sdk_cloudwatch::Client>,
    env_name: Arc<String>,
    lake_run: Arc<LakeRun>,
    sac_candidates_loaded: bool,
) -> Result<SqsBatchResponse, Error> {
    let (payload, _ctx) = event.into_parts();
    let mut batch_item_failures = Vec::new();

    for msg in &payload.records {
        let message_id = msg.message_id.clone().unwrap_or_default();
        // Per run, so a failed run's lake reads are not counted in the next.
        lake_run.start();
        match reconciler.run(max_iterations).await {
            Ok(stats) => {
                info!(
                    message_id = %message_id,
                    start = stats.start_cursor,
                    end = stats.end_cursor,
                    persisted = stats.ledgers_persisted,
                    held_back = stats.ledgers_held_back,
                    forced_partial_flush = stats.forced_partial_flush,
                    rows = stats.rows_emitted,
                    pools_persisted = stats.pools_persisted,
                    "doorbell processed"
                );

                // This sits in the `Ok` arm ON PURPOSE: reaching it means
                // `reconcile` already committed the cursor, so the rows are
                // durable and nothing here can reach the `Err` arm below, which
                // is the sole path that pushes a `BatchItemFailure`. Best-effort:
                // a CloudWatch failure is a warning, never a redelivered doorbell.
                let mut m = metrics::run_metrics(&stats, &lake_run, sac_candidates_loaded);
                m.extend(metrics::run_lag_metric(
                    &stats,
                    std::time::SystemTime::now(),
                ));
                if let Err(e) = metrics::publish(&cw, &env_name, &m).await {
                    warn!(error = %e, "cloudwatch metric publish failed (non-fatal)");
                }
            }
            Err(e) => {
                error!(
                    message_id = %message_id,
                    error = %e,
                    "reconcile failed — will redeliver doorbell"
                );
                batch_item_failures.push(BatchItemFailure {
                    item_identifier: message_id,
                });
            }
        }
    }

    Ok(SqsBatchResponse {
        batch_item_failures,
    })
}
