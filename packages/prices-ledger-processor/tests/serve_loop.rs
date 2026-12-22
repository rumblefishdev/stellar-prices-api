//! The loop of `serve` (task 0367) on fakes and paused time: how long it waits,
//! what it cuts, and where it goes on from. The ledgers are synthetic and empty,
//! so these run everywhere; that rows equal the Lambda's is checked against
//! production by hand (0367, 1a).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use prices_ingest_core::{AssetRegistry, Registries};
use prices_ledger_processor::{
    cursor::{Cursor, CursorError},
    galexie_key::ledger_s3_key,
    metrics::{INGESTION_LAG, Metric, SAC_CANDIDATES_UNAVAILABLE, lag_seconds},
    object_fetcher::{FetchError, LakeRun, ObjectFetcher},
    reconcile::Reconciler,
    serve,
    sink::{ColdStart, CountingSink, SinkError},
};
use stellar_xdr::{
    LedgerCloseMeta, LedgerCloseMetaBatch, LedgerCloseMetaV2, Limits, TimePoint, WriteXdr,
};
use tokio::time::{Instant, sleep};

const FIRST: u64 = 70_000_000;
/// In the past, so that the lag is above 0.
const BASE_MINUTE: u64 = 1_700_000_000 / 60 * 60;

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// One empty ledger, encoded as Galexie writes it.
fn ledger(seq: u64, close_time: u64) -> Vec<u8> {
    let mut v2 = LedgerCloseMetaV2::default();
    v2.ledger_header.header.ledger_seq = seq as u32;
    v2.ledger_header.header.scp_value.close_time = TimePoint(close_time);
    let batch = LedgerCloseMetaBatch {
        start_sequence: seq as u32,
        end_sequence: seq as u32,
        ledger_close_metas: vec![LedgerCloseMeta::V2(v2)].try_into().unwrap(),
    };
    zstd::encode_all(&batch.to_xdr(Limits::none()).unwrap()[..], 0).unwrap()
}

/// What the store does when asked for the `n`-th time.
type OnAsk = fn(n: u64) -> Trouble;

enum Trouble {
    None,
    Error,
    Takes(Duration),
}

/// `n` ledgers 20 s apart, so three to a minute, and a log of when each was
/// asked for.
struct Store {
    objects: HashMap<String, Vec<u8>>,
    on_ask: OnAsk,
    asked: Mutex<Vec<(Instant, String)>>,
}

impl Store {
    fn new(n: u64, on_ask: OnAsk) -> Self {
        Self {
            objects: (0..n)
                .map(|i| {
                    let seq = FIRST + i;
                    (ledger_s3_key(seq as i64), ledger(seq, BASE_MINUTE + 20 * i))
                })
                .collect(),
            on_ask,
            asked: Mutex::default(),
        }
    }
}

struct Shared<T>(Arc<T>);

impl ObjectFetcher for Shared<Store> {
    async fn fetch(&self, key: &str) -> Result<Option<Vec<u8>>, FetchError> {
        let n = {
            let mut asked = self.0.asked.lock().unwrap();
            asked.push((Instant::now(), key.into()));
            asked.len() as u64
        };
        match (self.0.on_ask)(n) {
            Trouble::None => {}
            Trouble::Takes(time) => sleep(time).await,
            Trouble::Error => {
                return Err(FetchError::Backend {
                    key: key.into(),
                    detail: "503".into(),
                });
            }
        }
        Ok(self.0.objects.get(key).cloned())
    }
}

impl Cursor for Shared<AtomicU64> {
    async fn read(&self) -> Result<u64, CursorError> {
        Ok(self.0.load(Relaxed))
    }
    async fn write(&self, value: u64) -> Result<(), CursorError> {
        self.0.store(value, Relaxed);
        Ok(())
    }
}

fn cold_start(sac_candidates_loaded: bool) -> ColdStart {
    ColdStart {
        assets: AssetRegistry::from_existing(Vec::new()),
        sac_candidates_loaded,
        pools: Registries::new(),
    }
}

/// Serve from the ledger before [`FIRST`] until `stop_after`. Returns the cursor
/// and when each key was asked for, counted from the start.
async fn serve_for(
    store: Store,
    stop_after: Duration,
    load: impl AsyncFn() -> Result<ColdStart, SinkError>,
    publish: impl AsyncFn(Vec<Metric>),
) -> (u64, Vec<(u64, String)>) {
    let store = Arc::new(store);
    let cursor = Arc::new(AtomicU64::new(FIRST - 1));
    let start = cold_start(false);
    let reconciler = Reconciler::new(
        Shared(store.clone()),
        Shared(cursor.clone()),
        CountingSink::default(),
        start.assets,
        start.pools,
    );
    let started = Instant::now();
    let lake_run = LakeRun::default();
    serve::run(
        &reconciler,
        &lake_run,
        start.sac_candidates_loaded,
        load,
        publish,
        sleep(stop_after),
    )
    .await;
    let asked = store.asked.lock().unwrap();
    let asked = asked
        .iter()
        .map(|(at, key)| ((*at - started).as_secs(), key.clone()))
        .collect();
    (cursor.load(Relaxed), asked)
}

async fn no_load() -> Result<ColdStart, SinkError> {
    panic!("no refresh is due")
}

fn key(i: u64) -> String {
    ledger_s3_key((FIRST + i) as i64)
}

/// Ledgers 0-2 close in one minute, 3-4 in the next, which stays open: the
/// cursor stops at 2. `run_terminal` would have written the open minute and
/// moved to 4.
#[tokio::test(start_paused = true)]
async fn it_drains_whole_minutes_at_once_and_then_waits_with_the_open_one_held() {
    let store = Store::new(5, |_| Trouble::None);
    let (cursor, asked) = serve_for(store, secs(12), no_load, async |_| {}).await;
    assert_eq!(cursor, FIRST + 2);
    let starts: Vec<u64> = asked
        .iter()
        .filter(|(_, k)| *k == key(3))
        .map(|(at, _)| *at)
        .collect();
    // The run that moved, the next one at once, then one every 5 s.
    assert_eq!(starts, [0, 0, 5, 10]);
}

#[tokio::test(start_paused = true)]
async fn waits_grow_with_failures_in_a_row_and_start_again_after_a_success() {
    // Asks 1-5 fail, 6-8 find the first three ledgers, 9 (the fourth) fails.
    let store = Store::new(3, |n| match n {
        1..=5 | 9.. => Trouble::Error,
        _ => Trouble::None,
    });
    let (cursor, asked) = serve_for(store, secs(90), no_load, async |_| {}).await;
    let at: Vec<u64> = asked.iter().map(|(at, _)| *at).collect();
    assert_eq!(at[..5], [0, 5, 15, 35, 55]);
    assert_eq!(
        at[5..9],
        [75; 4],
        "the sixth run reads on until ask 9 fails"
    );
    assert_eq!(cursor, FIRST - 1, "a failed run moves nothing");
}

#[tokio::test(start_paused = true)]
async fn a_success_resets_the_wait() {
    // Fails twice, then finds nothing (a success), then fails again.
    let store = Store::new(0, |n| match n {
        1 | 2 | 4 | 5 => Trouble::Error,
        _ => Trouble::None,
    });
    let (_, asked) = serve_for(store, secs(34), no_load, async |_| {}).await;
    let at: Vec<u64> = asked.iter().map(|(at, _)| *at).collect();
    // 5, 10, then the idle 5, then 5 again and not 20.
    assert_eq!(at, [0, 5, 15, 20, 25]);
}

/// A run cut in the middle is a kill before the cursor write.
#[tokio::test(start_paused = true)]
async fn a_hung_run_is_cut_and_the_next_one_starts_from_the_cursor() {
    let store = Store::new(5, |n| match n {
        3 => Trouble::Takes(secs(3600)),
        _ => Trouble::None,
    });
    let (cursor, asked) = serve_for(store, secs(66), no_load, async |_| {}).await;
    assert_eq!(asked[2], (0, key(2)), "hangs");
    assert_eq!(asked[3], (65, key(0)), "60 s, and the first wait");
    assert_eq!(cursor, FIRST + 2);
}

#[tokio::test(start_paused = true)]
async fn a_stop_lets_the_run_it_lands_in_write_its_cursor() {
    // Each read takes 1 s: the stop at 2 s lands in the first run.
    let store = Store::new(5, |_| Trouble::Takes(secs(1)));
    let (cursor, asked) = serve_for(store, secs(2), no_load, async |_| {}).await;
    assert_eq!(cursor, FIRST + 2);
    assert_eq!(asked.len(), 6, "one run: five files and the miss");
}

#[tokio::test(start_paused = true)]
async fn a_publish_that_never_ends_is_cut() {
    let store = Store::new(0, |_| Trouble::None);
    let (_, asked) = serve_for(store, secs(16), no_load, async |_| {
        std::future::pending().await
    })
    .await;
    let at: Vec<u64> = asked.iter().map(|(at, _)| *at).collect();
    assert_eq!(at, [0, 15], "10 s of publish and the idle wait");
}

/// Started without BE's `is_sac` set: every run says so until a load has it,
/// and a later load without it does not take it away again.
#[tokio::test(start_paused = true)]
async fn the_registries_are_loaded_again_every_two_hours() {
    let store = Store::new(0, |_| Trouble::None);
    let loads = AtomicU64::new(0);
    let started = Instant::now();
    let unavailable = Mutex::new(Vec::new());
    serve_for(
        store,
        secs(7 * 3600),
        async || {
            let hours = started.elapsed().as_secs() / 3600;
            assert_eq!(hours, 2 * (loads.load(Relaxed) + 1));
            match loads.fetch_add(1, Relaxed) {
                0 => Err(SinkError::Write("Code: 210".into())),
                1 => Ok(cold_start(true)),
                _ => Ok(cold_start(false)),
            }
        },
        async |m| {
            if m.iter().any(|m| m.name == SAC_CANDIDATES_UNAVAILABLE) {
                let hours = started.elapsed().as_secs() / 3600;
                unavailable.lock().unwrap().push(hours);
            }
        },
    )
    .await;
    assert_eq!(loads.load(Relaxed), 3);
    let last = unavailable.lock().unwrap().last().copied();
    assert_eq!(last, Some(3), "until the second load, at four hours");
}

/// Each `IngestionLagSeconds` sent: when, and its value.
async fn lags_sent(store: Store, stop_after: Duration) -> Vec<(u64, f64)> {
    let started = Instant::now();
    let sent = Mutex::new(Vec::new());
    serve_for(store, stop_after, no_load, async |m| {
        for m in m.iter().filter(|m| m.name == INGESTION_LAG) {
            assert_eq!(m.values.len(), 1);
            sent.lock()
                .unwrap()
                .push((started.elapsed().as_secs(), m.values[0]));
        }
    })
    .await;
    sent.into_inner().unwrap()
}

/// Every failed run here reads ledger 3 again before it fails. If that moved the
/// lag, it would not grow.
#[tokio::test(start_paused = true)]
async fn the_lag_grows_over_failed_runs() {
    // Asks 1-5 are the first run: ledgers 0-3 and the miss.
    let store = Store::new(4, |n| match n {
        1..=5 => Trouble::None,
        n if n % 2 == 0 => Trouble::None,
        _ => Trouble::Error,
    });
    let sent = lags_sent(store, secs(80)).await;
    // Failed runs end at 0, 5, 15, 35, 55 and 75 s.
    let at: Vec<u64> = sent.iter().map(|(at, _)| *at).collect();
    assert_eq!(at, [0, 35, 75]);

    // Ledger 3, which the run held back, not ledger 2, where the cursor is.
    let first = sent[0].1;
    let newest_read = lag_seconds((BASE_MINUTE + 60) as i64, SystemTime::now());
    assert!((newest_read - first).abs() < 10.0, "{first} {newest_read}");
    let grown: Vec<f64> = sent.iter().map(|(_, lag)| (lag - first).round()).collect();
    assert_eq!(grown, [0.0, 35.0, 75.0]);
}

#[tokio::test(start_paused = true)]
async fn no_lag_is_sent_before_a_run_has_succeeded() {
    let store = Store::new(3, |n| match n {
        1..=5 => Trouble::Error,
        _ => Trouble::None,
    });
    let sent = lags_sent(store, secs(76)).await;
    let at: Vec<u64> = sent.iter().map(|(at, _)| *at).collect();
    assert_eq!(at, [75], "failed at 0, 5, 15, 35 and 55 s");
}

/// A run that finds no file succeeds, but there is no ledger to count from.
#[tokio::test(start_paused = true)]
async fn no_lag_is_sent_while_no_ledger_was_read() {
    let store = Store::new(0, |_| Trouble::None);
    assert_eq!(lags_sent(store, secs(60)).await, []);
}

#[tokio::test(start_paused = true)]
async fn the_lag_is_sent_at_most_every_thirty_seconds() {
    // After the first two, a run every 5 s.
    let store = Store::new(5, |_| Trouble::None);
    let sent = lags_sent(store, secs(64)).await;
    let at: Vec<u64> = sent.iter().map(|(at, _)| *at).collect();
    assert_eq!(at, [0, 30, 60]);
}
