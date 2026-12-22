//! The Prices Ledger Processor as a service on the box (task 0367):
//! `prices_ledger_processor::serve` around the same reconcile the Lambda runs.
//!
//! Ledger files come from the box store (versitygw), and from SDF's public lake
//! when the store has none or gives no answer for two minutes. ClickHouse is
//! reached over plain HTTP on the box's own network, not through Caddy.
//!
//! Environment, all required. A missing value stops the start: a fallback here
//! would read or write the wrong place in silence. So does a bucket the store
//! says it does not have.
//!
//! - `ENV_NAME` — the `Environment` dimension of every metric.
//! - `LEDGER_S3_ENDPOINT`, `LEDGER_S3_REGION`, `BUCKET_NAME`,
//!   `LEDGER_S3_ACCESS_KEY_ID`, `LEDGER_S3_SECRET_ACCESS_KEY` — the store, with
//!   keys of its own. The region is the store's, not AWS's: versitygw's default
//!   is `us-east-1`, and it refuses a request signed for another.
//! - `CLICKHOUSE_URL`, `CLICKHOUSE_USER`, `CLICKHOUSE_PASSWORD`.
//! - `AWS_REGION`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` — for CloudWatch
//!   only.
//!
//! Optional: `SOROBAN_RPC_URL`, with the Lambda's default, and `RUST_LOG`.
//!
//! The cursor must exist: the service goes on from where the Lambda stopped and
//! never seeds one. SIGTERM ends it after the run it is on, 70 s at most.

use std::sync::Arc;

use prices_ledger_processor::{
    cursor::{ClickHouseCursor, Cursor, LIVE_CURSOR_ID},
    metrics,
    object_fetcher::{
        FallbackFetcher, LakeRun, READ_TIMEOUT, S3Fetcher, Store, TwoMinuteRule,
        two_minute_rule::PATIENCE,
    },
    reconcile::{RUN_TIME_BUDGET, Reconciler},
    serve,
    sink::ClickHouseSink,
};
use tokio::signal::unix::{SignalKind, signal};
use tracing::{info, warn};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // `aws_config` logs the access key id it loaded at INFO.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,aws_config=warn".into()),
        )
        .json()
        .init();

    let env_name = required("ENV_NAME")?;
    let store = Store {
        endpoint: required("LEDGER_S3_ENDPOINT")?,
        region: required("LEDGER_S3_REGION")?,
        bucket: required("BUCKET_NAME")?,
        access_key_id: required("LEDGER_S3_ACCESS_KEY_ID")?,
        secret_access_key: required("LEDGER_S3_SECRET_ACCESS_KEY")?,
    };
    let clickhouse_url = required("CLICKHOUSE_URL")?;
    let sink = ClickHouseSink::plaintext_as(
        &clickhouse_url,
        &required("CLICKHOUSE_USER")?,
        &required("CLICKHOUSE_PASSWORD")?,
    );
    // Read by the SDK itself. Without them every publish would fail, with a
    // warning as the only trace.
    for name in ["AWS_REGION", "AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"] {
        required(name)?;
    }
    // Before the first slow step, so a stop during the start is not lost.
    let mut sigterm = signal(SignalKind::terminate())?;

    info!(
        %env_name,
        ledger_endpoint = %store.endpoint,
        ledger_region = %store.region,
        bucket = %store.bucket,
        %clickhouse_url,
        "prices-ledger-processor serve — starting"
    );

    // A missing bucket reads as a miss in a run, so a wrong `BUCKET_NAME` would
    // read the lake for ever: stop on it here. A store that gives no answer is
    // the two-minute rule's case, not a stop.
    let bucket = store.bucket.clone();
    let store = S3Fetcher::store(store);
    match store.bucket_exists().await {
        Ok(true) => {}
        Ok(false) => return Err(format!("bucket {bucket} does not exist in the store").into()),
        Err(error) => warn!(%error, "the store gives no answer; its bucket is not checked"),
    }

    let cursor = ClickHouseCursor::new(sink.client().clone(), LIVE_CURSOR_ID);
    // Any failure ends the process, and the container's restart tries again.
    let (at, start) = tokio::time::timeout(serve::LOAD_TIMEOUT, async {
        tokio::try_join!(
            async { cursor.read().await.map_err(|e| e.to_string()) },
            async { sink.load_cold_start().await.map_err(|e| e.to_string()) },
        )
    })
    .await
    .map_err(|_| format!("ClickHouse gave no answer in {:?}", serve::LOAD_TIMEOUT))??;

    let aws_cfg = aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await;
    let cloudwatch = metrics::cloudwatch_client(&aws_cfg);
    let lake_run = Arc::new(LakeRun::default());
    let fetcher = FallbackFetcher::new(
        TwoMinuteRule::new(store, lake_run.clone(), READ_TIMEOUT, PATIENCE),
        S3Fetcher::public_lake().await,
        lake_run.clone(),
        READ_TIMEOUT,
    );
    let reconciler = Reconciler::new(fetcher, cursor, sink.clone(), start.assets, start.pools)
        .with_time_budget(RUN_TIME_BUDGET);

    info!(at, "resumed cursor from ClickHouse");
    serve::run(
        &reconciler,
        &lake_run,
        start.sac_candidates_loaded,
        async || sink.load_cold_start().await,
        async |m| {
            if let Err(e) = metrics::publish(&cloudwatch, &env_name, &m).await {
                let error = aws_sdk_cloudwatch::error::DisplayErrorContext(&e);
                warn!(%error, "cloudwatch metric publish failed (non-fatal)");
            }
        },
        async {
            sigterm.recv().await;
            info!("SIGTERM — stopping after the current run");
        },
    )
    .await;
    info!("prices-ledger-processor serve — stopped");
    Ok(())
}

fn required(name: &str) -> Result<String, String> {
    std::env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("{name} is not set"))
}
