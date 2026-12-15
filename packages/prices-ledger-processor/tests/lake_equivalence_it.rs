//! Task 0365: does the processor emit the same rows from the public lake's
//! ledger files as from the explorer's bucket? Runs the same `Reconciler` over
//! one range twice, from two local copies, with a sink that records every row,
//! and compares the two recordings. Ignored: it needs the files on disk.
//!
//! ```bash
//! LAKE_EQ_A=<our files> LAKE_EQ_B=<lake files> LAKE_EQ_FROM=<first ledger> \
//! LAKE_EQ_COUNT=<ledgers> [LAKE_EQ_OUT=<dir>] cargo test -p prices-ledger-processor \
//!     --test lake_equivalence_it -- --ignored --nocapture
//! ```
//!
//! Each directory holds Galexie keys as derived by `galexie_key` (the lake's
//! `v1.1/stellar/ledgers/pubnet/` prefix stripped).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use prices_ingest_core::{
    AssetRegistry, DecimalsRow, OhlcvCandle, OracleSample, PoolRegistryRow, Registries,
};
use prices_ledger_processor::{
    cursor::{Cursor, StubFileCursor},
    object_fetcher::LocalDiskFetcher,
    reconcile::Reconciler,
    sink::{CandleSink, SinkError},
};
use tempfile::tempdir;

#[derive(Clone, Default)]
struct RecordingSink(Arc<Mutex<Vec<String>>>);

impl RecordingSink {
    fn push(&self, lines: impl Iterator<Item = String>) {
        self.0.lock().unwrap().extend(lines);
    }
}

impl CandleSink for RecordingSink {
    async fn write_candles(&self, candles: &[OhlcvCandle], source: &str) -> Result<(), SinkError> {
        self.push(candles.iter().map(|c| format!("candle {source} {c:?}")));
        Ok(())
    }
    async fn write_oracle(&self, samples: &[OracleSample]) -> Result<(), SinkError> {
        self.push(samples.iter().map(|s| format!("oracle {s:?}")));
        Ok(())
    }
    async fn write_new_assets(&self, registry: &AssetRegistry) -> Result<(), SinkError> {
        self.push(registry.pending_new().map(|a| format!("asset {a:?}")));
        Ok(())
    }
    async fn write_pool_rows(&self, rows: &[PoolRegistryRow]) -> Result<(), SinkError> {
        self.push(rows.iter().map(|r| format!("pool {r:?}")));
        Ok(())
    }
    async fn write_decimals(&self, rows: &[DecimalsRow]) -> Result<(), SinkError> {
        self.push(rows.iter().map(|r| format!("decimals {r:?}")));
        Ok(())
    }
}

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is required"))
}

/// The pool registry the Lambda loads at a cold start, from `LAKE_EQ_POOLS`: a
/// TSV of `prices.pool_registry FINAL` (contract_id, venue, token0, token1,
/// pool_type, wasm_hash). Without it only pools a window's own factory events
/// create are known, and most AMM trades are skipped.
fn pools() -> Registries {
    let mut reg = Registries::new();
    if let Ok(path) = std::env::var("LAKE_EQ_POOLS") {
        let rows: Vec<PoolRegistryRow> = std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                PoolRegistryRow {
                    contract_id: f[0].into(),
                    venue: f[1].into(),
                    token0: f[2].into(),
                    token1: f[3].into(),
                    pool_type: f[4].parse().unwrap(),
                    wasm_hash: f[5].into(),
                }
            })
            .collect();
        reg.load_pool_rows(&rows);
    }
    reg
}

async fn record(dir: &str, from: u64, count: usize) -> (Vec<String>, u64) {
    let tmp = tempdir().unwrap();
    let cursor = StubFileCursor::new(tmp.path().join("cursor.txt"));
    cursor.write(from - 1).await.unwrap();
    let sink = RecordingSink::default();
    let reconciler = Reconciler::new(
        LocalDiskFetcher::new(PathBuf::from(dir)),
        cursor,
        sink.clone(),
        AssetRegistry::from_existing(Vec::new()),
        pools(),
    );
    let stats = reconciler.run_terminal(count).await.unwrap();
    println!(
        "{dir}: cursor {}..{}, persisted {}, rows {}",
        stats.start_cursor, stats.end_cursor, stats.ledgers_persisted, stats.rows_emitted
    );
    let lines = sink.0.lock().unwrap().clone();
    (lines, stats.end_cursor)
}

/// Lines of `a` that `b` lacks, counted as multisets.
fn missing(a: &[String], b: &[String]) -> Vec<String> {
    let mut left: HashMap<&String, i64> = HashMap::new();
    for l in b {
        *left.entry(l).or_default() += 1;
    }
    a.iter()
        .filter(|l| {
            let n = left.entry(l).or_default();
            *n -= 1;
            *n < 0
        })
        .cloned()
        .collect()
}

#[tokio::test]
#[ignore = "requires public network — decimals over Soroban RPC, plus local copies of both ledger sources (LAKE_EQ_*, module docs); never gates a PR"]
async fn lake_files_emit_the_same_rows() {
    let from: u64 = env("LAKE_EQ_FROM").parse().unwrap();
    let count: usize = env("LAKE_EQ_COUNT").parse().unwrap();
    let (a, end_a) = record(&env("LAKE_EQ_A"), from, count).await;
    let (b, end_b) = record(&env("LAKE_EQ_B"), from, count).await;

    if let Ok(out) = std::env::var("LAKE_EQ_OUT") {
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(format!("{out}/a.txt"), a.join("\n")).unwrap();
        std::fs::write(format!("{out}/b.txt"), b.join("\n")).unwrap();
    }

    let only_a = missing(&a, &b);
    let only_b = missing(&b, &a);
    let mut kinds: HashMap<&str, usize> = HashMap::new();
    for l in &a {
        *kinds.entry(l.split(' ').next().unwrap()).or_default() += 1;
    }
    println!(
        "lines a={} b={} kinds={kinds:?} only_a={} only_b={} same_order={}",
        a.len(),
        b.len(),
        only_a.len(),
        only_b.len(),
        a == b
    );
    for l in only_a.iter().take(5) {
        println!("only in a: {l}");
    }
    for l in only_b.iter().take(5) {
        println!("only in b: {l}");
    }
    assert_eq!(end_a, from + count as u64 - 1, "a stopped early");
    assert_eq!(end_b, end_a, "b stopped elsewhere");
    assert!(
        only_a.is_empty() && only_b.is_empty(),
        "the recordings differ"
    );
}
