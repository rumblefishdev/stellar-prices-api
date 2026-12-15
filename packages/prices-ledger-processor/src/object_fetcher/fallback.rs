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
//! A run commits its cursor only at its end, so one that outlives the Lambda
//! timeout commits nothing, and the next starts from the same place. A slow
//! lake must therefore end a run early, not stretch it: once a run has spent
//! its budget on the second source, every further miss is a gap. The run then
//! stops and commits what it read, and the next doorbell carries on.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tracing::warn;

use super::{FetchError, ObjectFetcher};

/// What the second source did in the current run. The handler calls
/// [`LakeRun::start`] before each run and reads [`LakeRun::reads`] after it.
#[derive(Default)]
pub struct LakeRun {
    reads: AtomicU64,
    spent_ms: AtomicU64,
}

impl LakeRun {
    pub fn start(&self) {
        self.reads.store(0, Ordering::Relaxed);
        self.spent_ms.store(0, Ordering::Relaxed);
    }

    /// Objects the second source served in this run (`LakeFallbackReads`).
    pub fn reads(&self) -> u64 {
        self.reads.load(Ordering::Relaxed)
    }
}

pub struct FallbackFetcher<P, S> {
    primary: P,
    secondary: S,
    run: Arc<LakeRun>,
    budget: Duration,
}

impl<P, S> FallbackFetcher<P, S> {
    /// `budget` is the time one run may spend waiting on `secondary`.
    pub fn new(primary: P, secondary: S, run: Arc<LakeRun>, budget: Duration) -> Self {
        Self {
            primary,
            secondary,
            run,
            budget,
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
        if self.run.spent_ms.load(Ordering::Relaxed) >= self.budget.as_millis() as u64 {
            warn!(key, "fallback budget spent for this run; treated as a gap");
            return Ok(None);
        }
        let started = Instant::now();
        let result = self.secondary.fetch(key).await;
        let spent = started.elapsed().as_millis() as u64;
        self.run.spent_ms.fetch_add(spent, Ordering::Relaxed);
        match result {
            Ok(Some(bytes)) => {
                self.run.reads.fetch_add(1, Ordering::Relaxed);
                Ok(Some(bytes))
            }
            Ok(None) => Ok(None),
            Err(error) => {
                warn!(%error, key, "fallback source failed; treated as a gap");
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
    }

    #[tokio::test]
    async fn a_failing_lake_reads_as_a_gap_not_an_error() {
        let lake = dir_with(&[]);
        std::fs::create_dir(lake.path().join("k")).unwrap(); // reading a directory fails
        let f = fetcher(&dir_with(&[]), &lake);
        assert_eq!(f.fetch("k").await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_failing_primary_still_fails_the_run() {
        let ours = dir_with(&[]);
        std::fs::create_dir(ours.path().join("k")).unwrap();
        let f = fetcher(&ours, &dir_with(&[("k", b"lake")]));
        assert!(f.fetch("k").await.is_err());
    }

    #[tokio::test]
    async fn a_spent_budget_makes_a_miss_a_gap_until_the_next_run() {
        let (ours, lake) = (dir_with(&[]), dir_with(&[("k", b"lake")]));
        let mut f = fetcher(&ours, &lake);
        f.budget = Duration::ZERO;
        assert_eq!(f.fetch("k").await.unwrap(), None);
        assert_eq!(f.run.reads(), 0);

        f.budget = Duration::from_millis(1);
        f.run.spent_ms.store(5, Ordering::Relaxed); // a slow read earlier in the run
        assert_eq!(f.fetch("k").await.unwrap(), None);
        f.run.start();
        assert_eq!(f.fetch("k").await.unwrap(), Some(b"lake".to_vec()));
        assert_eq!(f.run.reads(), 1);
    }
}
