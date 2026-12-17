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
    cursor::{ClickHouseCursor, Cursor, CursorError},
    metrics,
    object_fetcher::{FallbackFetcher, LakeRun, S3Fetcher},
    reconcile::Reconciler,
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
/// Logical consumer key for this processor's row in `prices.ingest_cursor`.
const CURSOR_ID: &str = "ledger-processor";
/// Past this a run ends at its last whole minute, never before one (task
/// 0366): a third of the 60 s Lambda timeout, leaving room for one more read,
/// the writes and the metric publish. A run commits its cursor only at its end, so one that
/// outlives the timeout saves nothing. See `Reconciler::with_time_budget`.
const RUN_TIME_BUDGET: std::time::Duration = std::time::Duration::from_secs(20);
/// One read from the public lake, body included (task 0366). A file is up to
/// ~400 KB (median ~150–210 KB); the lake client's own timeouts end at the
/// headers (6 s).
const LAKE_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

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
        LAKE_READ_TIMEOUT,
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
    let cursor = ClickHouseCursor::new(sink.client().clone(), CURSOR_ID);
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
        cursor_id = CURSOR_ID,
        "prices-ledger-processor cold start ready"
    );

    let reconciler: Arc<R> = Arc::new(
        Reconciler::new(fetcher, cursor, sink, registry, pool_registry)
            .with_time_budget(RUN_TIME_BUDGET),
    );

    // CloudWatch client for `ClickHouseWriteLatencyMs` (task 0125). Built once
    // at cold start; the publish itself is best-effort per invocation and runs
    // only after the cursor commit, so a CloudWatch failure never redelivers a
    // doorbell.
    //
    // Bounded on purpose: the publish is best-effort, but without a timeout a
    // stalled CloudWatch endpoint would hold the invocation open until the
    // 60 s Lambda limit — and with reserved concurrency 1 that is ingestion
    // lag, not a dropped metric. Worst case with these numbers is ~6 s
    // (2 attempts x 3 s), well inside the ~5 s ledger cadence's slack.
    //
    // The bounds live on the CloudWatch client's own config, not on the shared
    // `aws_cfg`, so they never apply to the S3 ledger downloads or to
    // credential resolution.
    let cw_conf = aws_sdk_cloudwatch::config::Builder::from(&aws_cfg)
        .timeout_config(
            aws_sdk_cloudwatch::config::timeout::TimeoutConfig::builder()
                .connect_timeout(std::time::Duration::from_secs(1))
                .operation_attempt_timeout(std::time::Duration::from_secs(3))
                .operation_timeout(std::time::Duration::from_secs(6))
                .build(),
        )
        .retry_config(
            aws_sdk_cloudwatch::config::retry::RetryConfig::standard().with_max_attempts(2),
        )
        .build();
    let cw = Arc::new(aws_sdk_cloudwatch::Client::from_conf(cw_conf));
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

                // Task 0125 — publish the candle-write latency. This sits in the
                // `Ok` arm ON PURPOSE: reaching it means `reconcile` already
                // committed the cursor, so the rows are durable and nothing here
                // can reach the `Err` arm below, which is the sole path that
                // pushes a `BatchItemFailure`. Best-effort: a CloudWatch failure
                // is a warning, never a redelivered doorbell.
                let mut m = metrics::write_latency_metrics(stats.ch_write);
                // Task 0282 — the forced-progress escape hatch is the one path
                // that re-creates the loss this fix exists to prevent, and it is
                // invisible from outside: the doorbell is consumed successfully,
                // the queue drains, and the partial candle looks plausible. Ride
                // along on the same PutMetricData so an alarm can see it.
                m.extend(metrics::forced_partial_flush_metrics(
                    stats.forced_partial_flush,
                ));
                // Task 0291 — trades dropped because their pool is missing from
                // `prices.pool_registry`. Silent otherwise: the run succeeds.
                m.extend(metrics::unregistered_pool_event_metrics(
                    stats.unregistered_pool_events.values().sum(),
                ));
                // Task 0242 — trades skipped on a SAC no proof resolved.
                m.extend(metrics::sac_unproven_metrics(stats.sac_unproven_skipped));
                // Task 0242 — this container runs without BE's `is_sac` set.
                m.extend(metrics::sac_candidates_unavailable_metrics(
                    !sac_candidates_loaded,
                ));
                // Task 0329 — trades dropped because a token's decimals did not
                // resolve. Silent otherwise: the run succeeds without them.
                m.extend(metrics::trades_missing_decimals_metrics(
                    stats.trades_missing_decimals,
                ));
                // Task 0366 — files this run read from the public lake, and
                // its lake failures when it did not move.
                m.extend(metrics::lake_fallback_read_metrics(lake_run.reads()));
                m.extend(metrics::lake_gap_metrics(
                    lake_run.gaps(),
                    stats.end_cursor != stats.start_cursor,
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
