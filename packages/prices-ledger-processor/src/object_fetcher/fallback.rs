//! [`ObjectFetcher`] that asks a second source for a key the first one lacks
//! (task 0366): the explorer's ledger bucket first, SDF's public data lake
//! second. Lake files give the processor the same rows (task 0365), so a
//! restored `prices` refills from any point without our bucket keeping files.
//!
//! The second source can only help. A hard error from it is logged and read as
//! a miss, so a lake outage never fails a run the first source alone would
//! have finished. The two sources are asked in turn for every gap, the chain
//! tip included: there the lake normally has no file yet either, and the run
//! stops exactly as it did before.
//!
//! Each read from the second source is cut at `read_timeout`, the body
//! included (the SDK's own timeouts end when the headers arrive), and a cut
//! read is a gap like an error. How long a whole run may take is the
//! reconciler's call (`Reconciler::with_time_budget`): only it knows where a
//! minute ends.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::Instant;
use tracing::{info, warn};

use super::{FetchError, ObjectFetcher};

/// What the second source did in the current run. The handler calls
/// [`LakeRun::start`] before each run and reads the counts after it. It also
/// holds the two-minute clock, which spans runs.
#[derive(Default)]
pub struct LakeRun {
    reads: AtomicU64,
    gaps: AtomicU64,
    /// Set by [`TwoMinuteRule`](super::TwoMinuteRule): the rest of this run
    /// does not ask the first source.
    lake_only: AtomicBool,
    /// When the first source first gave no answer since the last run it served
    /// whole ([`TwoMinuteRule`](super::TwoMinuteRule)).
    pub(super) silent_since: Mutex<Option<Instant>>,
}

impl LakeRun {
    pub fn start(&self) {
        self.reads.store(0, Ordering::Relaxed);
        self.gaps.store(0, Ordering::Relaxed);
        self.lake_only.store(false, Ordering::Relaxed);
    }

    pub(super) fn set_lake_only(&self) {
        self.lake_only.store(true, Ordering::Relaxed);
    }

    pub(super) fn lake_only(&self) -> bool {
        self.lake_only.load(Ordering::Relaxed)
    }

    /// After a run that succeeded. If the first source served all of it, the
    /// two-minute clock starts again. A run read from the lake leaves it, so
    /// while the source stays silent the next run goes to the lake at once.
    pub fn succeeded(&self) {
        if self.lake_only() {
            return;
        }
        let mut silent_since = self.silent_since.lock().expect("no panic under the lock");
        if let Some(since) = silent_since.take() {
            info!(silent = ?since.elapsed(), "the store serves a whole run again");
        }
    }

    /// Objects the second source served in this run (`LakeFallbackReads`).
    pub fn reads(&self) -> u64 {
        self.reads.load(Ordering::Relaxed)
    }

    /// Reads from the second source that failed or were cut and so ended the
    /// run at a gap (`LakeGaps`).
    pub fn gaps(&self) -> u64 {
        self.gaps.load(Ordering::Relaxed)
    }
}

pub struct FallbackFetcher<P, S> {
    primary: P,
    secondary: S,
    run: Arc<LakeRun>,
    read_timeout: Duration,
}

impl<P, S> FallbackFetcher<P, S> {
    /// `read_timeout` bounds one read from `secondary`, body included.
    pub fn new(primary: P, secondary: S, run: Arc<LakeRun>, read_timeout: Duration) -> Self {
        Self {
            primary,
            secondary,
            run,
            read_timeout,
        }
    }
}

impl<P, S> ObjectFetcher for FallbackFetcher<P, S>
where
    P: ObjectFetcher + Sync,
    S: ObjectFetcher + Sync,
{
    async fn fetch(&self, key: &str) -> Result<Option<Vec<u8>>, FetchError> {
        if let Some(bytes) = self.primary.fetch(key).await? {
            return Ok(Some(bytes));
        }
        match tokio::time::timeout(self.read_timeout, self.secondary.fetch(key)).await {
            Ok(Ok(Some(bytes))) => {
                self.run.reads.fetch_add(1, Ordering::Relaxed);
                Ok(Some(bytes))
            }
            Ok(Ok(None)) => Ok(None),
            Ok(Err(error)) => {
                self.run.gaps.fetch_add(1, Ordering::Relaxed);
                warn!(%error, key, "fallback source failed; treated as a gap");
                Ok(None)
            }
            Err(_) => {
                self.run.gaps.fetch_add(1, Ordering::Relaxed);
                warn!(key, timeout = ?self.read_timeout, "fallback read cut; treated as a gap");
                Ok(None)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object_fetcher::LocalDiskFetcher;
    use tempfile::{TempDir, tempdir};

    fn dir_with(files: &[(&str, &[u8])]) -> TempDir {
        let dir = tempdir().unwrap();
        for (key, bytes) in files {
            std::fs::write(dir.path().join(key), bytes).unwrap();
        }
        dir
    }

    fn fetcher(
        ours: &TempDir,
        lake: &TempDir,
    ) -> FallbackFetcher<LocalDiskFetcher, LocalDiskFetcher> {
        FallbackFetcher::new(
            LocalDiskFetcher::new(ours.path()),
            LocalDiskFetcher::new(lake.path()),
            Arc::new(LakeRun::default()),
            Duration::from_secs(60),
        )
    }

    #[tokio::test]
    async fn a_file_missing_from_our_bucket_is_read_from_the_lake() {
        let (ours, lake) = (dir_with(&[]), dir_with(&[("k", b"lake")]));
        let f = fetcher(&ours, &lake);
        assert_eq!(f.fetch("k").await.unwrap(), Some(b"lake".to_vec()));
        assert_eq!(f.run.reads(), 1);
    }

    #[tokio::test]
    async fn our_file_wins_and_the_lake_is_not_counted() {
        let (ours, lake) = (dir_with(&[("k", b"ours")]), dir_with(&[("k", b"lake")]));
        let f = fetcher(&ours, &lake);
        assert_eq!(f.fetch("k").await.unwrap(), Some(b"ours".to_vec()));
        assert_eq!(f.run.reads(), 0);
    }

    #[tokio::test]
    async fn missing_from_both_is_a_gap() {
        let f = fetcher(&dir_with(&[]), &dir_with(&[]));
        assert_eq!(f.fetch("k").await.unwrap(), None);
        // The lake's plain 404 at the tip, not a failure: no `LakeGaps`.
        assert_eq!((f.run.reads(), f.run.gaps()), (0, 0));
    }

    #[tokio::test]
    async fn a_failing_lake_reads_as_a_gap_not_an_error() {
        let lake = dir_with(&[]);
        std::fs::create_dir(lake.path().join("k")).unwrap(); // reading a directory fails
        let f = fetcher(&dir_with(&[]), &lake);
        assert_eq!(f.fetch("k").await.unwrap(), None);
        assert_eq!(f.run.gaps(), 1);
    }

    #[tokio::test]
    async fn a_failing_primary_still_fails_the_run() {
        let ours = dir_with(&[]);
        std::fs::create_dir(ours.path().join("k")).unwrap();
        let f = fetcher(&ours, &dir_with(&[("k", b"lake")]));
        assert!(f.fetch("k").await.is_err());
    }

    /// A lake that answers after `delay`, as a slow network would.
    struct SlowLake {
        disk: LocalDiskFetcher,
        delay: Duration,
    }

    impl ObjectFetcher for SlowLake {
        async fn fetch(&self, key: &str) -> Result<Option<Vec<u8>>, FetchError> {
            tokio::time::sleep(self.delay).await;
            self.disk.fetch(key).await
        }
    }

    #[tokio::test]
    async fn a_slow_lake_read_is_cut_and_read_as_a_gap() {
        let (ours, lake) = (dir_with(&[]), dir_with(&[("k", b"lake")]));
        let f = FallbackFetcher::new(
            LocalDiskFetcher::new(ours.path()),
            SlowLake {
                disk: LocalDiskFetcher::new(lake.path()),
                delay: Duration::from_secs(5),
            },
            Arc::new(LakeRun::default()),
            Duration::from_millis(20),
        );
        assert_eq!(f.fetch("k").await.unwrap(), None);
        assert_eq!((f.run.reads(), f.run.gaps()), (0, 1));
        f.run.start();
        assert_eq!((f.run.reads(), f.run.gaps()), (0, 0), "reset per run");
    }
}
