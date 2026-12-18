//! Object-source trait — the production-swap seam where prototype-mode
//! local-disk reads become `aws_sdk_s3::Client::get_object` calls.

use std::future::Future;
use std::time::Duration;

pub mod fallback;
pub mod local_disk;
#[cfg(feature = "aws")]
pub mod s3;
pub mod two_minute_rule;

pub use fallback::{FallbackFetcher, LakeRun};
pub use local_disk::LocalDiskFetcher;
#[cfg(feature = "aws")]
pub use s3::{S3Fetcher, Store};
pub use two_minute_rule::TwoMinuteRule;

/// One read, body included: of the public lake (task 0366) and of the box
/// store (task 0367). A file is ~180 KB (p99 ~400 KB, 713 KB at most over 26
/// hours); the S3 clients' own timeouts end at the headers (6 s).
pub const READ_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error("i/o error fetching {key}: {source}")]
    Io {
        key: String,
        #[source]
        source: std::io::Error,
    },
    #[error("object-store error fetching {key}: {detail}")]
    Backend { key: String, detail: String },
}

pub trait ObjectFetcher {
    /// `Ok(Some(bytes))` on hit, `Ok(None)` on miss (treat as a gap and
    /// stop the reconcile run), `Err(...)` on a hard error.
    fn fetch(&self, key: &str) -> impl Future<Output = Result<Option<Vec<u8>>, FetchError>> + Send;
}
