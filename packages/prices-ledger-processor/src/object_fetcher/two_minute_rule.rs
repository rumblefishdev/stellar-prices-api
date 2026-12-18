//! The two-minute rule (task 0367, agreed 5 and 9–11): a store that gives no
//! answer for two minutes is a miss, so `FallbackFetcher` asks the lake.
//!
//! An answer is a file or a 404 (`Ok` from the store, a missing bucket
//! included); it resets the clock. Anything else is no answer: a 403, a 5xx, a
//! timeout, a refused connection. Before two minutes it fails the run, so a
//! restart of the store never reads as a missing file; after them, the run
//! asks the store for one key only and reads the rest from the lake.
//!
//! The clock is in memory: a restart of the service starts it again.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::{Instant, timeout};
use tracing::{info, warn};

use super::{FetchError, LakeRun, ObjectFetcher};

/// How long the store may give no answer before the lake is asked.
pub const PATIENCE: Duration = Duration::from_secs(120);

pub struct TwoMinuteRule<P> {
    store: P,
    run: Arc<LakeRun>,
    read_timeout: Duration,
    patience: Duration,
    /// When the store was first asked and gave no answer, since its last one.
    silent_since: Mutex<Option<Instant>>,
}

impl<P> TwoMinuteRule<P> {
    /// `run` is the one given to the `FallbackFetcher` around this: its
    /// [`LakeRun::start`] makes the next run ask the store again.
    /// `read_timeout` bounds one read, body included.
    pub fn new(store: P, run: Arc<LakeRun>, read_timeout: Duration, patience: Duration) -> Self {
        Self {
            store,
            run,
            read_timeout,
            patience,
            silent_since: Mutex::new(None),
        }
    }
}

impl<P: ObjectFetcher + Sync> ObjectFetcher for TwoMinuteRule<P> {
    async fn fetch(&self, key: &str) -> Result<Option<Vec<u8>>, FetchError> {
        if self.run.lake_only() {
            return Ok(None);
        }
        let asked = Instant::now();
        let answer = timeout(self.read_timeout, self.store.fetch(key))
            .await
            .unwrap_or_else(|_| {
                Err(FetchError::Backend {
                    key: key.into(),
                    detail: format!("no whole answer in {:?}", self.read_timeout),
                })
            });

        let mut silent_since = self.silent_since.lock().expect("no panic under the lock");
        let error = match answer {
            Ok(found) => {
                if let Some(since) = silent_since.take() {
                    info!(silent = ?since.elapsed(), "the store answers again");
                }
                return Ok(found);
            }
            Err(error) => error,
        };
        let silent = silent_since.get_or_insert(asked).elapsed();
        if silent < self.patience {
            return Err(error);
        }
        warn!(%error, ?silent, "the store gives no answer; this run reads the lake");
        self.run.set_lake_only();
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object_fetcher::FallbackFetcher;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[derive(Clone, Copy)]
    enum Says {
        File,
        Miss,
        Nothing,
        Hangs,
    }
    use Says::*;

    /// Answers from a script; the last answer repeats.
    struct Scripted {
        script: Mutex<VecDeque<Says>>,
        asked: Arc<AtomicU64>,
    }

    impl ObjectFetcher for Scripted {
        async fn fetch(&self, key: &str) -> Result<Option<Vec<u8>>, FetchError> {
            self.asked.fetch_add(1, Ordering::Relaxed);
            let says = {
                let mut script = self.script.lock().unwrap();
                match script.len() {
                    1 => script[0],
                    _ => script.pop_front().unwrap(),
                }
            };
            match says {
                File => Ok(Some(b"file".to_vec())),
                Miss => Ok(None),
                Nothing => Err(FetchError::Backend {
                    key: key.into(),
                    detail: "AccessDenied".into(),
                }),
                Hangs => std::future::pending().await,
            }
        }
    }

    type Fetcher = FallbackFetcher<TwoMinuteRule<Scripted>, Scripted>;

    /// The store scripted, in front of a lake that has every file. Also returns
    /// the counter of the store's requests.
    fn fetcher(store: &[Says]) -> (Fetcher, Arc<LakeRun>, Arc<AtomicU64>) {
        let run = Arc::new(LakeRun::default());
        let asked = Arc::new(AtomicU64::new(0));
        let scripted = |says: &[Says], asked: &Arc<AtomicU64>| Scripted {
            script: Mutex::new(says.iter().copied().collect()),
            asked: asked.clone(),
        };
        let store = TwoMinuteRule::new(
            scripted(store, &asked),
            run.clone(),
            Duration::from_secs(8),
            PATIENCE,
        );
        let lake = scripted(&[File], &Arc::default());
        let f = FallbackFetcher::new(store, lake, run.clone(), Duration::from_secs(8));
        (f, run, asked)
    }

    async fn wait(secs: u64) {
        tokio::time::advance(Duration::from_secs(secs)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn no_answer_fails_the_run_until_two_minutes_then_the_lake_is_read() {
        let (f, run, _) = fetcher(&[Nothing]);
        assert!(f.fetch("k").await.is_err());
        wait(119).await;
        run.start();
        assert!(f.fetch("k").await.is_err(), "not yet two minutes");
        assert_eq!(run.reads(), 0);
        wait(1).await;
        run.start();
        assert!(f.fetch("k").await.unwrap().is_some());
        assert_eq!(run.reads(), 1, "from the lake");
    }

    #[tokio::test(start_paused = true)]
    async fn a_store_that_hangs_is_cut_and_gives_no_answer() {
        let (f, run, _) = fetcher(&[Hangs]);
        let started = Instant::now();
        assert!(f.fetch("k").await.is_err());
        assert_eq!(started.elapsed(), Duration::from_secs(8));
        // Counted from when it was asked, so 112 s later is two minutes.
        wait(112).await;
        run.start();
        assert!(f.fetch("k").await.unwrap().is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_file_or_a_404_resets_the_clock() {
        for answer in [File, Miss] {
            let (f, _, _) = fetcher(&[Nothing, answer, Nothing]);
            assert!(f.fetch("k").await.is_err());
            wait(100).await;
            assert!(f.fetch("k").await.is_ok());
            wait(100).await;
            assert!(
                f.fetch("k").await.is_err(),
                "200 s in all, but not in a row"
            );
            wait(119).await;
            assert!(f.fetch("k").await.is_err());
            wait(1).await;
            assert!(f.fetch("k").await.unwrap().is_some());
        }
    }

    /// Agreed 10: asking for every key would cost up to 8 s a key.
    #[tokio::test(start_paused = true)]
    async fn past_two_minutes_a_run_asks_the_store_for_one_key_only() {
        let (f, run, asked) = fetcher(&[Nothing, Nothing, Nothing, File]);
        assert!(f.fetch("1").await.is_err());
        wait(120).await;
        for expected_asks in [2, 3] {
            run.start();
            for key in ["1", "2", "3"] {
                assert!(f.fetch(key).await.unwrap().is_some());
            }
            assert_eq!(asked.load(Ordering::Relaxed), expected_asks);
            assert_eq!(run.reads(), 3);
        }
        // The store is back: the next run reads every key from it.
        run.start();
        for key in ["1", "2", "3"] {
            assert!(f.fetch(key).await.unwrap().is_some());
        }
        assert_eq!(asked.load(Ordering::Relaxed), 6);
        assert_eq!(run.reads(), 0);
    }
}
