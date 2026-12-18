//! S3-backed [`ObjectFetcher`] — the production fetch path.
//!
//! Reads Galexie `*.xdr.zst` objects from BE's `stellar-ledger-data` bucket by
//! their derived key. A `NoSuchKey` or `NoSuchBucket` is mapped to `Ok(None)`
//! (a gap → the reconcile loop stops cleanly, or `FallbackFetcher` asks the
//! lake), every other S3 error to `Err`. Bucket name arrives via env var (CDK
//! injects it from `/platform/{env}/…` SSM at deploy).
//!
//! [`S3Fetcher::public_lake`] reads the same keys from SDF's public data lake
//! (task 0366), the fallback behind BE's bucket.

use aws_sdk_s3::Client;
use aws_sdk_s3::error::ProvideErrorMetadata;
use tracing::warn;

use super::{FetchError, ObjectFetcher};
use crate::galexie_key::{PUBLIC_LAKE_PREFIX, object_key};

/// SDF's public data lake: Galexie keys identical to BE's bucket, under
/// [`PUBLIC_LAKE_PREFIX`].
pub const PUBLIC_LAKE_BUCKET: &str = "aws-public-blockchain";
pub const PUBLIC_LAKE_REGION: &str = "us-east-2";

pub struct S3Fetcher {
    client: Client,
    bucket: String,
    prefix: String,
}

impl S3Fetcher {
    pub fn new(client: Client, bucket: impl Into<String>) -> Self {
        Self {
            client,
            bucket: bucket.into(),
            prefix: String::new(),
        }
    }

    /// The public lake: anonymous reads in its own region. Each request is
    /// bounded the way the CloudWatch publish is (1 s connect, 3 s attempt,
    /// 6 s in all), but those end when the headers arrive: the body is read
    /// after them, so `FallbackFetcher` bounds the whole read.
    pub async fn public_lake() -> Self {
        use aws_config::{retry::RetryConfig, timeout::TimeoutConfig};
        use std::time::Duration;
        let cfg = aws_config::defaults(aws_config::BehaviorVersion::latest())
            .region(aws_config::Region::new(PUBLIC_LAKE_REGION))
            .no_credentials()
            .timeout_config(
                TimeoutConfig::builder()
                    .connect_timeout(Duration::from_secs(1))
                    .operation_attempt_timeout(Duration::from_secs(3))
                    .operation_timeout(Duration::from_secs(6))
                    .build(),
            )
            .retry_config(RetryConfig::standard().with_max_attempts(2))
            .load()
            .await;
        Self {
            client: Client::new(&cfg),
            bucket: PUBLIC_LAKE_BUCKET.into(),
            prefix: PUBLIC_LAKE_PREFIX.into(),
        }
    }

    /// Build from the ambient AWS config (Lambda execution role).
    pub async fn from_env(bucket: impl Into<String>) -> Self {
        let cfg = aws_config::defaults(aws_config::BehaviorVersion::latest())
            .load()
            .await;
        Self::new(Client::new(&cfg), bucket)
    }
}

impl ObjectFetcher for S3Fetcher {
    async fn fetch(&self, key: &str) -> Result<Option<Vec<u8>>, FetchError> {
        let object = object_key(&self.prefix, key);
        match self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(&object)
            .send()
            .await
        {
            Ok(out) => {
                let data = out.body.collect().await.map_err(|e| FetchError::Backend {
                    key: object.clone(),
                    detail: e.to_string(),
                })?;
                Ok(Some(data.into_bytes().to_vec()))
            }
            Err(err) => {
                let svc = err.into_service_error();
                if svc.is_no_such_key() {
                    Ok(None)
                } else if svc.code() == Some("NoSuchBucket") {
                    // A deleted bucket is a miss too (task 0367): the explorer
                    // retires its bucket, and the lake is asked only on a miss.
                    // Logged, because a wrong bucket name looks the same.
                    // `GetObjectError` has no variant for it, so match the code.
                    warn!(bucket = %self.bucket, key = %object, "bucket does not exist; read as a miss");
                    Ok(None)
                } else {
                    Err(FetchError::Backend {
                        key: object,
                        detail: svc.to_string(),
                    })
                }
            }
        }
    }
}
