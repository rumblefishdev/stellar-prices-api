//! S3-backed [`ObjectFetcher`] — the production fetch path.
//!
//! Reads Galexie `*.xdr.zst` objects from BE's `stellar-ledger-data` bucket by
//! their derived key. A `NoSuchKey` or `NoSuchBucket` is mapped to `Ok(None)`
//! (a gap → the reconcile loop stops cleanly, or `FallbackFetcher` asks the
//! lake), every other S3 error to `Err`. Bucket name arrives via env var (CDK
//! injects it from `/platform/{env}/…` SSM at deploy).
//!
//! [`S3Fetcher::public_lake`] reads the same keys from SDF's public data lake
//! (task 0366), the fallback behind BE's bucket. [`S3Fetcher::store`] reads them
//! from an S3-compatible store with its own keys (task 0367).

use std::time::Duration;

use aws_config::retry::RetryConfig;
use aws_config::timeout::TimeoutConfig;
use aws_sdk_s3::Client;
use aws_sdk_s3::error::{DisplayErrorContext, ProvideErrorMetadata, SdkError};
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

/// An S3-compatible store: versitygw on the box (task 0367).
pub struct Store {
    pub endpoint: String,
    /// The region requests are signed for. The store's own setting, not AWS's:
    /// versitygw refuses a signature for any other region.
    pub region: String,
    pub bucket: String,
    pub access_key_id: String,
    pub secret_access_key: String,
}

/// Bounds on one request, the way the CloudWatch publish is bounded: 1 s
/// connect, 3 s attempt, 6 s in all. They end when the headers arrive: the body
/// is read after them, so the caller bounds the whole read
/// ([`READ_TIMEOUT`](super::READ_TIMEOUT)).
fn limits() -> (TimeoutConfig, RetryConfig) {
    (
        TimeoutConfig::builder()
            .connect_timeout(Duration::from_secs(1))
            .operation_attempt_timeout(Duration::from_secs(3))
            .operation_timeout(Duration::from_secs(6))
            .build(),
        RetryConfig::standard().with_max_attempts(2),
    )
}

impl S3Fetcher {
    pub fn new(client: Client, bucket: impl Into<String>) -> Self {
        Self {
            client,
            bucket: bucket.into(),
            prefix: String::new(),
        }
    }

    /// `store`, with the lake client's limits (task 0367, agreed 9).
    pub fn store(store: Store) -> Self {
        use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region};
        let (timeouts, retries) = limits();
        let cfg = aws_sdk_s3::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .endpoint_url(store.endpoint)
            .force_path_style(true)
            .region(Region::new(store.region))
            .credentials_provider(Credentials::new(
                store.access_key_id,
                store.secret_access_key,
                None,
                None,
                "store keys",
            ))
            .timeout_config(timeouts)
            .retry_config(retries)
            .build();
        Self::new(Client::from_conf(cfg), store.bucket)
    }

    /// The public lake: anonymous reads in its own region.
    pub async fn public_lake() -> Self {
        let (timeouts, retries) = limits();
        let cfg = aws_config::defaults(aws_config::BehaviorVersion::latest())
            .region(aws_config::Region::new(PUBLIC_LAKE_REGION))
            .no_credentials()
            .timeout_config(timeouts)
            .retry_config(retries)
            .load()
            .await;
        Self {
            client: Client::new(&cfg),
            bucket: PUBLIC_LAKE_BUCKET.into(),
            prefix: PUBLIC_LAKE_PREFIX.into(),
        }
    }

    /// Whether the bucket exists, for `serve`'s start (review of #465): a
    /// missing bucket is a miss when reading, so a wrong `BUCKET_NAME` would
    /// read the lake for ever with no error. `Err` when the store gives no
    /// answer, which is the two-minute rule's case, not a wrong name.
    pub async fn bucket_exists(&self) -> Result<bool, FetchError> {
        match self.client.head_bucket().bucket(&self.bucket).send().await {
            Ok(_) => Ok(true),
            Err(err) if err.as_service_error().is_some_and(|e| e.is_not_found()) => Ok(false),
            Err(err) => Err(FetchError::Backend {
                key: self.bucket.clone(),
                detail: DisplayErrorContext(&err).to_string(),
            }),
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
            // No answer from the store: say why (refused, timed out), which
            // `into_service_error` reduces to "unhandled error".
            Err(err) if !matches!(err, SdkError::ServiceError(_)) => Err(FetchError::Backend {
                key: object,
                detail: DisplayErrorContext(&err).to_string(),
            }),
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
