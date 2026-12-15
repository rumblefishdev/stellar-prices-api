//! The processor's lake fallback against the real public data lake (task 0366):
//! anonymous reads in `us-east-2` work, and a missing file is a miss, not an
//! error (the lake answers 404).
#![cfg(feature = "lambda")]

use prices_ledger_processor::galexie_key::ledger_s3_key;
use prices_ledger_processor::object_fetcher::{ObjectFetcher, S3Fetcher};

#[tokio::test]
#[ignore = "requires public network — third-party uptime; never gates a PR"]
async fn public_lake_serves_a_known_ledger_and_misses_a_future_one() {
    let lake = S3Fetcher::public_lake().await;
    let hit = lake.fetch(&ledger_s3_key(65_990_000)).await.unwrap();
    assert!(hit.is_some_and(|b| !b.is_empty()));
    assert_eq!(lake.fetch(&ledger_s3_key(999_999_999)).await.unwrap(), None);
}
