//! The processor's lake fallback against the real public data lake (task 0366):
//! anonymous reads in `us-east-2` work, and a missing file is a miss, not an
//! error (the lake answers 404). A deleted primary bucket is a miss too, so a
//! run goes on from the lake (task 0367).
#![cfg(feature = "lambda")]

use std::sync::Arc;
use std::time::Duration;

use prices_ledger_processor::galexie_key::ledger_s3_key;
use prices_ledger_processor::object_fetcher::{FallbackFetcher, LakeRun, ObjectFetcher, S3Fetcher};

#[tokio::test]
#[ignore = "requires public network — third-party uptime; never gates a PR"]
async fn public_lake_serves_a_known_ledger_and_misses_a_future_one() {
    let lake = S3Fetcher::public_lake().await;
    let hit = lake.fetch(&ledger_s3_key(65_990_000)).await.unwrap();
    assert!(hit.is_some_and(|b| !b.is_empty()));
    assert_eq!(lake.fetch(&ledger_s3_key(999_999_999)).await.unwrap(), None);
}

/// S3 answers `NoSuchBucket` for a bucket that does not exist, signed or not.
/// No one can create a bucket named `xn--…`, so this one never will.
#[tokio::test]
#[ignore = "requires public network — third-party uptime; never gates a PR"]
async fn a_deleted_bucket_is_a_miss_and_the_lake_is_read() {
    let cfg = aws_config::defaults(aws_config::BehaviorVersion::latest())
        .region(aws_config::Region::new("eu-central-1"))
        .no_credentials()
        .load()
        .await;
    let gone = S3Fetcher::new(
        aws_sdk_s3::Client::new(&cfg),
        "xn--prices-0367-deleted-bucket",
    );
    let key = ledger_s3_key(65_990_000);
    assert_eq!(gone.fetch(&key).await.unwrap(), None);

    let run = Arc::new(LakeRun::default());
    let f = FallbackFetcher::new(
        gone,
        S3Fetcher::public_lake().await,
        run.clone(),
        Duration::from_secs(8),
    );
    assert!(f.fetch(&key).await.unwrap().is_some_and(|b| !b.is_empty()));
    assert_eq!(run.reads(), 1);
}
