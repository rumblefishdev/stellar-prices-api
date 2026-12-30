//! Live-ClickHouse integration tests for the production enrichment pass
//! (`ch_enrich`). Gated `#[ignore]` — they need a reachable ClickHouse:
//!
//!   tools/scripts/ignored-tests.sh   # all of them: CI runs exactly this on every Rust PR
//!   cargo test -p enrichment-worker --test ch_enrich_it -- --ignored --test-threads=1
//!
//! Each test owns an isolated scratch database (real schema applied from
//! `prices-clickhouse::INIT_SQL`, rewritten onto the scratch name) and drops it
//! at the end, so they never touch `prices` and can run in parallel.

use clickhouse::Client;
use enrichment_worker::ch_enrich::{
    ChEnrichConfig, ChEnrichError, ChEnrichmentPass, PreUsdcXlmRate, UsdResetSpec,
};
use enrichment_worker::repair::{
    CoarseRepairConfig, CoarseRepairDriver, CoarseSweepConfig, MonthRepair, run_coarse_sweep,
};
use prices_clickhouse::asset_id::fixture::{AssetFixture, assets_insert, fetch_ids};
use prices_clickhouse::{
    PRE_USDC_END_S, USDC_ISSUER, USDC_ORACLE_EPOCH_S, USDT_ISSUER, XLM_RATE_SOURCE,
};
use std::fmt::Display;

// The fixture assets. Each displays as its id, derived from its identity
// (`asset_id::fixture`), so a candle written `({FOO}, {USDC}, …)` always agrees
// with the `assets` row a test seeds for it.
const XLM: AssetFixture = AssetFixture::new("XLM", "classic", "", "");
const USDC: AssetFixture = AssetFixture::new("USDC", "classic", USDC_ISSUER, "");
const USDT: AssetFixture = AssetFixture::new("USDT", "classic", USDT_ISSUER, "");
const FOO: AssetFixture = AssetFixture::new("FOO", "classic", "GFOO", "");
const EXO: AssetFixture = AssetFixture::new("EXO", "classic", "GEXO", "");

/// The fixture ids as numbers, for the Rust values that carry one
/// (`UsdResetSpec`, error variants). Read back from the server.
struct Ids {
    xlm: u64,
    usdc: u64,
    usdt: u64,
    foo: u64,
}

impl Ids {
    async fn fetch(client: &Client) -> Self {
        let [xlm, usdc, usdt, foo_id] = fetch_ids(client, &[XLM, USDC, USDT, FOO]).await;
        Self {
            xlm,
            usdc,
            usdt,
            foo: foo_id,
        }
    }
}

fn ch_url() -> String {
    std::env::var("CLICKHOUSE_URL").unwrap_or_else(|_| "http://localhost:8123".to_string())
}

/// Create a fresh scratch database with the full `prices` schema applied under
/// the scratch name (the schema SQL is `prices.*`-qualified; rewrite the prefix
/// and the `CREATE DATABASE` target).
async fn setup_scratch(db: &str) -> Client {
    let client = Client::default().with_url(ch_url());
    client
        .query(&format!("DROP DATABASE IF EXISTS {db}"))
        .execute()
        .await
        .unwrap();
    client
        .query(&format!("CREATE DATABASE {db}"))
        .execute()
        .await
        .unwrap();
    let schema = prices_clickhouse::INIT_SQL
        .replace("prices.", &format!("{db}."))
        .replace("IF NOT EXISTS prices", &format!("IF NOT EXISTS {db}"));
    prices_clickhouse::apply_sql(&client, &schema)
        .await
        .unwrap();
    client
}

async fn close_usd(
    client: &Client,
    db: &str,
    asset: impl Display,
    quote: impl Display,
    ts: u32,
) -> f64 {
    client
        .query(&format!(
            "SELECT toFloat64(close_usd) FROM {db}.price_ohlcv_1m FINAL \
             WHERE asset_id = {asset} AND quote_asset_id = {quote} AND timestamp = ?"
        ))
        .bind(ts)
        .fetch_one::<f64>()
        .await
        .unwrap()
}

/// Read a scalar `Float64` expression from the FOO/USDC bucket of the coarse
/// `price_ohlcv_1h` table (task 0114 repair-target). `FINAL` collapses the RMT so
/// the value returned is the version-winning row.
async fn coarse_1h_f64(client: &Client, db: &str, col_expr: &str, ts: u32) -> f64 {
    client
        .query(&format!(
            "SELECT toFloat64({col_expr}) FROM {db}.price_ohlcv_1h FINAL \
             WHERE asset_id = {FOO} AND quote_asset_id = {USDC} AND timestamp = ?"
        ))
        .bind(ts)
        .fetch_one::<f64>()
        .await
        .unwrap()
}

/// Read a scalar `UInt64` expression from the same coarse bucket (used for
/// `version` and `trade_count`).
async fn coarse_1h_u64(client: &Client, db: &str, col_expr: &str, ts: u32) -> u64 {
    client
        .query(&format!(
            "SELECT toUInt64({col_expr}) FROM {db}.price_ohlcv_1h FINAL \
             WHERE asset_id = {FOO} AND quote_asset_id = {USDC} AND timestamp = ?"
        ))
        .bind(ts)
        .fetch_one::<u64>()
        .await
        .unwrap()
}

/// `close_usd` of an arbitrary `price_ohlcv_1h` bucket (asset/quote/ts), for the
/// coarse-repair driver test which spans multiple pairs and months.
async fn coarse_1h_close_usd_of(
    client: &Client,
    db: &str,
    asset: impl Display,
    quote: impl Display,
    ts: u32,
) -> f64 {
    client
        .query(&format!(
            "SELECT toFloat64(close_usd) FROM {db}.price_ohlcv_1h FINAL \
             WHERE asset_id = {asset} AND quote_asset_id = {quote} AND timestamp = ?"
        ))
        .bind(ts)
        .fetch_one::<f64>()
        .await
        .unwrap()
}

fn cfg(db: &str) -> ChEnrichConfig {
    ChEnrichConfig {
        url: ch_url(),
        database: db.to_string(),
        table: "price_ohlcv_1m".to_string(),
        oracle_name: "reflector".to_string(),
        window_s: 300,
        pivot_window_s: 86_400,
        // Wide (10y) so the recency bound never excludes fixture candles: the
        // existing assertions are on the *total* volume-zero backlog. The
        // recency split itself is exercised by `recency_bounded_backlog_*`.
        recent_window_s: 315_360_000,
        batch_size: 1000,
        max_batches: 10,
        one_shot: false,
        time_window: None,
        usd_reset: None,
        pre_usdc_xlm_rate: None,
    }
}

const ASSETS: [AssetFixture; 4] = [XLM, USDC, FOO, EXO];

// (asset, quote): recent FOO/USDC (oracle-covered), deep FOO/USDC (peg),
// deep XLM/USDC pivot source, deep FOO/XLM (pivot), deep FOO/EXO (no reference).
fn candles(db: &str) -> String {
    format!(
        "INSERT INTO {db}.price_ohlcv_1m \
     (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
      volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) VALUES \
     (1700000000,{FOO}, {USDC}, 'sdex',    5,5,5,5,             1,  5, 0,0, 5,       1,1), \
     (1600000000,{FOO}, {USDC}, 'sdex',    4,4,4,4,             1,  4, 0,0, 4,       1,1), \
     (1600000000, {XLM}, {USDC}, 'sdex',    0.30,0.30,0.30,0.30, 1000,300,0,0,0.30,  1,1), \
     (1600000000,{FOO}, {XLM}, 'phoenix', 13.3333,13.3333,13.3333,13.3333, 3,40,0,0,13.3333,1,1), \
     (1600000000,{FOO}, {EXO}, 'sdex',    9,9,9,9,             1,  9, 0,0, 9,       1,1)"
    )
}

#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn enrich_fills_close_usd_across_oracle_peg_and_pivot_tiers() {
    let db = "it_enrich_tiers";
    let client = setup_scratch(db).await;

    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();
    // Recent oracle USDC price (≠ $1, so the oracle tier is distinguishable from peg).
    client
        .query(&format!(
            "INSERT INTO {db}.oracle_prices (timestamp, asset_id, oracle_name, price_usd, raw_data) \
             VALUES (1700000000, {USDC}, 'reflector', 1.0012, '{{}}')"
        ))
        .execute()
        .await
        .unwrap();
    client.query(&candles(db)).execute().await.unwrap();
    // Task 0228: the pivot now scales by the measured USDC/USD rate, so a pivot
    // leg with no rate in window is left unpriced. The rate here is deliberately
    // EXACTLY 1.0 — the tier composition this test is named for stays legible
    // (4.0 is still 4.0 at every tier), and the scaling itself is proven by
    // `a_pivot_leg_is_scaled_by_the_measured_usdc_rate_on_the_depeg_day`.
    seed_external_rate(&client, db, DEEP_DAY_START, 1.0).await;

    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();

    let (recent, deep) = (1_700_000_000u32, 1_600_000_000u32);
    let approx = |a: f64, b: f64| (a - b).abs() < 1e-4;
    // Oracle tier wins on the recent candle: 5 × 1.0012 = 5.006 (not the $1 peg).
    assert!(
        approx(close_usd(&client, db, FOO, USDC, recent).await, 5.006),
        "oracle tier"
    );
    // Deep FOO/USDC: peg ($1) → close = 4.0.
    assert!(
        approx(close_usd(&client, db, FOO, USDC, deep).await, 4.0),
        "stablecoin peg"
    );
    // Deep XLM/USDC pivot source: peg ($1) → 0.30.
    assert!(
        approx(close_usd(&client, db, XLM, USDC, deep).await, 0.30),
        "xlm/usdc peg"
    );
    // Deep FOO/XLM pivot: 13.3333 × xlm_usd(0.30) = 4.0.
    assert!(
        approx(close_usd(&client, db, FOO, XLM, deep).await, 4.0),
        "pivot"
    );
    // Deep FOO/EXO: no USD reference → stays 0.
    assert!(
        approx(close_usd(&client, db, FOO, EXO, deep).await, 0.0),
        "no reference"
    );

    // Idempotent: a second pass leaves the values unchanged.
    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();
    assert!(
        approx(close_usd(&client, db, FOO, USDC, recent).await, 5.006),
        "idempotent oracle"
    );
    assert!(
        approx(close_usd(&client, db, FOO, XLM, deep).await, 4.0),
        "idempotent pivot"
    );

    // Task 0083: the XLM/USDC reference is now computed inline as an ASOF-join
    // subquery — no `CREATE TABLE` at all — so no `*_xlmusd_ref_*` table is ever
    // created (previously a run-scoped table dropped on completion, review #10).
    let leftover: u64 = client
        .query(&format!(
            "SELECT count() FROM system.tables WHERE database = '{db}' AND name LIKE '%xlmusd_ref%'"
        ))
        .fetch_one::<u64>()
        .await
        .unwrap();
    assert_eq!(
        leftover, 0,
        "no pivot reference table should ever be created (inline subquery)"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// Regression for the Tier-2 premature-peg bug: when the oracle tier exhausts its
/// batch budget while still making progress, the rows it did NOT reach must be
/// deferred to the next run's oracle tier — never pegged to a flat $1, which
/// would clobber the depeg-aware oracle price they are still entitled to.
///
/// Two oracle-covered USDC candles + a budget of one row per pass (`batch_size`
/// = `max_batches` = 1): pass 1 enriches only the earlier candle and leaves the
/// oracle tier un-drained, so the later candle must stay `close_usd = 0` (NOT
/// the $1 peg). Pass 2's oracle tier then drains and gives it the oracle value.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn oracle_budget_exhaustion_defers_instead_of_pegging() {
    let db = "it_enrich_undrained";
    let client = setup_scratch(db).await;

    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();
    // One oracle USDC price ≠ $1, in-window for both candles below (window_s=300,
    // both candles are within 300s of this timestamp). Depeg value so the oracle
    // result (× price) is distinguishable from the flat $1 peg.
    client
        .query(&format!(
            "INSERT INTO {db}.oracle_prices (timestamp, asset_id, oracle_name, price_usd, raw_data) \
             VALUES (1700000000, {USDC}, 'reflector', 1.0012, '{{}}')"
        ))
        .execute()
        .await
        .unwrap();
    // Two FOO/USDC candles, both oracle-eligible. enrich_batch orders by timestamp
    // ASC, so a 1-row batch reaches the earlier (1700000000) first.
    let (early, late) = (1_700_000_000u32, 1_700_000_300u32);
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) VALUES \
             ({early},{FOO}, {USDC}, 'sdex', 5,5,5,5,    1, 5,0,0, 5,1,1), \
             ({late}, {FOO}, {USDC}, 'sdex', 10,10,10,10, 1,10,0,0,10,1,1)"
        ))
        .execute()
        .await
        .unwrap();

    // Pass 1 with a one-row budget: oracle tier makes progress (early candle) but
    // does not drain → peg-pivot tier deferred.
    let mut budget1 = cfg(db);
    budget1.batch_size = 1;
    budget1.max_batches = 1;
    let pass1 = ChEnrichmentPass::new(budget1).run().await.unwrap();

    // The oracle tier exhausted its 1-batch budget while still making progress
    // (not drained), so the unreached late candle must NOT be reported as an
    // oracle miss — `oracle_misses` is 0, not the un-processed remainder (1).
    // (Regression guard for the EnrichmentOracleMiss over-count.)
    assert_eq!(
        pass1.oracle_misses, 0,
        "budget-exhausted (un-drained) oracle tier reports 0 confirmed misses"
    );

    let approx = |a: f64, b: f64| (a - b).abs() < 1e-4;
    // Early candle: oracle applied (5 × 1.0012 = 5.006).
    assert!(
        approx(close_usd(&client, db, FOO, USDC, early).await, 5.006),
        "early candle oracle-enriched"
    );
    // Late candle: NOT reached by the budget-limited oracle tier, and NOT pegged
    // (the bug would have written 10 × $1 = 10.0). Deferred → still 0.
    assert!(
        approx(close_usd(&client, db, FOO, USDC, late).await, 0.0),
        "late candle deferred, not pegged to $1"
    );

    // Pass 2: the oracle tier now drains the late candle and gives it the oracle
    // value (10 × 1.0012 = 10.012), NOT the $1 peg (10.0) — confirming the defer
    // preserved its depeg-aware entitlement rather than losing it.
    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();
    assert!(
        approx(close_usd(&client, db, FOO, USDC, late).await, 10.012),
        "late candle oracle-enriched on the next pass (not the $1 peg)"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// Snapshot-watermark bound (review #5): a pass only enriches candidates with
/// `timestamp <= watermark`, so a candle the live writer inserts after the
/// snapshot is taken (newer timestamp) is deferred to the next run rather than
/// being counted — which would otherwise inflate the candidate count and falsely
/// trip the no-progress break. `run_through` pins the boundary so a single-
/// threaded test can stand in for the concurrent insert.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn watermark_defers_candles_newer_than_the_snapshot() {
    let db = "it_enrich_watermark";
    let client = setup_scratch(db).await;

    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();
    // Two FOO/USDC candles enrichable via the $1 peg (no oracle row needed). The
    // 'old' one is at/below the pinned watermark; the 'new' one is above it,
    // standing in for a candle inserted by the live processor mid-pass.
    let (old, new) = (1_700_000_000u32, 1_700_000_600u32);
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) VALUES \
             ({old},{FOO}, {USDC}, 'sdex', 5,5,5,5, 1, 5,0,0, 5,1,1), \
             ({new},{FOO}, {USDC}, 'sdex', 8,8,8,8, 1, 8,0,0, 8,1,1)"
        ))
        .execute()
        .await
        .unwrap();

    let approx = |a: f64, b: f64| (a - b).abs() < 1e-4;

    // Pin the watermark at `old`: only that candle is in this pass's population.
    let stats = ChEnrichmentPass::new(cfg(db))
        .run_through(old)
        .await
        .unwrap();
    assert_eq!(
        stats.candidates_before, 1,
        "newer candle excluded from the snapshot"
    );
    assert!(
        approx(close_usd(&client, db, FOO, USDC, old).await, 5.0),
        "old candle pegged"
    );
    // The newer candle was above the watermark cutoff → untouched this pass.
    assert!(
        approx(close_usd(&client, db, FOO, USDC, new).await, 0.0),
        "newer candle deferred, not enriched"
    );

    // A normal run (watermark = max(timestamp) = new) now picks it up.
    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();
    assert!(
        approx(close_usd(&client, db, FOO, USDC, new).await, 8.0),
        "newer candle enriched on the next run"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// One-shot mode (`max_batches = 0`): a single run drains the entire backlog to
/// completion, instead of the bounded `MAX_BATCHES × BATCH_SIZE` rows the hourly
/// cron caps at (spec §4). Seeds five peg-enrichable candles and runs with a
/// one-row batch + unbounded budget — all five must be enriched in the one pass,
/// with the new `ChPassStats` fields populated (oracle_misses = 5 handed to the
/// peg tier, rows_enriched = 5, candidates_after = 0, duration_ms > 0).
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn one_shot_drains_full_backlog() {
    let db = "it_enrich_oneshot";
    let client = setup_scratch(db).await;
    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();

    // Five FOO/USDC candles, all peg-enrichable ($1), distinct timestamps and
    // closes (close=i+2 → close_usd=i+2 under the peg).
    let values: Vec<String> = (0..5u32)
        .map(|i| {
            let (ts, c) = (1_600_000_000 + i * 60, i + 2);
            format!("({ts},{FOO}, {USDC}, 'sdex', {c},{c},{c},{c}, 1,{c},0,0,{c},1,1)")
        })
        .collect();
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) \
             VALUES {}",
            values.join(", ")
        ))
        .execute()
        .await
        .unwrap();

    // One-row batch + explicit one-shot flag: drain all five at once regardless
    // of max_batches (left at the cfg default, proving one_shot overrides it).
    let mut oneshot = cfg(db);
    oneshot.batch_size = 1;
    oneshot.one_shot = true;
    let stats = ChEnrichmentPass::new(oneshot).run().await.unwrap();

    assert_eq!(stats.candidates_before, 5);
    assert_eq!(stats.rows_enriched, 5, "one-shot drained the full backlog");
    assert_eq!(stats.candidates_after, 0, "no candidate left at zero");
    assert_eq!(
        stats.oracle_misses, 5,
        "no oracle rows → all five handed to the peg tier"
    );

    let approx = |a: f64, b: f64| (a - b).abs() < 1e-4;
    for i in 0..5u32 {
        let (ts, c) = (1_600_000_000 + i * 60, (i + 2) as f64);
        assert!(
            approx(close_usd(&client, db, FOO, USDC, ts).await, c),
            "candle {i} pegged to close_usd"
        );
    }

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// Recency-bounded backlog (task 0026 finding #5): the permanent exotic-quote
/// floor — pairs with no oracle/peg reference that never enrich — is deep in
/// history, so a recency-windowed count excludes it while still catching a
/// *fresh* stuck candle. This is the series the stall alarm gates on, so an idle
/// env (no new candles) reports zero instead of latching on the floor.
///
/// Fixture: an exotic FOO/EXO pair with no USDC/USDT/XLM reference and no oracle
/// price, so neither candle enriches. One candle sits deep in history, one at
/// `now()`. With a 1-hour recency window the full backlog is 2 but the recency-
/// bounded count is just the fresh candle (1).
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn recency_bounded_backlog_excludes_deep_history_floor() {
    let db = "it_enrich_recency";
    let client = setup_scratch(db).await;

    // Only exotic assets: no USDC/USDT/XLM reference exists, so the peg-pivot
    // tier finds nothing and FOO/EXO is the permanent, never-draining floor.
    client
        .query(&assets_insert(db, &[FOO, EXO]))
        .execute()
        .await
        .unwrap();

    // Two zero-USD FOO/EXO candles: one deep in history, one at `now()`.
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) VALUES \
             (1600000000,        {FOO}, {EXO}, 'sdex', 9,9,9,9, 1,9,0,0, 9,1,1), \
             (toUnixTimestamp(now()),{FOO}, {EXO}, 'sdex', 9,9,9,9, 1,9,0,0, 9,1,1)"
        ))
        .execute()
        .await
        .unwrap();

    // 1-hour recency window: the deep-history candle is far outside it.
    let mut recency = cfg(db);
    recency.recent_window_s = 3_600;
    let stats = ChEnrichmentPass::new(recency).run().await.unwrap();

    // Nothing enriches — no reference of any kind for the exotic quote …
    assert_eq!(stats.rows_enriched, 0, "exotic floor never enriches");
    // … so the full volume-zero backlog is both candles …
    assert_eq!(
        stats.rows_remaining_at_volume_zero, 2,
        "full backlog counts the whole floor"
    );
    // … but only the `now()` candle falls inside the recency window: the alarm's
    // series excludes the permanent deep-history floor (finding #5), so an idle
    // env with only deep floor would read 0 here and never trip the stall alarm.
    assert_eq!(
        stats.rows_remaining_recent, 1,
        "recency-bounded count excludes the deep-history floor"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// Version-arithmetic safety for the coarse-table repair (task 0114).
///
/// The repair retargets the enrichment INSERT at a coarse table (`price_ohlcv_1h`)
/// whose `version` is a *sum* of source versions (`rollups.sql:24-37`), so a
/// repair row must outrank a potentially large existing value — not a naive `+1`
/// from a fresh row. Every write statement projects `p.version + 1 AS version`
/// reading `FROM {tbl} AS p FINAL` (`ch_enrich.rs:380`/`:696`/`:729`), i.e. it
/// derives the new version from the existing (post-collapse) row, so V → V+1 wins
/// even when V is large.
///
/// This is the AC that "fails silently": a constant/fresh version would LOSE the
/// RMT race to the seeded sum, leaving the zero in place — a repair that appears
/// to run yet changes nothing. The test seeds a large summed version and pins the
/// win. It also asserts the repair is ADDITIVE and non-destructive (OHLC/volume
/// carried through verbatim; two physical rows coexist pre-merge — no in-place
/// DELETE/UPDATE), which is the sole-copy safety property: the 1m source for the
/// affected historical span is gone, so the coarse table cannot be rebuilt.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn coarse_repair_row_outranks_large_summed_version() {
    let db = "it_enrich_coarse_version";
    let client = setup_scratch(db).await;

    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();

    // One coarse FOO/USDC `price_ohlcv_1h` bucket, zero USD, carrying a LARGE
    // version that stands in for a rolled-up `sum(version)`. Distinct OHLC values
    // (7/9/6/8) and volume (base 5, quote 40, trade_count 3) so the pass-through
    // assertion is meaningful. A fresh-row `+1` (=2) would lose to 5000; only
    // `existing + 1` (=5001) wins the ReplacingMergeTree merge.
    let ts = 1_600_000_000u32;
    let seeded_version = 5000u64;
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1h \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) VALUES \
             ({ts},{FOO}, {USDC}, 'sdex', 7,9,6,8, 5,40,0,0, 8, 3, {seeded_version})"
        ))
        .execute()
        .await
        .unwrap();

    // Enrichment retargeted at the coarse table (the whole point of the repair):
    // FOO/USDC hits the stablecoin-direct (peg) tier — no oracle row seeded.
    let mut coarse = cfg(db);
    coarse.table = "price_ohlcv_1h".to_string();
    ChEnrichmentPass::new(coarse).run().await.unwrap();

    let approx = |a: f64, b: f64| (a - b).abs() < 1e-4;

    // 1) The zero was repaired: peg ($1) → close_usd = close = 8.0,
    //    volume_quote_usd = volume_quote = 40.0. If the repair row had LOST the
    //    version race, FINAL would still return the seeded zeros — this is the
    //    core silent-failure assertion.
    assert!(
        approx(coarse_1h_f64(&client, db, "close_usd", ts).await, 8.0),
        "coarse close_usd repaired via peg"
    );
    assert!(
        approx(
            coarse_1h_f64(&client, db, "volume_quote_usd", ts).await,
            40.0
        ),
        "coarse volume_quote_usd repaired via peg"
    );

    // 2) The winning row's version strictly increased and derives from the
    //    existing summed value: 5000 → 5001. NOT a constant/fresh version.
    assert_eq!(
        coarse_1h_u64(&client, db, "version", ts).await,
        seeded_version + 1,
        "repair version = existing sum + 1 (derives from the existing row)"
    );

    // 3) Non-USD columns carried through verbatim — additive enrichment, NOT a
    //    re-aggregation. Any drift here would mean the repair rewrote price/volume
    //    data it was only meant to leave alone.
    assert!(
        approx(coarse_1h_f64(&client, db, "open", ts).await, 7.0),
        "open kept"
    );
    assert!(
        approx(coarse_1h_f64(&client, db, "high", ts).await, 9.0),
        "high kept"
    );
    assert!(
        approx(coarse_1h_f64(&client, db, "low", ts).await, 6.0),
        "low kept"
    );
    assert!(
        approx(coarse_1h_f64(&client, db, "close", ts).await, 8.0),
        "close kept"
    );
    assert!(
        approx(coarse_1h_f64(&client, db, "volume_base", ts).await, 5.0),
        "volume_base kept"
    );
    assert!(
        approx(coarse_1h_f64(&client, db, "volume_quote", ts).await, 40.0),
        "volume_quote kept"
    );
    assert_eq!(
        coarse_1h_u64(&client, db, "trade_count", ts).await,
        3,
        "trade_count kept"
    );

    // 4) ADDITIVE, not in-place: two physical rows exist pre-merge (the seeded
    //    zero at v5000 and the repair at v5001) — the enrichment issued no
    //    DELETE/UPDATE, only an INSERT. Sole-copy safety: nothing is destroyed at
    //    write time, so a bad run can be reverted from the pre-merge state.
    let physical: u64 = client
        .query(&format!(
            "SELECT count() FROM {db}.price_ohlcv_1h \
             WHERE asset_id = {FOO} AND quote_asset_id = {USDC} AND timestamp = ?"
        ))
        .bind(ts)
        .fetch_one::<u64>()
        .await
        .unwrap();
    assert_eq!(physical, 2, "append-only: seed + repair coexist pre-merge");

    // 5) Idempotent: the FINAL row is now fully enriched (volume_quote_usd>0 AND
    //    close_usd>0), so a second pass admits no candidate and writes nothing —
    //    version stays 5001. Re-running the repair is safe.
    let mut coarse2 = cfg(db);
    coarse2.table = "price_ohlcv_1h".to_string();
    ChEnrichmentPass::new(coarse2).run().await.unwrap();
    assert_eq!(
        coarse_1h_u64(&client, db, "version", ts).await,
        seeded_version + 1,
        "idempotent: no re-write on an already-enriched coarse row"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// The coarse-repair driver (task 0114): enumerate months-with-zeros in a span,
/// snapshot + partition-bounded-repair each, and report per-month before/after.
///
/// Fixture — all in `price_ohlcv_1h`, each a zero-USD FOO/USDC (peg-enrichable)
/// bucket except one exotic FOO/EXO with no reference, seeded at a large
/// `version` so the repair also has to win the RMT race:
///   - 2025-02 FOO/USDC (in span)      → repaired to close_usd = 8
///   - 2025-02 FOO/EXO  (in span)      → no reference → stays 0 (the floor)
///   - 2025-05 FOO/USDC (in span)      → repaired to close_usd = 11
///   - 2024-01 FOO/USDC (OUT of span)  → untouched → stays 0
///
/// Asserts: only the two in-span USDC buckets are repaired; the exotic row and
/// the out-of-span row stay zero (span + reference bounding both hold); and the
/// summary reports the correct per-month before/after (exotic floor surfaces as
/// `zeros_after = 1`, not a failure).
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn coarse_repair_driver_bounds_span_and_reports_per_month() {
    let db = "it_coarse_repair_driver";
    let client = setup_scratch(db).await;

    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();

    // Month anchors (unix seconds, 15th 00:00 UTC): 2025-02, 2025-05, 2024-01.
    let (feb2025, may2025, jan2024) = (1_739_577_600u32, 1_747_267_200u32, 1_705_276_800u32);
    let v = 5000u64; // large seeded version — repair must outrank it
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1h \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) VALUES \
             ({feb2025},{FOO}, {USDC}, 'sdex', 8,8,8,8,     1,40,0,0, 8,1,{v}), \
             ({feb2025},{FOO}, {EXO}, 'sdex', 9,9,9,9,     1,40,0,0, 9,1,{v}), \
             ({may2025},{FOO}, {USDC}, 'sdex', 11,11,11,11, 1,40,0,0,11,1,{v}), \
             ({jan2024},{FOO}, {USDC}, 'sdex', 5,5,5,5,     1,40,0,0, 5,1,{v})"
        ))
        .execute()
        .await
        .unwrap();

    // Repair the span [2025-02, 2025-05], snapshotting each partition first.
    let mut enrich = cfg(db);
    enrich.table = "price_ohlcv_1h".to_string();
    let driver = CoarseRepairDriver::with_client(
        client.clone(),
        CoarseRepairConfig {
            enrich,
            start_month: 202_502,
            end_month: 202_505,
            snapshot: true,
            dry_run: false,
            one_shot: true,
            deadline: None,
        },
    );
    let summary = driver.run().await.unwrap();

    let approx = |a: f64, b: f64| (a - b).abs() < 1e-4;

    // In-span USDC buckets repaired via the peg tier …
    assert!(
        approx(
            coarse_1h_close_usd_of(&client, db, FOO, USDC, feb2025).await,
            8.0
        ),
        "2025-02 FOO/USDC repaired"
    );
    assert!(
        approx(
            coarse_1h_close_usd_of(&client, db, FOO, USDC, may2025).await,
            11.0
        ),
        "2025-05 FOO/USDC repaired"
    );
    // … the exotic in-span pair has no reference → stays the no_reference floor …
    assert!(
        approx(
            coarse_1h_close_usd_of(&client, db, FOO, EXO, feb2025).await,
            0.0
        ),
        "2025-02 FOO/EXO has no USD path — stays 0"
    );
    // … and the out-of-span month is never touched (span bound holds).
    assert!(
        approx(
            coarse_1h_close_usd_of(&client, db, FOO, USDC, jan2024).await,
            0.0
        ),
        "2024-01 is outside [202502,202505] — untouched"
    );

    // Summary: two months with zeros, in order; per-month before/after correct.
    assert_eq!(
        summary.months.len(),
        2,
        "only the two in-span months had zeros"
    );
    let feb = &summary.months[0];
    assert_eq!(feb.month, 202_502);
    assert_eq!(feb.zeros_before, 2, "2025-02 had USDC + EXO zeros");
    assert_eq!(feb.zeros_after, 1, "EXO remains — the no_reference floor");
    assert_eq!(feb.rows_enriched, 1);
    assert!(feb.snapshot_name.is_some(), "partition was frozen");
    let may = &summary.months[1];
    assert_eq!(may.month, 202_505);
    assert_eq!(may.zeros_before, 1);
    assert_eq!(may.zeros_after, 0);
    assert_eq!(may.rows_enriched, 1);
    assert_eq!(summary.total_enriched(), 2);
    assert_eq!(
        summary.total_remaining(),
        1,
        "one exotic floor row across the span"
    );

    // Clean up the server-global FREEZE snapshots this test created.
    for m in &summary.months {
        if let Some(name) = &m.snapshot_name {
            let _ = client
                .query(&format!("SYSTEM UNFREEZE WITH NAME '{name}'"))
                .execute()
                .await;
        }
    }
    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// The recurring coarse sweep folded into the hourly enrichment Lambda (task
/// 0114). Exercises the three properties the handler relies on:
///
///   1. **Trailing window from `now()`** — the sweep computes `[prev-month,
///      this-month]` (lookback 2) off the CH server clock, so an in-window bucket
///      is enriched while a 6-months-ago bucket (out of window) is left at zero,
///      proving partition-bounding (task 0111) without a fixed month argument.
///   2. **Multi-table** — it sweeps every configured coarse table.
///   3. **Non-coarse tables are refused** — `price_ohlcv_1m` (the live base) is
///      recorded under `skipped_tables` (NOT `failed_tables`, which is the alarm
///      series) and never touched.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn coarse_sweep_bounds_trailing_window_and_refuses_the_1m_base() {
    let db = "it_coarse_sweep";
    let client = setup_scratch(db).await;

    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();

    // Peg-enrichable FOO/USDC buckets. For each coarse table: one in the current
    // month, one in the previous month (both inside a lookback-2 window), and one
    // six months back (outside it). The 1m base gets one current-month zero row
    // to prove the sweep refuses it. All timestamps are computed from now() so the
    // window match is clock-relative, not hard-coded.
    for tbl in ["price_ohlcv_1h", "price_ohlcv_4h", "price_ohlcv_1m"] {
        let rows = if tbl == "price_ohlcv_1m" {
            format!(
                "(toUnixTimestamp(toStartOfMonth(now())), {FOO}, {USDC}, 'sdex', 8,8,8,8, 1,40,0,0,8,1,1)"
            )
        } else {
            format!(
                "(toUnixTimestamp(toStartOfMonth(now())),                    {FOO}, {USDC}, 'sdex', 8,8,8,8, 1,40,0,0,8,1,1), \
                 (toUnixTimestamp(toStartOfMonth(now() - INTERVAL 1 MONTH)), {FOO}, {USDC}, 'sdex', 8,8,8,8, 1,40,0,0,8,1,1), \
                 (toUnixTimestamp(now() - INTERVAL 6 MONTH),                 {FOO}, {USDC}, 'sdex', 5,5,5,5, 1,40,0,0,5,1,1)"
            )
        };
        client
            .query(&format!(
                "INSERT INTO {db}.{tbl} \
                 (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
                  volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) \
                 VALUES {rows}"
            ))
            .execute()
            .await
            .unwrap();
    }

    // Expected trailing window, straight from the same clock the sweep reads.
    let start_expected: u32 = client
        .query("SELECT toYYYYMM(now() - INTERVAL 1 MONTH)")
        .fetch_one::<u32>()
        .await
        .unwrap();
    let end_expected: u32 = client
        .query("SELECT toYYYYMM(now())")
        .fetch_one::<u32>()
        .await
        .unwrap();

    let sweep_cfg = CoarseSweepConfig {
        base: cfg(db),
        // 1m is deliberately included to prove it is refused, not swept.
        tables: vec![
            "price_ohlcv_1h".to_string(),
            "price_ohlcv_4h".to_string(),
            "price_ohlcv_1m".to_string(),
        ],
        lookback_months: 2,
        max_batches: 10,
    };
    // No wall-clock limit for this test — exercise the full window.
    let sum = run_coarse_sweep(&client, &sweep_cfg, None).await.unwrap();

    // Window resolved from now() …
    assert_eq!(sum.start_month, start_expected);
    assert_eq!(sum.end_month, end_expected);
    // … two coarse tables swept, the 1m base refused.
    assert_eq!(sum.tables.len(), 2, "1h and 4h swept");
    // The refusal lands on `skipped_tables` (benign config), NOT `failed_tables`
    // (the dead-sweep alarm series) — a mis-config must never trip the alarm.
    assert!(sum.failed_tables.is_empty(), "no runtime failures");
    assert_eq!(
        sum.skipped_tables,
        vec!["price_ohlcv_1m".to_string()],
        "the live 1m base is refused (skipped), never swept"
    );
    // Two in-window rows per table enriched; the out-of-window rows aren't even
    // enumerated, so nothing is left "remaining" in the swept months.
    assert_eq!(
        sum.total_enriched(),
        4,
        "2 in-window rows × 2 coarse tables"
    );
    assert_eq!(sum.total_remaining(), 0);

    // Partition-bounding held: each coarse table keeps exactly ONE zero — the
    // six-months-ago bucket the trailing window never reached.
    for tbl in ["price_ohlcv_1h", "price_ohlcv_4h"] {
        let zeros: u64 = client
            .query(&format!(
                "SELECT count() FROM {db}.{tbl} FINAL WHERE close_usd = 0"
            ))
            .fetch_one::<u64>()
            .await
            .unwrap();
        assert_eq!(zeros, 1, "{tbl}: only the out-of-window bucket stays zero");
    }
    // And the 1m base is untouched — its current-month zero is still zero.
    let base_zeros: u64 = client
        .query(&format!(
            "SELECT count() FROM {db}.price_ohlcv_1m FINAL WHERE close_usd = 0"
        ))
        .fetch_one::<u64>()
        .await
        .unwrap();
    assert_eq!(base_zeros, 1, "the sweep never wrote the 1m base table");

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// Wall-clock budget (task 0114). A slow catch-up must not run into the Lambda
/// hard-timeout — which is an invocation error the best-effort handler cannot
/// catch — so the sweep stops at its deadline and defers the rest. With an
/// already-elapsed deadline it must enrich NOTHING and record no failures/skips
/// (deferred ≠ failed), leaving the seeded zero for the next run.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn coarse_sweep_defers_all_work_past_its_deadline() {
    let db = "it_coarse_sweep_deadline";
    let client = setup_scratch(db).await;

    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();

    // One in-window, peg-enrichable FOO/USDC bucket that WOULD be repaired with no
    // deadline.
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1h \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) \
             VALUES (toUnixTimestamp(toStartOfMonth(now())), {FOO}, {USDC}, 'sdex', 8,8,8,8, 1,40,0,0,8,1,1)"
        ))
        .execute()
        .await
        .unwrap();

    let sweep_cfg = CoarseSweepConfig {
        base: cfg(db),
        tables: vec!["price_ohlcv_1h".to_string()],
        lookback_months: 2,
        max_batches: 10,
    };
    // Deadline already in the past → the pre-table check trips immediately.
    let past = std::time::Instant::now();
    let sum = run_coarse_sweep(&client, &sweep_cfg, Some(past))
        .await
        .unwrap();

    // Nothing swept, and — crucially — the deferred table is NOT a failure/skip.
    assert!(
        sum.tables.is_empty(),
        "deadline stopped the sweep before any table"
    );
    assert!(sum.failed_tables.is_empty(), "deferred is not failed");
    assert!(sum.skipped_tables.is_empty(), "deferred is not skipped");
    assert_eq!(sum.total_enriched(), 0);

    // The seeded zero is untouched — it will be picked up on a future run.
    let zeros: u64 = client
        .query(&format!(
            "SELECT count() FROM {db}.price_ohlcv_1h FINAL WHERE close_usd = 0"
        ))
        .fetch_one::<u64>()
        .await
        .unwrap();
    assert_eq!(zeros, 1, "the in-window zero was deferred, not repaired");

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// The `one_shot` knob for the recurring sweep (task 0114).
///
/// The manual historical repair drains each month fully (`one_shot: true`, proven
/// by `coarse_repair_driver_bounds_span_and_reports_per_month`). The recurring
/// sweep folded into the hourly enrichment Lambda must instead be **bounded**
/// (`one_shot: false`): each run enriches at most `max_batches × batch_size` rows
/// of a month and defers the overflow to the next run, so an unexpectedly large
/// recent backlog can never exceed the function timeout. This proves both halves —
/// a single bounded run does NOT drain the whole backlog, and successive runs
/// converge it to the `no_reference` floor.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn coarse_repair_bounded_mode_defers_overflow_across_runs() {
    let db = "it_coarse_repair_bounded";
    let client = setup_scratch(db).await;

    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();

    // Seven peg-enrichable FOO/USDC 1h buckets in one month (2025-02), all at
    // close_usd = 0. The peg tier fills close_usd = close × $1.
    let feb2025 = 1_739_577_600u32; // 2025-02-15 00:00 UTC
    let values: Vec<String> = (0..7u32)
        .map(|i| {
            let (ts, c) = (feb2025 + i * 3600, i + 2);
            format!("({ts},{FOO}, {USDC}, 'sdex', {c},{c},{c},{c}, 1,40,0,0,{c},1,1)")
        })
        .collect();
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1h \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) \
             VALUES {}",
            values.join(", ")
        ))
        .execute()
        .await
        .unwrap();

    // Bounded config: max_batches = 2, batch_size = 2 → at most 4 rows per run.
    // (One oracle batch no-ops and drains — no oracle_prices — then the peg tier
    // runs its own 2-batch budget: 2 batches × 2 rows = 4 enriched, 3 deferred.)
    let mut enrich = cfg(db);
    enrich.table = "price_ohlcv_1h".to_string();
    enrich.max_batches = 2;
    enrich.batch_size = 2;
    let repair_cfg = CoarseRepairConfig {
        enrich,
        start_month: 202_502,
        end_month: 202_502,
        snapshot: false, // the recurring sweep never freezes (recent, not sole-copy)
        dry_run: false,
        one_shot: false, // ← the knob under test: BOUNDED, not full-drain
        deadline: None,  // no wall-clock limit here — testing the batch bound
    };

    // Run 1 — bounded: 4 of the 7 enriched, the overflow deferred (not drained).
    let s1 = CoarseRepairDriver::with_client(client.clone(), repair_cfg.clone())
        .run()
        .await
        .unwrap();
    assert_eq!(s1.months.len(), 1);
    let feb1 = &s1.months[0];
    assert_eq!(feb1.month, 202_502);
    assert_eq!(feb1.zeros_before, 7, "full month backlog before run 1");
    assert_eq!(
        feb1.rows_enriched, 4,
        "bounded run capped at max_batches × batch_size = 4 (overflow deferred)"
    );
    assert_eq!(
        feb1.zeros_after, 3,
        "3 rows deferred to the next run, not drained"
    );
    assert!(
        feb1.snapshot_name.is_none(),
        "recurring sweep does not FREEZE"
    );

    // Run 2 — same bounded config: sees only the deferred overflow and converges.
    let s2 = CoarseRepairDriver::with_client(client.clone(), repair_cfg.clone())
        .run()
        .await
        .unwrap();
    let feb2 = &s2.months[0];
    assert_eq!(feb2.zeros_before, 3, "run 2 sees only the run-1 overflow");
    assert_eq!(feb2.rows_enriched, 3);
    assert_eq!(
        feb2.zeros_after, 0,
        "backlog converged to the floor after run 2"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// Task 0172 regression — a USDT-quoted candle must be priced at the MEASURED
/// USDT rate, not at $1.
///
/// The canonical Stellar USDT (`USDT_ISSUER`) depegged in June 2022 and trades
/// at ~$0.13. It used to sit in the peg tier alongside USDC, so every
/// USDT-quoted candle got `close_usd = close × $1` — a ~7.4x overstatement
/// across 44,657 candles and 495 base assets on prod. It now takes the pivot
/// tier instead, exactly like XLM: its USD value is read from its own USDC
/// market rather than assumed.
///
/// The fixture makes the two outcomes numerically unmistakable: FOO trades at
/// 10.0 against USDT, so the correct answer is 10 × 0.13 = **1.3** and the old
/// buggy answer is **10.0**.
///
/// ⚠️ This also guards the failure mode that would look like a fix: simply
/// deleting USDT from the peg set, with no pivot, leaves these candles at
/// `close_usd = 0`. That is NOT acceptable — zero is indistinguishable from
/// "genuinely zero" and "not yet enriched" in this schema, and ~130
/// `argMax(close_usd, …)` sites read it unguarded. Hence the explicit `> 0`
/// assertion below.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn usdt_quoted_candles_pivot_on_the_measured_rate_not_a_dollar_peg() {
    let db = "it_enrich_0172_usdt_pivot";
    let client = setup_scratch(db).await;

    client
        .query(&assets_insert(db, &[XLM, USDC, USDT, FOO]))
        .execute()
        .await
        .unwrap();

    // USDT/USDC at 0.13 is the pivot SOURCE — it is USDC-quoted, so the peg tier
    // prices it first (0.13 × $1). FOO/USDT at 10.0 is the SUBJECT: the pivot
    // must then value it at 10 × 0.13 = 1.3, not at the old 10 × $1 = 10.0.
    let deep = 1_600_000_000u32;
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) VALUES \
             ({deep}, {USDT}, {USDC}, 'sdex', 0.13,0.13,0.13,0.13, 1000,130,0,0,0.13, 1,1), \
             ({deep},{FOO}, {USDT}, 'sdex', 10,10,10,10,          5,  50, 0,0,10,    1,1)"
        ))
        .execute()
        .await
        .unwrap();
    // Task 0228: a pivot leg needs a measured USDC/USD rate in window or it is
    // left unpriced. EXACTLY 1.0, so this test keeps testing what it is named for
    // — that 10.0 becomes 1.3 through USDT's own market, not through a $1 peg.
    seed_external_rate(&client, db, utc_day_start(deep), 1.0).await;

    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();

    let approx = |a: f64, b: f64| (a - b).abs() < 1e-4;

    // The pivot source itself: USDC-quoted, so the peg tier gives it 0.13.
    let usdt_usd = close_usd(&client, db, USDT, USDC, deep).await;
    assert!(
        approx(usdt_usd, 0.13),
        "USDT/USDC must price at its market value 0.13, got {usdt_usd}"
    );

    let foo_via_usdt = close_usd(&client, db, FOO, USDT, deep).await;
    assert!(
        foo_via_usdt > 0.0,
        "USDT-quoted candle must not be left unpriced at 0 — that trades a wrong \
         number for a silent one (see the ~130 unguarded argMax(close_usd) sites)"
    );
    assert!(
        approx(foo_via_usdt, 1.3),
        "USDT-quoted candle must use the MEASURED rate: 10 x 0.13 = 1.3, got \
         {foo_via_usdt}. A value of 10.0 means USDT is being pegged to $1 again \
         and every USDT-quoted candle is ~7.4x overstated."
    );

    // Idempotent, like the other tiers: a second pass must not re-multiply.
    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();
    let after = close_usd(&client, db, FOO, USDT, deep).await;
    assert!(
        approx(after, 1.3),
        "second pass must leave the pivot value unchanged, got {after}"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// Fixture for the task 0182 reset tests: a USDT/USDC pivot reference at two
/// instants, and a FOO/USDT candle at each **already carrying the wrong `$1`
/// peg values** — `close_usd = 10.0` where the measured rate says 1.3.
///
/// That "already written" part is the whole point. Every tier filters on
/// `close_usd = 0`, so these rows are inert: the 0172 writer fix does not reach
/// them and never will.
async fn setup_0182(db: &str, t_old: u32, t_new: u32) -> Client {
    let client = setup_scratch(db).await;
    client
        .query(&assets_insert(db, &[XLM, USDC, USDT, FOO]))
        .execute()
        .await
        .unwrap();
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) VALUES \
             ({t_old}, {USDT}, {USDC}, 'sdex', 0.13,0.13,0.13,0.13, 1000,130, 0, 0, 0.13, 1,1), \
             ({t_new}, {USDT}, {USDC}, 'sdex', 0.13,0.13,0.13,0.13, 1000,130, 0, 0, 0.13, 1,1), \
             ({t_old},{FOO}, {USDT}, 'sdex', 10,10,10,10,            5, 50,50,10, 10,   1,1), \
             ({t_new},{FOO}, {USDT}, 'sdex', 10,10,10,10,            5, 50,50,10, 10,   1,1)"
        ))
        .execute()
        .await
        .unwrap();
    // Task 0228: the reset's refill path IS the pivot, and the pivot now needs a
    // measured USDC/USD rate for the bucket or it leaves the row unpriced — which
    // would turn every one of these reset tests into the 0182 incident they exist
    // to prevent. One rate per fixture day, EXACTLY 1.0, so the 0.13 arithmetic
    // these tests assert is unchanged.
    for ts in [t_old, t_new] {
        seed_external_rate(&client, db, utc_day_start(ts), 1.0).await;
    }
    client
}

/// Control for the reset tests below, and a standing regression for the trap
/// that hid task 0182 for a month: an ordinary pass over rows whose `close_usd`
/// is **wrong but non-zero** does nothing at all, and reports success doing it.
///
/// If this test ever starts failing because the values moved, the tiers have
/// stopped being idempotent — which is a much bigger problem than 0182.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn an_ordinary_pass_cannot_see_a_wrong_but_written_close_usd() {
    let db = "it_enrich_0182_control";
    let (t_old, t_new) = (1_500_000_000u32, 1_600_000_000u32);
    let client = setup_0182(db, t_old, t_new).await;

    let stats = ChEnrichmentPass::new(cfg(db)).run().await.unwrap();

    assert_eq!(
        stats.rows_reset, 0,
        "no reset was configured, so the pass must not discard anything"
    );
    for ts in [t_old, t_new] {
        let v = close_usd(&client, db, FOO, USDT, ts).await;
        assert!(
            (v - 10.0).abs() < 1e-4,
            "an ordinary pass must leave a written close_usd alone (that is what \
             makes it idempotent); at {ts} got {v}, expected the untouched 10.0"
        );
    }

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// The task 0182 repair, end to end: re-open the written values, let the pivot
/// recompute them from the measured USDT/USDC market, and leave the pre-epoch
/// window untouched.
///
/// Both halves are asserted deliberately. A test that checked only "the new row
/// got fixed" would also pass for a reset with no epoch bound at all — which
/// would zero the pre-2021 rows that have no pivot reference and strand them at
/// `close_usd = 0` permanently.
///
/// Runs in the task 0228 mode (`require_pivot_usdc_rate`): since task 0208
/// review WR-04 it is the only mode that re-opens a pivot leg, and the plain
/// mode's end-to-end run lives on the peg leg in
/// `the_plain_reset_still_repairs_the_peg_leg_and_respects_the_epoch`.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_usd_reset_recomputes_written_values_but_respects_the_epoch() {
    let db = "it_enrich_0182_reset";
    let (t_old, t_new) = (1_500_000_000u32, 1_600_000_000u32);
    let client = setup_0182(db, t_old, t_new).await;
    let ids = Ids::fetch(&client).await;

    let mut c = cfg(db);
    // A reset requires a draining pass — see `the_usd_reset_refuses_a_bounded_pass`.
    // The operator CLI hard-codes this; the IT helper defaults to bounded.
    c.one_shot = true;
    c.usd_reset = Some(UsdResetSpec {
        quote_asset_id: ids.usdt,
        not_before: t_new,
        // The task 0228 mode: since task 0208 review WR-04 it is the only mode
        // that re-opens a pivot leg (the plain mode is refused on USDT as
        // `ResetPlainModeOnPivotLeg`). `setup_0182` seeds a 1.0 rate on both
        // days and a same-day USDT/USDC reference, so the mode's day gates
        // admit `t_new`. The plain-mode run lives on the peg leg in
        // `the_plain_reset_still_repairs_the_peg_leg_and_respects_the_epoch`.
        not_after: Some(USDC_ORACLE_EPOCH_S),
        require_external_rate: false,
        require_pivot_usdc_rate: true,
    });
    let stats = ChEnrichmentPass::new(c).run().await.unwrap();

    assert_eq!(
        stats.rows_reset, 1,
        "exactly the one post-epoch FOO/USDT row should have been re-opened"
    );

    let fixed = close_usd(&client, db, FOO, USDT, t_new).await;
    assert!(
        (fixed - 1.3).abs() < 1e-4,
        "the re-opened candle must be recomputed at the MEASURED rate \
         (10 x 0.13 = 1.3), got {fixed}. 10.0 means the reset never happened; \
         0.0 means it was re-opened and then not refilled, which is worse than \
         the defect."
    );

    let protected = close_usd(&client, db, FOO, USDT, t_old).await;
    assert!(
        (protected - 10.0).abs() < 1e-4,
        "the pre-epoch candle must keep its stored value, got {protected}. \
         Below the epoch the pivot has no reference, so zeroing it here would \
         strand it at 0 forever."
    );

    // Both USD columns come from one reference, or the row is incoherent.
    let vq: f64 = client
        .query(&format!(
            "SELECT toFloat64(volume_quote_usd) FROM {db}.price_ohlcv_1m FINAL \
             WHERE asset_id = {FOO} AND quote_asset_id = {USDT} AND timestamp = ?"
        ))
        .bind(t_new)
        .fetch_one::<f64>()
        .await
        .unwrap();
    assert!(
        (vq - 6.5).abs() < 1e-4,
        "volume_quote_usd must be recomputed from the same 0.13 rate \
         (50 x 0.13 = 6.5), got {vq}. 50.0 means it kept the old peg while \
         close_usd moved, leaving two USD columns that disagree by ~7.4x."
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// Task 0208 review WR-04 refuses the plain 0182 mode on a PIVOT leg; this is
/// the proof the refusal is not over-broad. The plain mode on canonical USDC
/// (the peg leg) still runs end to end, re-opening the post-epoch rows and
/// leaving the pre-epoch row and the USDT leg alone.
///
/// The exemption rests on one premise: the PEG tier refills a USDC row
/// unconditionally, with no rate and no reference (review WR-03). So the
/// re-opened `t_new` row sits on a day with NO USDC/USD rate at all — the
/// fixture's rates are removed after the first pass, and there are no oracle
/// rows — and only the peg tier can put 0.13 back. If the peg tier were ever
/// rate-gated like the 0228 mode, that row would stay at 0 and this test
/// fails. A second re-opened row, `t_ext`, sits on a day whose external rate
/// is 2.0, so it must come back at 0.26: where the external tier applies it
/// still wins, and the two tiers cannot be confused by a rate of exactly 1.0.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_plain_reset_still_repairs_the_peg_leg_and_respects_the_epoch() {
    let db = "it_enrich_0182_plain_peg";
    let (t_old, t_new) = (1_500_000_000u32, 1_600_000_000u32);
    // 2022-04-15 — after t_new, below USDC_ORACLE_EPOCH_S.
    let t_ext = 1_650_000_000u32;
    let client = setup_0182(db, t_old, t_new).await;
    let ids = Ids::fetch(&client).await;
    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();

    // Fixture sanity: the reset needs a written value to re-open.
    for ts in [t_old, t_new] {
        let v = close_usd(&client, db, USDT, USDC, ts).await;
        assert!(
            (v - 0.13).abs() < 1e-4,
            "the ordinary pass must peg USDT/USDC at {ts} to 0.13, got {v}"
        );
    }
    // No USDC/USD rate for t_new's day (nor any other) from here on: only the
    // peg tier can refill it. Then one written USDT/USDC row on a day whose
    // external rate is 2.0.
    client
        .query(&format!("TRUNCATE TABLE {db}.usd_rate"))
        .execute()
        .await
        .unwrap();
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) VALUES \
             ({t_ext}, {USDT}, {USDC},'sdex', 0.13,0.13,0.13,0.13, 1000,130, 130,0.13, 0.13, 1,1)"
        ))
        .execute()
        .await
        .unwrap();
    seed_external_rate(&client, db, utc_day_start(t_ext), 2.0).await;
    let v_old = version_of(&client, db, USDT, USDC, t_old).await;
    let v_new = version_of(&client, db, USDT, USDC, t_new).await;

    let mut c = cfg(db);
    c.one_shot = true;
    c.usd_reset = Some(UsdResetSpec {
        quote_asset_id: ids.usdc,
        not_before: t_new,
        // Unbounded above: this fixture has no oracle rows. The bounded run
        // production needs is
        // `the_plain_peg_reset_is_refused_unbounded_and_admitted_below_usdc_s_oracle_rows`.
        not_after: None,
        require_external_rate: false,
        require_pivot_usdc_rate: false,
    });
    let stats = ChEnrichmentPass::new(c).run().await.unwrap();

    assert_eq!(
        stats.rows_reset, 2,
        "exactly the two post-epoch USDT/USDC rows should have been re-opened"
    );
    let pegged = close_usd(&client, db, USDT, USDC, t_new).await;
    assert!(
        (pegged - 0.13).abs() < 1e-4,
        "the re-opened row on a day with no rate must be refilled by the PEG \
         tier at 0.13, got {pegged}. 0 means the peg tier no longer refills a \
         USDC row unconditionally, and the plain mode's USDC exemption is void."
    );
    assert_eq!(
        version_of(&client, db, USDT, USDC, t_new).await,
        v_new + 2,
        "the re-opened row must go through the reset and the refill"
    );
    let external = close_usd(&client, db, USDT, USDC, t_ext).await;
    assert!(
        (external - 0.26).abs() < 1e-4,
        "the re-opened row on a rate day must be refilled by the EXTERNAL tier \
         at 0.13 x 2.0 = 0.26, got {external}"
    );
    assert_eq!(
        version_of(&client, db, USDT, USDC, t_old).await,
        v_old,
        "the pre-epoch row must not be touched"
    );
    let usdt_leg = close_usd(&client, db, FOO, USDT, t_new).await;
    assert!(
        (usdt_leg - 10.0).abs() < 1e-4,
        "a USDC-leg reset must leave the USDT leg alone, got {usdt_leg}"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// A mistyped `--reset-quote-asset-id` must not be able to zero rows nothing can
/// re-price.
///
/// This is the one way the repair ends up strictly worse than the defect: a
/// wrong-but-visible number becomes the ambiguous zero that ~130 unguarded
/// `argMax(close_usd, …)` sites read as a real price. And the oracle gate does
/// not catch it — an unknown asset has no Reflector rows either, which is
/// exactly what that gate is looking for.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_usd_reset_refuses_a_quote_leg_that_no_tier_can_reprice() {
    let db = "it_enrich_0182_unpriceable";
    let (t_old, t_new) = (1_500_000_000u32, 1_600_000_000u32);
    let client = setup_0182(db, t_old, t_new).await;
    let ids = Ids::fetch(&client).await;

    let mut c = cfg(db);
    c.one_shot = true;
    // 10 is FOO — a real asset in the fixture, but not a peg or pivot reference.
    // Stands in for the realistic slip of typing 11 for 111.
    c.usd_reset = Some(UsdResetSpec {
        quote_asset_id: ids.foo,
        not_before: t_new,
        not_after: None,
        require_external_rate: false,
        require_pivot_usdc_rate: false,
    });
    let err = ChEnrichmentPass::new(c).run().await.unwrap_err();

    assert!(
        matches!(err, ChEnrichError::ResetTargetHasNoPricingPath { quote_asset_id, .. }
                 if quote_asset_id == ids.foo),
        "expected the reset to refuse an unpriceable quote leg, got {err:?}"
    );

    let v = close_usd(&client, db, FOO, USDT, t_new).await;
    assert!(
        (v - 10.0).abs() < 1e-4,
        "a refused reset must not have written anything, got {v}"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// A bounded pass can defer the peg-pivot tier (it is gated on the oracle tier
/// draining), which would leave the reset's zeroes published until some later
/// run. The combination is refused rather than risked.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_usd_reset_refuses_a_bounded_pass() {
    let db = "it_enrich_0182_bounded";
    let (t_old, t_new) = (1_500_000_000u32, 1_600_000_000u32);
    let client = setup_0182(db, t_old, t_new).await;
    let ids = Ids::fetch(&client).await;

    let mut c = cfg(db);
    c.one_shot = false;
    c.usd_reset = Some(UsdResetSpec {
        quote_asset_id: ids.usdt,
        not_before: t_new,
        // The 0182 shape, stated at every site rather than defaulted: unbounded
        // above and no reference join. Task 0268 added both fields precisely so
        // each caller has to say which repair it is running.
        not_after: None,
        require_external_rate: false,
        require_pivot_usdc_rate: false,
    });
    let err = ChEnrichmentPass::new(c).run().await.unwrap_err();

    assert!(
        matches!(err, ChEnrichError::ResetRequiresOneShot { quote_asset_id } if quote_asset_id == ids.usdt),
        "expected a bounded pass to refuse the reset, got {err:?}"
    );

    let v = close_usd(&client, db, FOO, USDT, t_new).await;
    assert!(
        (v - 10.0).abs() < 1e-4,
        "a refused reset must not have written anything, got {v}"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// Task 0182's first ordering constraint, enforced rather than documented.
///
/// The oracle tier runs before the peg-pivot tier and wins where it applies, so
/// a reset performed while `oracle_prices` still holds rows for the quote leg
/// would be undone by the very next statement in the same pass — and the run
/// would report a healthy repair over unchanged values, now labelled
/// `method = 'oracle'`. The pass must refuse instead.
///
/// Runs in the task 0228 mode on the USDT leg: since task 0208 review WR-04 a
/// plain reset of a pivot leg is refused before the oracle-shadow query, as
/// `ResetPlainModeOnPivotLeg`. The oracle-shadow guard runs for every mode,
/// and the mode's default upper bound (`USDC_ORACLE_EPOCH_S`) sits above the
/// fixture's `t_new`, so the reading below is still inside the scanned band.
/// The UNBOUNDED half of the guard (`not_after = None`, counted to the end of
/// time) is pinned on the plain mode's only legal leg by
/// `the_plain_peg_reset_is_refused_unbounded_and_admitted_below_usdc_s_oracle_rows`;
/// the bounded half by
/// `the_bounded_usd_reset_is_not_refused_by_oracle_rows_above_its_window`.
/// 🔑 **The forward-fill band below `not_before`.** The oracle tier ASOFs
/// `o.timestamp <= p.timestamp` and accepts a reading up to `window_s` old, so a
/// row stamped just BELOW the reset's floor still re-prices candles just ABOVE
/// it — inside the very range the reset is about to zero. A guard that starts
/// counting at `not_before` cannot see that row: it reports a clean premise, the
/// reset zeroes the band, and the oracle tier refills it from the same reading
/// the reset existed to remove, relabelled `method = 'oracle'`.
///
/// Task 0268 scoped this guard's UPPER bound to the reset window and gave it a
/// lower bound at the same time; only the upper one needed to move. The floor is
/// therefore widened by one `window_s`, and this is the test that it is.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_usd_reset_is_refused_by_an_oracle_row_that_forward_fills_into_it() {
    let db = "it_enrich_0182_shadow_band";
    let (t_old, t_new) = (1_500_000_000u32, 1_600_000_000u32);
    let client = setup_0182(db, t_old, t_new).await;
    let ids = Ids::fetch(&client).await;

    // 100 s below the floor — outside [not_before, ..), inside the 300 s window
    // the oracle tier will forward-fill across.
    let shadow = t_new - 100;
    client
        .query(&format!(
            "INSERT INTO {db}.oracle_prices \
             (asset_id, oracle_name, timestamp, price_usd) VALUES \
             ({USDT}, 'reflector', {shadow}, 1.0)"
        ))
        .execute()
        .await
        .unwrap();

    let mut c = cfg(db);
    c.one_shot = true;
    c.usd_reset = Some(UsdResetSpec {
        quote_asset_id: ids.usdt,
        not_before: t_new,
        // The task 0228 mode, the only one that re-opens a pivot leg.
        not_after: Some(USDC_ORACLE_EPOCH_S),
        require_external_rate: false,
        require_pivot_usdc_rate: true,
    });
    let err = ChEnrichmentPass::new(c).run().await.unwrap_err();

    assert!(
        matches!(err, ChEnrichError::ResetBlockedByOracleRows { quote_asset_id, rows, .. }
                 if quote_asset_id == ids.usdt && rows == 1),
        "a reading {}s below the floor still forward-fills into the reset window \
         and must refuse it, got {err:?}",
        t_new - shadow
    );

    let v = close_usd(&client, db, FOO, USDT, t_new).await;
    assert!(
        (v - 10.0).abs() < 1e-4,
        "a refused reset must not have written anything, got {v}"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// The external path is canonical-USDC-only at every site, but the priceability
/// gate accepts USDT (the peg tier can price it), so
/// `--reset-quote-asset-id <USDT> --reset-require-external-rate` used to be a
/// legal combination: it zeroed USDT-quoted rows on USDC's rate days, the
/// external tier — which only ever runs for USDC — refilled none of them, and
/// the peg tier wrote $1 back over the lot. Task 0182's incident, different
/// quote asset. Refused in the library, so no driver can assemble it.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn an_external_reset_refuses_a_quote_leg_that_is_not_canonical_usdc() {
    let db = "it_enrich_0268_usdt_external";
    let (t_old, t_new) = (1_500_000_000u32, 1_600_000_000u32);
    // The 0182 fixture is the one that tracks USDT as a stable
    // reference, so `assert_reset_target_is_priceable` passes it and this test
    // reaches the guard it is about.
    let client = setup_0182(db, t_old, t_new).await;
    let ids = Ids::fetch(&client).await;

    let mut c = cfg(db);
    c.one_shot = true;
    c.usd_reset = Some(UsdResetSpec {
        // USDT: a stable reference, so the priceability gate passes it, and
        // the external tier cannot touch it.
        quote_asset_id: ids.usdt,
        not_before: 0,
        not_after: Some(prices_clickhouse::USDC_ORACLE_EPOCH_S),
        require_external_rate: true,
        require_pivot_usdc_rate: false,
    });
    let err = ChEnrichmentPass::new(c).run().await.unwrap_err();
    assert!(
        matches!(err, ChEnrichError::ResetExternalRateLegIsNotUsdc { quote_asset_id, .. }
                 if quote_asset_id == ids.usdt),
        "an external reset on a non-USDC leg must be refused, got {err:?}"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_usd_reset_refuses_to_run_while_the_oracle_still_shadows_the_quote_leg() {
    let db = "it_enrich_0182_oracle_gate";
    let (t_old, t_new) = (1_500_000_000u32, 1_600_000_000u32);
    let client = setup_0182(db, t_old, t_new).await;
    let ids = Ids::fetch(&client).await;

    // A Reflector row for USDT at par — exactly the mis-attribution task 0196
    // purged from prod.
    client
        .query(&format!(
            "INSERT INTO {db}.oracle_prices \
             (asset_id, oracle_name, timestamp, price_usd) VALUES \
             ({USDT}, 'reflector', {t_new}, 1.0)"
        ))
        .execute()
        .await
        .unwrap();

    let mut c = cfg(db);
    c.one_shot = true;
    c.usd_reset = Some(UsdResetSpec {
        quote_asset_id: ids.usdt,
        not_before: t_new,
        // Stated at every site rather than defaulted: task 0268 added both
        // fields precisely so each caller has to say which repair it is running.
        // The task 0228 mode — since task 0208 review WR-04 the only one that
        // re-opens a pivot leg; the plain mode is refused before this guard's
        // query. `t_new` sits below the mode's upper bound, so the reading is
        // inside the scanned window.
        not_after: Some(USDC_ORACLE_EPOCH_S),
        require_external_rate: false,
        require_pivot_usdc_rate: true,
    });
    let err = ChEnrichmentPass::new(c).run().await.unwrap_err();

    assert!(
        matches!(err, ChEnrichError::ResetBlockedByOracleRows { quote_asset_id, rows, .. }
                 if quote_asset_id == ids.usdt && rows == 1),
        "expected the reset to be refused while oracle rows shadow the quote leg, got {err:?}"
    );

    // And it refused *before* writing: the stored value is untouched, so a
    // re-run over a corrected window (or after removing a reading that is
    // known to be mis-attributed, as task 0196's USDT rows were) starts from
    // the stored state, without a half-applied repair in the way.
    let v = close_usd(&client, db, FOO, USDT, t_new).await;
    assert!(
        (v - 10.0).abs() < 1e-4,
        "a refused reset must not have written anything, got {v}"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// The UNBOUNDED half of the oracle-shadow guard, on the only leg the plain
/// mode still runs on (task 0208 review WR-04): canonical USDC. With
/// `not_after = None` the count runs to the end of time, so on production —
/// where canonical USDC has held live Reflector readings since 2026-03-11 —
/// an unbounded plain USDC reset is always refused, by readings its 2020-2025
/// window never touches. The fix is an upper bound at or below the first
/// reading (`--reset-not-after`), NOT a purge: the same spec bounded at
/// `USDC_ORACLE_EPOCH_S` is admitted, and the live reading is still there.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_plain_peg_reset_is_refused_unbounded_and_admitted_below_usdc_s_oracle_rows() {
    let db = "it_enrich_0208_plain_peg_bound";
    let (t_old, t_new) = (1_500_000_000u32, 1_600_000_000u32);
    let client = setup_0182(db, t_old, t_new).await;
    let ids = Ids::fetch(&client).await;
    // Write the values the reset re-opens.
    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();

    // A live canonical USDC poll, an hour after the epoch — prod's shape.
    let live = USDC_ORACLE_EPOCH_S + 3_600;
    client
        .query(&format!(
            "INSERT INTO {db}.oracle_prices \
             (asset_id, oracle_name, timestamp, price_usd) VALUES \
             ({USDC}, 'reflector', {live}, 1.0001)"
        ))
        .execute()
        .await
        .unwrap();

    let plain_usdc = |not_after: Option<u32>| {
        let mut c = cfg(db);
        c.one_shot = true;
        c.usd_reset = Some(UsdResetSpec {
            quote_asset_id: ids.usdc,
            not_before: t_new,
            not_after,
            require_external_rate: false,
            require_pivot_usdc_rate: false,
        });
        c
    };

    // Unbounded above: refused by a reading the window can never reach.
    let v_new = version_of(&client, db, USDT, USDC, t_new).await;
    let err = ChEnrichmentPass::new(plain_usdc(None))
        .run()
        .await
        .unwrap_err();
    assert!(
        matches!(
            &err,
            ChEnrichError::ResetBlockedByOracleRows { quote_asset_id, rows: 1, window, .. }
                if *quote_asset_id == ids.usdc && window.contains("all time")
        ),
        "an unbounded plain USDC reset must be refused by the live reading, got {err:?}"
    );
    assert_eq!(
        version_of(&client, db, USDT, USDC, t_new).await,
        v_new,
        "a refused reset must not have written anything"
    );

    // Bounded at the first reading: admitted, and the reading was not purged.
    let stats = ChEnrichmentPass::new(plain_usdc(Some(USDC_ORACLE_EPOCH_S)))
        .run()
        .await
        .unwrap();
    assert_eq!(
        stats.rows_reset, 1,
        "the bounded plain USDC reset must re-open the post-epoch USDT/USDC row"
    );
    let fixed = close_usd(&client, db, USDT, USDC, t_new).await;
    assert!(
        (fixed - 0.13).abs() < 1e-4,
        "the re-opened USDC-leg row must be refilled at 0.13, got {fixed}"
    );
    let readings: u64 = client
        .query(&format!(
            "SELECT count() FROM {db}.oracle_prices WHERE asset_id = {USDC}"
        ))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(readings, 1, "the live USDC reading must still be there");

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

// ---------------------------------------------------------------------------
// Task 0111 phase 2 — frontier-driven historical sweep
// ---------------------------------------------------------------------------

/// Read a month's stored frontier state, or `None` if the sweep never recorded
/// it. `FINAL` collapses the ReplacingMergeTree so a re-recorded month reads as
/// its latest state, which is exactly how the sweep reads it.
async fn frontier_state(client: &Client, db: &str, month: u32) -> Option<String> {
    client
        .query(&format!(
            "SELECT CAST(state AS String) FROM {db}.enrichment_frontier FINAL \
             WHERE tbl = 'price_ohlcv_1m' AND month = ?"
        ))
        .bind(month)
        .fetch_optional::<String>()
        .await
        .unwrap()
}

/// End-to-end frontier walk against a live ClickHouse. This is the half the
/// pure `months_to_sweep` unit tests cannot reach: the actual SQL — the
/// `Enum8`-by-name insert, `CAST(state AS String)` on read, the server-side
/// `toUnixTimestamp64Milli` version, and `toYYYYMM(min|max(timestamp))` as the
/// partition-span source.
///
/// Fixture spans three monthly partitions below the live window:
///   * 202101 — FOO/XLM with **no** XLM/USDC reference anywhere before it, so
///     nothing can price it. The permanently-unpriceable floor in miniature.
///   * 202102 — FOO/USDC, peggable.
///   * 202103 — FOO/USDC, peggable.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_frontier_advances_exhausts_and_never_revisits() {
    use enrichment_worker::frontier::{HistoricalSweepConfig, run_historical_sweep};

    let db = "it_enrich_frontier";
    let client = setup_scratch(db).await;
    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();

    // 2021-01-15, 2021-02-15, 2021-03-15 — one candle per monthly partition.
    let (jan, feb, mar) = (1_610_712_000u32, 1_613_390_400u32, 1_615_809_600u32);
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) VALUES \
             ({jan},{FOO}, {XLM}, 'phoenix', 7,7,7,7, 1,7,0,0,7,1,1), \
             ({feb},{FOO}, {USDC}, 'sdex',    4,4,4,4, 1,4,0,0,4,1,1), \
             ({mar},{FOO}, {USDC}, 'sdex',    9,9,9,9, 1,9,0,0,9,1,1)"
        ))
        .execute()
        .await
        .unwrap();

    let sweep = |max_months: u32| {
        let mut base = cfg(db);
        base.url = ch_url();
        HistoricalSweepConfig {
            base,
            // Everything from 2026-07 on belongs to the live pass; the whole
            // fixture is below it.
            live_start_month: 202607,
            max_months,
            deadline: None,
            // Drift correction off for the walk assertions below: a re-check
            // firing mid-walk would re-stamp months and blur what is being
            // asserted. Its own behaviour is covered by
            // `a_backfill_into_an_exhausted_month_reopens_it`.
            recheck_after_secs: u32::MAX,
            max_rechecks: 0,
        }
    };
    let client_for_sweep = Client::default().with_url(ch_url()).with_database(db);

    // --- run 1: the oldest month, which nothing can price -------------------
    let r1 = run_historical_sweep(&client_for_sweep, &sweep(1))
        .await
        .unwrap();
    assert_eq!(
        r1.months.len(),
        1,
        "max_months = 1 works exactly one partition"
    );
    assert_eq!(r1.months[0].month, 202101, "oldest-first");
    assert_eq!(
        r1.frontier_month,
        Some(202101),
        "frontier position is the oldest pending month"
    );
    assert_eq!(
        r1.total_enriched(),
        0,
        "202101 has no USD reference of any kind"
    );
    assert_eq!(
        frontier_state(&client, db, 202101).await.as_deref(),
        Some("exhausted"),
        "a month that makes no progress is terminal — this is the pre-reference \
         floor dropping out with no hard-coded cutoff date"
    );

    // --- run 2: must SKIP the exhausted month and advance -------------------
    let r2 = run_historical_sweep(&client_for_sweep, &sweep(1))
        .await
        .unwrap();
    assert_eq!(
        r2.months[0].month, 202102,
        "the exhausted month is never revisited"
    );
    assert!(r2.total_enriched() > 0, "202102 is peggable");
    assert_eq!(
        frontier_state(&client, db, 202102).await.as_deref(),
        Some("exhausted"),
        "a month drained to zero candidates in one pass is terminal immediately — \
         marking it pending would cost an extra visit per month across ~102 \
         partitions purely to learn there is nothing left"
    );
    assert!(
        close_usd(&client, db, FOO, USDC, feb).await > 0.0,
        "the sweep actually wrote a USD value, not just a frontier row"
    );

    // --- run 3: the last month below the live window ------------------------
    let r3 = run_historical_sweep(&client_for_sweep, &sweep(1))
        .await
        .unwrap();
    assert_eq!(r3.months[0].month, 202103);
    assert!(close_usd(&client, db, FOO, USDC, mar).await > 0.0);

    // --- run 4: nothing left ------------------------------------------------
    let r4 = run_historical_sweep(&client_for_sweep, &sweep(5))
        .await
        .unwrap();
    assert!(
        r4.months.is_empty(),
        "a fully exhausted history yields no work"
    );
    assert_eq!(
        r4.months_pending, 0,
        "the drain-progress metric reaches zero"
    );
    assert_eq!(r4.frontier_month, None, "no frontier position remains");
}

/// The sweep must never touch a partition the live pass owns — otherwise the
/// two contend for the same rows every hour, which is the coupling task 0111
/// exists to remove.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_sweep_never_enters_the_live_window() {
    use enrichment_worker::frontier::{HistoricalSweepConfig, run_historical_sweep};

    let db = "it_enrich_frontier_live";
    let client = setup_scratch(db).await;
    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();

    // Both candles are inside the declared live window (202102 onward).
    let (feb, mar) = (1_613_390_400u32, 1_615_809_600u32);
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) VALUES \
             ({feb},{FOO}, {USDC}, 'sdex', 4,4,4,4, 1,4,0,0,4,1,1), \
             ({mar},{FOO}, {USDC}, 'sdex', 9,9,9,9, 1,9,0,0,9,1,1)"
        ))
        .execute()
        .await
        .unwrap();

    let client_for_sweep = Client::default().with_url(ch_url()).with_database(db);
    let summary = run_historical_sweep(
        &client_for_sweep,
        &HistoricalSweepConfig {
            base: cfg(db),
            live_start_month: 202102,
            max_months: 12,
            deadline: None,
            recheck_after_secs: u32::MAX,
            max_rechecks: 0,
        },
    )
    .await
    .unwrap();

    assert!(
        summary.months.is_empty(),
        "every partition belongs to the live pass"
    );
    assert_eq!(
        close_usd(&client, db, FOO, USDC, feb).await,
        0.0,
        "the sweep must leave live-window rows for the live pass"
    );
}

/// 🔴 `exhausted` must be a hint with an expiry, not a verdict.
///
/// A month is marked exhausted because nothing there could be priced *at that
/// moment*. A backfill writing into a historical partition falsifies that later
/// — which is exactly what tasks 0088 and 0201 do. Without the re-check those
/// rows would sit unenriched forever while the frontier read clean, which is
/// the "skipped rows that look healthy" failure class that cost 26 days in 0215.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn a_backfill_into_an_exhausted_month_reopens_it() {
    use enrichment_worker::frontier::{HistoricalSweepConfig, run_historical_sweep};

    let db = "it_enrich_frontier_drift";
    let client = setup_scratch(db).await;
    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();

    let feb = 1_613_390_400u32; // 2021-02-15
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) VALUES \
             ({feb},{FOO}, {USDC}, 'sdex', 4,4,4,4, 1,4,0,0,4,1,1)"
        ))
        .execute()
        .await
        .unwrap();

    let client_for_sweep = Client::default().with_url(ch_url()).with_database(db);
    let sweep_cfg = |recheck_after_secs: u32, max_rechecks: u32| HistoricalSweepConfig {
        base: cfg(db),
        live_start_month: 202607,
        max_months: 1,
        deadline: None,
        recheck_after_secs,
        max_rechecks,
    };

    // Drain 202102 to zero candidates → exhausted.
    run_historical_sweep(&client_for_sweep, &sweep_cfg(u32::MAX, 0))
        .await
        .unwrap();
    assert_eq!(
        frontier_state(&client, db, 202102).await.as_deref(),
        Some("exhausted")
    );

    // A backfill lands a NEW unenriched candle in that finished partition.
    let feb2 = feb + 60;
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) VALUES \
             ({feb2},{FOO}, {USDC}, 'sdex', 6,6,6,6, 1,6,0,0,6,1,1)"
        ))
        .execute()
        .await
        .unwrap();

    // With the mark still fresh, the walk skips the month entirely — the
    // partition is invisible and the new row would never be enriched. This
    // asserts the hazard exists, so the fix below is testing something real.
    let blind = run_historical_sweep(&client_for_sweep, &sweep_cfg(u32::MAX, 4))
        .await
        .unwrap();
    assert_eq!(blind.months_rechecked, 0, "nothing is stale yet");
    assert_eq!(
        close_usd(&client, db, FOO, USDC, feb2).await,
        0.0,
        "the backfilled row is invisible while the exhausted mark is trusted"
    );

    // recheck_after_secs = 0 makes every exhausted mark stale immediately.
    let corrected = run_historical_sweep(&client_for_sweep, &sweep_cfg(0, 4))
        .await
        .unwrap();
    assert_eq!(
        corrected.months_rechecked, 1,
        "the stale month was re-counted"
    );
    assert_eq!(corrected.months_reopened, 1, "and it had gained work");
    assert_eq!(
        frontier_state(&client, db, 202102).await.as_deref(),
        Some("pending"),
        "re-opened, so the next walk will work it"
    );

    // The next ordinary run picks it up and prices the backfilled row.
    run_historical_sweep(&client_for_sweep, &sweep_cfg(u32::MAX, 0))
        .await
        .unwrap();
    assert!(
        close_usd(&client, db, FOO, USDC, feb2).await > 0.0,
        "drift correction closed the loop — the backfilled row is enriched"
    );
}

/// A month whose candles nothing can price is tried again on every re-check
/// (task 0376). That is routine, so the re-check logs no warning. The sweep that
/// tries to price them and prices none still warns.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn a_recheck_of_an_unpriceable_month_logs_no_warning() {
    use enrichment_worker::frontier::{HistoricalSweepConfig, run_historical_sweep};

    let db = "it_enrich_frontier_unpriceable";
    let client = setup_scratch(db).await;
    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();

    // 2021-01-15, quoted in XLM before XLM has a USD price.
    let jan = 1_610_712_000u32;
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) VALUES \
             ({jan},{FOO}, {XLM}, 'phoenix', 7,7,7,7, 1,7,0,0,7,1,1)"
        ))
        .execute()
        .await
        .unwrap();

    let client_for_sweep = Client::default().with_url(ch_url()).with_database(db);
    let sweep_cfg = |max_rechecks: u32| HistoricalSweepConfig {
        base: cfg(db),
        live_start_month: 202607,
        max_months: 1,
        deadline: None,
        recheck_after_secs: 0,
        max_rechecks,
    };

    let log = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(std::sync::Arc::new(log.reopen().unwrap()))
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    run_historical_sweep(&client_for_sweep, &sweep_cfg(0))
        .await
        .unwrap();
    let sweep_log = std::fs::read_to_string(log.path()).unwrap();
    assert_eq!(
        frontier_state(&client, db, 202101).await.as_deref(),
        Some("exhausted")
    );
    assert!(
        sweep_log.contains("enriched 0 rows despite a non-empty backlog"),
        "a pass that tried and priced nothing still warns: {sweep_log}"
    );

    let rechecked = run_historical_sweep(&client_for_sweep, &sweep_cfg(1))
        .await
        .unwrap();
    let full_log = std::fs::read_to_string(log.path()).unwrap();
    let recheck_log = &full_log[sweep_log.len()..];
    assert_eq!(rechecked.months_reopened, 1);
    assert_eq!(
        frontier_state(&client, db, 202101).await.as_deref(),
        Some("pending"),
        "the month is still re-opened"
    );
    assert!(
        recheck_log.contains("still has candles without a USD value"),
        "the re-opening is logged: {recheck_log}"
    );
    assert!(
        !recheck_log.contains("WARN"),
        "a re-check is routine: {recheck_log}"
    );
}

// ---- task 0268: the external tier ---------------------------------------

/// Seed one `method = 'external'` row for canonical USDC into a scratch
/// `usd_rate`, with the writer's exact column list.
///
/// ⚠️ **`ts` is stamped at the START of the UTC day, and that pins task 0267's
/// convention.** The tier resolves at the bucket's END with an ASOF
/// `rts < bend`, so a day-start stamp is the same day's rate for every bucket in
/// that day. If 0267 instead stamps its daily rows at day END, every bucket
/// resolves to the PREVIOUS day's rate — an off-by-one-day error that produces
/// entirely plausible numbers and fails nowhere. This helper is the thing that
/// will catch it: 0268's runbook Appendix B, precondition 2, is the query that
/// confirms the convention on prod before the pass runs.
async fn seed_external_rate(client: &Client, db: &str, ts: u32, rate: f64) {
    client
        .query(&format!(
            "INSERT INTO {db}.usd_rate \
             (asset_kind, asset_code, issuer_address, contract_address, \
              timestamp, usd_rate, method, reference_asset, hops, version) VALUES \
             ('credit', 'USDC', '{USDC_ISSUER}', '', {ts}, {rate}, 'external', '', 0, 1)"
        ))
        .execute()
        .await
        .unwrap();
}

/// The START of the UTC day holding `ts` — the instant task 0267's daily series
/// stamps its rows at, and therefore the instant a fixture must seed a rate at
/// for the bucket-end ASOF to find it. `timestamp` is a bare `DateTime` in UTC,
/// so this is plain arithmetic and needs no calendar function.
fn utc_day_start(ts: u32) -> u32 {
    ts - ts % 86_400
}

/// Seed one `usd_rate` row of identity `(asset_kind, asset_code, issuer_address)`
/// and `reference_asset` under an explicit `method`, so a test can stage BOTH
/// series for the same bucket and prove which one wins. [`seed_external_rate`]
/// is the canonical USDC `'external'` case and carries the day-start
/// convention note.
async fn seed_usd_rate(
    client: &Client,
    db: &str,
    (kind, code, issuer, source): (&str, &str, &str, &str),
    (ts, rate, method): (u32, f64, &str),
    version: u64,
) {
    client
        .query(&format!(
            "INSERT INTO {db}.usd_rate \
             (asset_kind, asset_code, issuer_address, contract_address, \
              timestamp, usd_rate, method, reference_asset, hops, version) VALUES \
             ('{kind}', '{code}', '{issuer}', '', {ts}, {rate}, '{method}', '{source}', 0, {version})"
        ))
        .execute()
        .await
        .unwrap();
}

/// Mark the imported series as HOURLY-loaded, the way production loads it
/// (daily file first, hourly second). The external reset refuses a sub-daily
/// table while every imported row sits at UTC midnight, because a candle priced
/// from the day close then leaves the $1 signature and can never be re-opened.
///
/// The marker is one row at 2000-01-01 01:00 UTC: away from midnight, so it
/// satisfies the gate, and on a day no fixture candle occupies, so neither the
/// day-set nor any ASOF window can price anything from it.
async fn seed_hourly_marker(client: &Client, db: &str) {
    seed_external_rate(client, db, 946_688_400, 1.0).await;
}

async fn seed_assets_and_candles(client: &Client, db: &str) {
    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();
    client.query(&candles(db)).execute().await.unwrap();
}

// The deep FOO/USDC fixture candle (`close = 4`, `volume_quote = 4`) and the
// start of its UTC day, 2020-09-13.
const DEEP_TS: u32 = 1_600_000_000;
const DEEP_DAY_START: u32 = 1_599_955_200;
// The recent oracle-covered FOO/USDC candle (`close = 5`) and its day start.
const RECENT_TS: u32 = 1_700_000_000;
const RECENT_DAY_START: u32 = 1_699_920_000;
// USDC's real close on 2023-03-11 — the number this whole task exists for.
const DEPEG_RATE: f64 = 0.9681;

/// (a) A USDC-quoted candle the oracle tier left at zero is priced from the
/// MEASURED rate, not from `× $1`, and `volume_quote_usd` is scaled by the same
/// rate. `4 × 0.9681 = 3.8724` — the 3.19% the peg tier used to discard.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn external_tier_prices_a_usdc_leg_from_the_measured_rate() {
    let db = "it_enrich_external_measured";
    let client = setup_scratch(db).await;
    seed_assets_and_candles(&client, db).await;
    seed_external_rate(&client, db, DEEP_DAY_START, DEPEG_RATE).await;

    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();

    let got = close_usd(&client, db, FOO, USDC, DEEP_TS).await;
    assert!(
        (got - 3.8724).abs() < 1e-4,
        "close_usd must be close × the measured rate (4 × 0.9681 = 3.8724), got {got} \
         — 4.0 means the peg tier priced it and the external tier never ran"
    );

    let vqu: f64 = client
        .query(&format!(
            "SELECT toFloat64(volume_quote_usd) FROM {db}.price_ohlcv_1m FINAL \
             WHERE asset_id = {FOO} AND quote_asset_id = {USDC} AND timestamp = {DEEP_TS}"
        ))
        .fetch_one::<f64>()
        .await
        .unwrap();
    assert!(
        (vqu - 3.8724).abs() < 1e-4,
        "volume_quote_usd scales by the same rate, got {vqu}"
    );

    // (d) Idempotent: the tier's candidate filter is `close_usd = 0`, so a second
    // pass must not find the row again — and must not re-scale an already-scaled
    // value into 4 × 0.9681².
    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();
    let again = close_usd(&client, db, FOO, USDC, DEEP_TS).await;
    assert!(
        (again - 3.8724).abs() < 1e-4,
        "a second pass must leave the value alone, got {again}"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// (b) 🔑 THE ORACLE WINS. A polled Reflector reading and an imported rate both
/// cover the same bucket at DIFFERENT rates: the oracle value is what lands,
/// because the oracle tier runs first and the external tier's candidate filter
/// is `close_usd = 0`. A second pass does not move it.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn external_tier_never_overwrites_a_candle_the_oracle_tier_priced() {
    let db = "it_enrich_external_oracle_wins";
    let client = setup_scratch(db).await;
    seed_assets_and_candles(&client, db).await;
    // The oracle says 1.0012; the imported series says 0.90 for the same day.
    client
        .query(&format!(
            "INSERT INTO {db}.oracle_prices (timestamp, asset_id, oracle_name, price_usd, raw_data) \
             VALUES ({RECENT_TS}, {USDC}, 'reflector', 1.0012, '{{}}')"
        ))
        .execute()
        .await
        .unwrap();
    seed_external_rate(&client, db, RECENT_DAY_START, 0.90).await;

    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();

    let got = close_usd(&client, db, FOO, USDC, RECENT_TS).await;
    assert!(
        (got - 5.006).abs() < 1e-4,
        "the oracle value (5 × 1.0012 = 5.006) must win over the import \
         (5 × 0.90 = 4.5), got {got}"
    );

    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();
    let again = close_usd(&client, db, FOO, USDC, RECENT_TS).await;
    assert!((again - 5.006).abs() < 1e-4, "idempotent, got {again}");

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// (c) 🔑 NO REFERENCE, NO CHANGE — and this is the case task 0268's reset must
/// never zero.
///
/// The only `external` row is 200 days before the candle's bucket, far outside
/// the derived staleness bound, so the external tier cannot price it. The candle
/// falls through to the peg tier and keeps `close × $1 = 4.0` exactly. It is not
/// left at 0, and the pass still makes progress.
///
/// This is the 0182 lesson in the write path: task 0182's reset epoch sat 19
/// hours before the reference market's first candle, so 157 candles were zeroed
/// and then could not be recomputed. A row with no usable reference must come
/// out of the pass exactly as it went in.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn external_tier_leaves_a_bucket_with_no_usable_rate_on_the_peg_value() {
    let db = "it_enrich_external_no_reference";
    let client = setup_scratch(db).await;
    seed_assets_and_candles(&client, db).await;
    seed_external_rate(&client, db, DEEP_DAY_START - 200 * 86_400, DEPEG_RATE).await;

    let stats = ChEnrichmentPass::new(cfg(db)).run().await.unwrap();

    let got = close_usd(&client, db, FOO, USDC, DEEP_TS).await;
    assert!(
        (got - 4.0).abs() < 1e-4,
        "with no in-window external rate the peg tier's close × $1 = 4.0 must \
         stand, got {got} — 0.0 would be the 0182 failure and 3.8724 would mean \
         the staleness bound never bit"
    );
    assert!(
        stats.rows_enriched > 0,
        "the pass still prices the other tiers' candles"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// Read `volume_quote_usd` from the 1m base table, the companion of [`close_usd`].
async fn volume_quote_usd(
    client: &Client,
    db: &str,
    asset: impl Display,
    quote: impl Display,
    ts: u32,
) -> f64 {
    client
        .query(&format!(
            "SELECT toFloat64(volume_quote_usd) FROM {db}.price_ohlcv_1m FINAL \
             WHERE asset_id = {asset} AND quote_asset_id = {quote} AND timestamp = ?"
        ))
        .bind(ts)
        .fetch_one::<f64>()
        .await
        .unwrap()
}

/// Insert one FOO/USDC candle into the 1m base table with the USD columns as
/// given, so a test can stage a row in a specific pre-enrichment state.
async fn seed_foo_usdc_candle(client: &Client, db: &str, ts: u32, close: f64, vqu: f64) {
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) \
             VALUES ({ts}, {FOO}, {USDC}, 'sdex', {close}, {close}, {close}, {close}, \
                     1, {close}, {vqu}, 0, {close}, 1, 1)"
        ))
        .execute()
        .await
        .unwrap();
}

/// (d) 🔑 REVIEW CR-01. A `_1m` candle at **23:30 UTC** resolves to ITS OWN
/// day's rate, not the next day's.
///
/// The first `bucket_end_expr` floored every sub-daily grain to `+ 3600`, so a
/// 23:30 one-minute bucket got `bend = 00:30` next day and the ASOF `rts < bend`
/// picked the NEXT day's row from a series stamped at day start. On the depeg
/// day that is 0.99 instead of 0.9681 — a plausible number, ~2% wrong in the
/// wrong direction, on the scheduled Lambda's own table. Two rates a day apart,
/// distinguishable by value, and the candle in the last hour of the first day.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn a_one_minute_bucket_in_the_last_hour_of_a_day_gets_that_days_rate() {
    let db = "it_enrich_external_day_boundary";
    let client = setup_scratch(db).await;
    seed_assets_and_candles(&client, db).await;
    // 23:30 UTC on the deep fixture's day (2020-09-13).
    let late = DEEP_DAY_START + 23 * 3_600 + 30 * 60;
    seed_foo_usdc_candle(&client, db, late, 4.0, 0.0).await;
    seed_external_rate(&client, db, DEEP_DAY_START, DEPEG_RATE).await;
    seed_external_rate(&client, db, DEEP_DAY_START + 86_400, 0.99).await;

    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();

    let got = close_usd(&client, db, FOO, USDC, late).await;
    assert!(
        (got - 4.0 * DEPEG_RATE).abs() < 1e-4,
        "a 23:30 bucket belongs to its own day: expected 4 × 0.9681 = 3.8724, got {got} \
         — 3.96 means the bucket end overshot midnight and the next day's rate was used"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// Read `close_usd` from any candle table — the coarse-grain twin of
/// [`close_usd`], which is pinned to the 1m base table.
async fn close_usd_in(client: &Client, db: &str, table: &str, ts: u32) -> f64 {
    client
        .query(&format!(
            "SELECT toFloat64(close_usd) FROM {db}.{table} FINAL \
             WHERE asset_id = {FOO} AND quote_asset_id = {USDC} AND timestamp = ?"
        ))
        .bind(ts)
        .fetch_one::<f64>()
        .await
        .unwrap()
}

/// Insert one unpriced FOO/USDC candle (`close = 4`, `volume_quote = 4`) into
/// any candle table, so the calendar grains can be exercised on their own
/// table rather than on the 1m fixture.
async fn seed_foo_usdc_candle_in(client: &Client, db: &str, table: &str, ts: u32) {
    client
        .query(&format!(
            "INSERT INTO {db}.{table} \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) \
             VALUES ({ts}, {FOO}, {USDC}, 'sdex', 4, 4, 4, 4, 1, 4, 0, 0, 4, 1, 1)"
        ))
        .execute()
        .await
        .unwrap();
}

/// (d2) 🔑 REVIEW WR-10. The `'UTC'` CALENDAR branch of `bucket_end_expr`,
/// executed against a server, on the table the campaign actually targets.
///
/// Every other external-tier fixture runs on `_1m` or `_1h` and takes the
/// `timestamp + N` branch; `addDays(…, 1, 'UTC')` was asserted as a string
/// only. A `_1d` candle at day start with rates at day start AND one day later:
/// the bucket end is `addDays(ts, 1, 'UTC')` = the next midnight, the ASOF is
/// strict (`rts < bend`), so the SAME day's rate must win and the +1d rate must
/// not. `3.96` here means the calendar end overshot or the strictness was lost.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn a_daily_bucket_resolves_the_calendar_bucket_end_against_the_server() {
    let db = "it_enrich_external_calendar_1d";
    let client = setup_scratch(db).await;
    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();
    seed_foo_usdc_candle_in(&client, db, "price_ohlcv_1d", DEEP_DAY_START).await;
    seed_external_rate(&client, db, DEEP_DAY_START, DEPEG_RATE).await;
    seed_external_rate(&client, db, DEEP_DAY_START + 86_400, 0.99).await;

    let mut c = cfg(db);
    c.table = "price_ohlcv_1d".to_string();
    ChEnrichmentPass::new(c).run().await.unwrap();

    let got = close_usd_in(&client, db, "price_ohlcv_1d", DEEP_DAY_START).await;
    assert!(
        (got - 4.0 * DEPEG_RATE).abs() < 1e-4,
        "a daily bucket takes ITS day's rate: expected 4 × 0.9681 = 3.8724, got {got} \
         — 3.96 means the +1d rate won (rts < bend lost, or the calendar end overshot); \
         4.0 means the statement never priced it (an execution error would have \
         surfaced as Err, so check the day-set / staleness bound)"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// (d3) 🔑 REVIEW WR-10, the `addMonths(…, 1, 'UTC')` form. A September 2020
/// monthly bucket: rates on 09-01, on 09-30 and on 10-01. The calendar end is
/// 10-01 00:00, so the 09-30 rate wins. A fixed 31-day end (`+ 2_678_400`, the
/// bug `bucket_end_expr`'s doc block describes) would land on 10-02 and select
/// the 10-01 rate instead — `3.96`, a plausible number, from the wrong month.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn a_monthly_bucket_resolves_the_calendar_month_end_against_the_server() {
    let db = "it_enrich_external_calendar_1m_month";
    let client = setup_scratch(db).await;
    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();
    // 2020-09-01 00:00 UTC; 2020-09-30 is 29 days later; 2020-10-01 is 30.
    let month_start: u32 = 1_598_918_400;
    seed_foo_usdc_candle_in(&client, db, "price_ohlcv_1M", month_start).await;
    seed_external_rate(&client, db, month_start, 0.95).await;
    seed_external_rate(&client, db, month_start + 29 * 86_400, DEPEG_RATE).await;
    seed_external_rate(&client, db, month_start + 30 * 86_400, 0.99).await;

    let mut c = cfg(db);
    c.table = "price_ohlcv_1M".to_string();
    ChEnrichmentPass::new(c).run().await.unwrap();

    let got = close_usd_in(&client, db, "price_ohlcv_1M", month_start).await;
    assert!(
        (got - 4.0 * DEPEG_RATE).abs() < 1e-4,
        "a monthly bucket is priced at the month's LAST day: expected 4 × 0.9681 = \
         3.8724, got {got} — 3.96 is the 10-01 rate (a 31-day end overshot September), \
         3.80 is the 09-01 rate (resolved at the bucket start)"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// (e) 🔑 REVIEW WR-04. Above `USDC_ORACLE_EPOCH_S` the external tier does NOT
/// run, even with a covering imported rate and no oracle reading.
///
/// The API labels every scaled USDC-quoted candle at or after the epoch
/// `oracle`. If the tier priced a post-epoch oracle miss from the import, the
/// wire would report a Reflector poll that never happened. The candle must fall
/// to the peg tier instead, where its `close_usd = close` signature reads as
/// `assumed-par` — the truth.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn external_tier_never_prices_a_candle_above_the_oracle_epoch() {
    let db = "it_enrich_external_epoch_bound";
    let client = setup_scratch(db).await;
    seed_assets_and_candles(&client, db).await;
    // 2026-03-12 01:00 UTC: the day after the epoch, with a rate for that day.
    let day_after = USDC_ORACLE_EPOCH_S + 36_000;
    let post = day_after + 3_600;
    seed_foo_usdc_candle(&client, db, post, 6.0, 0.0).await;
    seed_external_rate(&client, db, day_after, 0.90).await;

    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();

    let got = close_usd(&client, db, FOO, USDC, post).await;
    assert!(
        (got - 6.0).abs() < 1e-4,
        "above the epoch the tier must not write: expected the peg tier's 6 × $1 = 6.0, \
         got {got} — 5.4 means the import priced a candle the wire will label `oracle`"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// (f) 🔑 REVIEW WR-06. A row enriched before `close_usd` existed
/// (`volume_quote_usd = volume_quote × $1`, `close_usd = 0`) comes out with BOTH
/// USD columns from the one imported rate — never `close_usd` at 0.9681 beside a
/// `volume_quote_usd` still at par.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn external_tier_recomputes_a_half_priced_row_from_the_one_reference() {
    let db = "it_enrich_external_half_priced";
    let client = setup_scratch(db).await;
    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();
    // volume_quote_usd already at ×$1 (4.0), close_usd still 0.
    seed_foo_usdc_candle(&client, db, DEEP_TS, 4.0, 4.0).await;
    seed_external_rate(&client, db, DEEP_DAY_START, DEPEG_RATE).await;

    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();

    let c = close_usd(&client, db, FOO, USDC, DEEP_TS).await;
    let v = volume_quote_usd(&client, db, FOO, USDC, DEEP_TS).await;
    assert!(
        (c - 3.8724).abs() < 1e-4,
        "close_usd from the measured rate, got {c}"
    );
    assert!(
        (v - 3.8724).abs() < 1e-4,
        "volume_quote_usd must be recomputed from the SAME rate, got {v} — 4.0 is the \
         half-priced row: two USD figures for one candle at different rates"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

// ---- task 0268: the external-scoped reset --------------------------------

/// FOO/USDC candles carrying the peg tier's EXACT signature (`close_usd = close`,
/// `volume_quote_usd = volume_quote`) — the population task 0268 re-opens. One
/// falls on a day the imported series covers, one does not.
async fn setup_0268(db: &str, t_covered: u32, t_uncovered: u32) -> Client {
    let client = setup_scratch(db).await;
    client
        .query(&assets_insert(db, &[XLM, USDC, FOO]))
        .execute()
        .await
        .unwrap();
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) VALUES \
             ({t_covered},   {FOO}, {USDC}, 'sdex', 4,4,4,4, 1, 4, 4, 4, 4, 1,1), \
             ({t_uncovered}, {FOO}, {USDC}, 'sdex', 4,4,4,4, 1, 4, 4, 4, 4, 1,1)"
        ))
        .execute()
        .await
        .unwrap();
    client
}

fn external_reset(usdc: u64) -> UsdResetSpec {
    UsdResetSpec {
        quote_asset_id: usdc,
        not_before: 0,
        not_after: Some(prices_clickhouse::USDC_ORACLE_EPOCH_S),
        require_external_rate: true,
        require_pivot_usdc_rate: false,
    }
}

/// The par signature `close_usd = close` means "still priced at the $1 peg" —
/// for a candle that HAS a price. A dust-only candle (task 0286: `close = 0`,
/// `pf_trade_count = 0`) satisfies it as `0 = 0` on every run, before and after
/// any refill, because `close_usd` can only ever be `rate × 0`. So the campaign
/// re-opened it each time it ran, bumped its version, and never saw its pending
/// count reach zero. There is no USD close here to repair.
///
/// RED without `close > 0` beside the signature: `rows_reset = 2` and the dust
/// row comes back at `version = 3` (reset + refill).
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_external_reset_never_reopens_a_candle_that_has_no_price() {
    let db = "it_enrich_0268_dust_only";
    let (covered, uncovered) = (1_600_000_000u32, 1_600_432_000u32);
    let client = setup_0268(db, covered, uncovered).await;
    let ids = Ids::fetch(&client).await;
    seed_external_rate(&client, db, 1_599_955_200, DEPEG_RATE).await;
    seed_hourly_marker(&client, db).await;
    // The dust-only minute, on the COVERED day, its volume already priced.
    let dust = covered + 60;
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, \
              version, pf_trade_count, pf_volume, pf_price_volume) VALUES \
             ({dust}, {FOO}, {USDC}, 'sdex', 0,0,0,0, 1, 0.05, 0.05, 0, 0.05, 3, 1, 0, 0, 0)"
        ))
        .execute()
        .await
        .unwrap();

    let mut c = cfg(db);
    c.one_shot = true;
    c.usd_reset = Some(external_reset(ids.usdc));
    let stats = ChEnrichmentPass::new(c).run().await.unwrap();

    assert_eq!(
        stats.rows_reset, 1,
        "only the covered candle that HAS a price carries the peg signature"
    );
    let version: u64 = client
        .query(&format!(
            "SELECT toUInt64(version) FROM {db}.price_ohlcv_1m FINAL WHERE timestamp = {dust}"
        ))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(
        version, 1,
        "the dust-only candle must not have been rewritten"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// 🔑 **THE 157-CANDLE REGRESSION.** Task 0182's reset epoch sat 19 hours before
/// its reference market's first candle. 157 candles were zeroed, nothing could
/// refill them, and they were left publishing `close_usd = 0` — which ~130
/// unguarded `argMax(close_usd, …)` sites read as a real price of zero. That is
/// strictly worse than the wrong-but-visible number the repair set out to fix.
///
/// An epoch cannot express "a reference exists HERE". A semi-join can, and this
/// is the test that it does: two candles with identical signatures, one on a day
/// the imported series covers and one not. The covered candle is re-priced at the
/// measured rate; the uncovered one comes out EXACTLY as it went in.
/// 🔑 **A daily-only load must not reach a sub-daily table.** With only the
/// daily file loaded every hour of a covered day is priced from that day's one
/// row — the day CLOSE — and the reset is one-shot per row: it re-opens only rows
/// still carrying the $1 signature, which a row priced at the day close no longer
/// does. So loading the hourly file afterwards cannot correct those candles.
/// Measured before this gate existed: a 2023-03-11 12:00 candle repaired on a
/// daily-only load stayed at 0.96812 through an hourly load and a second pass;
/// Chainlink's 12:00 close was 0.90687439.
///
/// Daily and coarser tables resolve at the bucket END, where the daily row and
/// the 23:00 hourly row carry the same close, so they must NOT be refused.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_external_reset_refuses_a_sub_daily_table_on_a_daily_only_load() {
    let db = "it_enrich_0268_daily_only";
    let (covered, uncovered) = (1_600_000_000u32, 1_600_432_000u32);
    let client = setup_0268(db, covered, uncovered).await;
    let ids = Ids::fetch(&client).await;
    // Midnight only: exactly what the daily file writes.
    seed_external_rate(&client, db, 1_599_955_200, DEPEG_RATE).await;

    let mut c = cfg(db);
    c.one_shot = true;
    c.usd_reset = Some(external_reset(ids.usdc));
    let err = ChEnrichmentPass::new(c).run().await.unwrap_err();
    assert!(
        matches!(&err, ChEnrichError::ResetRequiresHourlyRates { table } if table == "price_ohlcv_1m"),
        "a sub-daily table on a daily-only load must be refused, got {err:?}"
    );
    // Refused BEFORE writing: the candle still carries its original value.
    let v = close_usd(&client, db, FOO, USDC, covered).await;
    assert!(
        (v - 4.0).abs() < 1e-9,
        "a refused reset must not have touched the candle, got {v}"
    );

    // The same load on a daily table is fine: nothing sub-daily is at stake.
    let mut d = cfg(db);
    d.one_shot = true;
    d.table = "price_ohlcv_1d".to_string();
    d.usd_reset = Some(external_reset(ids.usdc));
    ChEnrichmentPass::new(d)
        .run()
        .await
        .expect("a daily table must not be gated on the hourly series");

    // And once the hourly file is in, the sub-daily table proceeds.
    seed_hourly_marker(&client, db).await;
    let mut h = cfg(db);
    h.one_shot = true;
    h.usd_reset = Some(external_reset(ids.usdc));
    let stats = ChEnrichmentPass::new(h).run().await.unwrap();
    assert_eq!(
        stats.rows_reset, 1,
        "with hourly rates loaded the reset proceeds"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_external_reset_never_zeroes_a_bucket_it_cannot_refill() {
    let db = "it_enrich_0268_reset";
    let (covered, uncovered) = (1_600_000_000u32, 1_600_432_000u32);
    let client = setup_0268(db, covered, uncovered).await;
    let ids = Ids::fetch(&client).await;
    // Day start of `covered` (2020-09-13) only. `uncovered` (2020-09-18) has no row.
    seed_external_rate(&client, db, 1_599_955_200, DEPEG_RATE).await;
    seed_hourly_marker(&client, db).await;

    let mut c = cfg(db);
    c.one_shot = true;
    c.usd_reset = Some(external_reset(ids.usdc));
    let stats = ChEnrichmentPass::new(c).run().await.unwrap();

    assert_eq!(
        stats.rows_reset, 1,
        "exactly the covered candle should have been re-opened — re-opening the \
         uncovered one is the 0182 incident"
    );

    let fixed = close_usd(&client, db, FOO, USDC, covered).await;
    assert!(
        (fixed - 3.8724).abs() < 1e-4,
        "the covered candle must be re-priced at the measured rate \
         (4 x 0.9681 = 3.8724), got {fixed}"
    );

    let untouched = close_usd(&client, db, FOO, USDC, uncovered).await;
    assert!(
        (untouched - 4.0).abs() < 1e-4,
        "the uncovered candle must be EXACTLY as it was, got {untouched}. \
         0.0 is the 0182 incident reproduced: zeroed with nothing able to refill it"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// D-03: with no `external` rows loaded the tool refuses, rather than running and
/// silently doing nothing. A clean, healthy, entirely empty repair is the same
/// green all-clear that hid task 0182 for a month.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_external_reset_refuses_when_no_external_rates_are_loaded() {
    let db = "it_enrich_0268_no_rates";
    let (covered, uncovered) = (1_600_000_000u32, 1_600_432_000u32);
    let client = setup_0268(db, covered, uncovered).await;
    let ids = Ids::fetch(&client).await;
    // usd_rate deliberately left empty.

    let mut c = cfg(db);
    c.one_shot = true;
    c.usd_reset = Some(external_reset(ids.usdc));
    let err = ChEnrichmentPass::new(c).run().await.unwrap_err();

    assert!(
        matches!(err, ChEnrichError::ResetRequiresExternalRates { quote_asset_id }
                 if quote_asset_id == ids.usdc),
        "expected a refusal when 0267's series is not loaded, got {err:?}"
    );

    // And it refused BEFORE writing anything.
    for ts in [covered, uncovered] {
        let v = close_usd(&client, db, FOO, USDC, ts).await;
        assert!(
            (v - 4.0).abs() < 1e-4,
            "a refused reset must not have written anything at {ts}, got {v}"
        );
    }

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// D-06, both halves. The oracle-shadow guard counts inside
/// `[not_before, not_after)` only.
///
/// Canonical USDC has held live oracle rows since 2026-03-11. An all-time count
/// therefore refuses every reset of the 2020-2025 history those rows cannot
/// reach — a guard applied where its own premise is false. Bounded below them,
/// the reset RUNS. Move a single oracle row inside the window and it is refused
/// again, because there the premise holds: the oracle tier runs first, wins, and
/// would re-apply the very value the reset removed.
/// 🔑 REVIEW WR-09. A canonical USDC reading in `oracle_prices` BELOW the epoch
/// refuses the 0268 mode even when it sits below `--reset-not-before` — where
/// the oracle-shadow guard's window does not reach but the external tier's
/// candidate set does. Nothing is written.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_external_reset_refuses_a_pre_epoch_oracle_reading_below_its_own_window() {
    let db = "it_enrich_0268_pre_epoch_oracle";
    let client = setup_scratch(db).await;
    let ids = Ids::fetch(&client).await;
    seed_assets_and_candles(&client, db).await;
    seed_external_rate(&client, db, DEEP_DAY_START, DEPEG_RATE).await;
    seed_hourly_marker(&client, db).await;
    // A Reflector reading for USDC a year BEFORE the reset's lower bound and
    // far below the epoch: invisible to the windowed shadow guard.
    let reading = DEEP_DAY_START - 365 * 86_400;
    client
        .query(&format!(
            "INSERT INTO {db}.oracle_prices (timestamp, asset_id, oracle_name, price_usd, raw_data) \
             VALUES ({reading}, {USDC}, 'reflector', 1.0, '{{}}')"
        ))
        .execute()
        .await
        .unwrap();

    let mut c = cfg(db);
    c.one_shot = true;
    c.usd_reset = Some(UsdResetSpec {
        quote_asset_id: ids.usdc,
        not_before: DEEP_DAY_START,
        not_after: Some(USDC_ORACLE_EPOCH_S),
        require_external_rate: true,
        require_pivot_usdc_rate: false,
    });
    let err = ChEnrichmentPass::new(c).run().await.unwrap_err();
    assert!(
        matches!(
            err,
            ChEnrichError::ResetBlockedByPreEpochOracleRows {
                quote_asset_id,
                rows: 1,
                ..
            } if quote_asset_id == ids.usdc
        ),
        "expected the pre-epoch oracle refusal, got {err:?}"
    );
    // Refused before writing: the deep fixture candle is untouched.
    let v = close_usd(&client, db, FOO, USDC, DEEP_TS).await;
    assert!(
        (v - 0.0).abs() < 1e-9,
        "a refused reset must not have written anything, got {v}"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_bounded_usd_reset_is_not_refused_by_oracle_rows_above_its_window() {
    let db = "it_enrich_0268_bounded_guard";
    let (covered, uncovered) = (1_600_000_000u32, 1_600_432_000u32);
    let client = setup_0268(db, covered, uncovered).await;
    let ids = Ids::fetch(&client).await;
    seed_external_rate(&client, db, 1_599_955_200, DEPEG_RATE).await;
    seed_hourly_marker(&client, db).await;

    // A live USDC oracle row ABOVE the reset's upper bound — prod's actual shape.
    let above = prices_clickhouse::USDC_ORACLE_EPOCH_S + 3_600;
    client
        .query(&format!(
            "INSERT INTO {db}.oracle_prices (timestamp, asset_id, oracle_name, price_usd, raw_data) \
             VALUES ({above}, {USDC}, 'reflector', 1.0001, '{{}}')"
        ))
        .execute()
        .await
        .unwrap();

    let mut c = cfg(db);
    c.one_shot = true;
    c.usd_reset = Some(external_reset(ids.usdc));
    let stats = ChEnrichmentPass::new(c).run().await.unwrap();
    assert_eq!(
        stats.rows_reset, 1,
        "an oracle row above the window must not refuse a reset below it"
    );

    // Now one INSIDE the window: the premise holds again, so it must refuse.
    client
        .query(&format!(
            "INSERT INTO {db}.oracle_prices (timestamp, asset_id, oracle_name, price_usd, raw_data) \
             VALUES ({covered}, {USDC}, 'reflector', 1.0001, '{{}}')"
        ))
        .execute()
        .await
        .unwrap();

    let mut c2 = cfg(db);
    c2.one_shot = true;
    c2.usd_reset = Some(external_reset(ids.usdc));
    let err = ChEnrichmentPass::new(c2).run().await.unwrap_err();
    assert!(
        matches!(err, ChEnrichError::ResetBlockedByOracleRows { quote_asset_id, .. }
                 if quote_asset_id == ids.usdc),
        "an oracle row inside the window must still refuse, got {err:?}"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// The reset obeys `time_window` (the 0111/0114 partition bound), so the repair
/// driver's month-at-a-time walk stays month-at-a-time. A reset that leaked past
/// its window would discard values in months the operator never snapshotted, and
/// the rollback point would not cover them.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_external_reset_touches_only_the_bounded_month() {
    let db = "it_enrich_0268_month_bound";
    // 2020-09-13 and 2020-10-02 — different monthly partitions, both covered by
    // an imported rate, so the ONLY thing that can separate them is the window.
    let (sep, oct) = (1_600_000_000u32, 1_601_600_000u32);
    let client = setup_0268(db, sep, oct).await;
    let ids = Ids::fetch(&client).await;
    seed_external_rate(&client, db, 1_599_955_200, DEPEG_RATE).await;
    seed_external_rate(&client, db, 1_601_596_800, DEPEG_RATE).await;
    seed_hourly_marker(&client, db).await;

    let mut c = cfg(db);
    c.one_shot = true;
    c.usd_reset = Some(external_reset(ids.usdc));
    // [2020-09-01, 2020-10-01)
    c.time_window = Some((1_598_918_400, 1_601_510_400));
    let stats = ChEnrichmentPass::new(c).run().await.unwrap();

    assert_eq!(
        stats.rows_reset, 1,
        "only September's candle is in the window"
    );
    let s = close_usd(&client, db, FOO, USDC, sep).await;
    assert!((s - 3.8724).abs() < 1e-4, "September re-priced, got {s}");
    let o = close_usd(&client, db, FOO, USDC, oct).await;
    assert!(
        (o - 4.0).abs() < 1e-4,
        "October is outside the window and must be untouched, got {o}"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

// ---- task 0228: the pivot scales by the measured USDC/USD rate -------------

// 2023-03-11 00:00 UTC — the day canonical USDC closed at 0.9681, and the day
// the whole 0228 campaign is falsified against.
const DEPEG_DAY: u32 = 1_678_492_800;
// XLM's stored close against USDC on that day, from the phase-0 measurement.
const XLM_USDC_CLOSE: f64 = 0.0588;
// A FOO/XLM candle's close on the same day. Its unscaled USD value is
// 10 × 0.0588 = 0.588; scaled it is 0.588 × 0.9681 = 0.5692428, i.e. 3.19% below.
const FOO_XLM_CLOSE: f64 = 10.0;

/// Seed a 2023-03-11 XLM/USDC reference candle and a FOO/XLM pivot subject into
/// `table`, both at `ts`, and return the scratch client.
async fn setup_0228_pivot(db: &str, table: &str, ts: u32) -> Client {
    let client = setup_scratch(db).await;
    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();
    client
        .query(&format!(
            "INSERT INTO {db}.{table} \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) VALUES \
             ({ts}, {XLM}, {USDC}, 'sdex',    {XLM_USDC_CLOSE},{XLM_USDC_CLOSE},{XLM_USDC_CLOSE},{XLM_USDC_CLOSE}, \
              1000,58.8,0,0,{XLM_USDC_CLOSE},1,1), \
             ({ts},{FOO}, {XLM}, 'phoenix', {FOO_XLM_CLOSE},{FOO_XLM_CLOSE},{FOO_XLM_CLOSE},{FOO_XLM_CLOSE}, \
              5,50,0,0,{FOO_XLM_CLOSE},1,1)"
        ))
        .execute()
        .await
        .unwrap();
    client
}

/// Read `close_usd` of the FOO/XLM pivot subject from any candle table.
async fn pivot_close_usd_in(client: &Client, db: &str, table: &str, ts: u32) -> f64 {
    client
        .query(&format!(
            "SELECT toFloat64(close_usd) FROM {db}.{table} FINAL \
             WHERE asset_id = {FOO} AND quote_asset_id = {XLM} AND timestamp = ?"
        ))
        .bind(ts)
        .fetch_one::<f64>()
        .await
        .unwrap()
}

/// 🔑 **THE 0228 FALSIFIER.** An XLM-quoted candle on 2023-03-11 must come out
/// ≈3.19% BELOW what the pre-0228 statement stored, because `ref_usd` is a price
/// in USDC and USDC closed at 0.9681 that day — not at a dollar.
///
/// Run on `_1d` (the calendar `addDays` branch of `bucket_end_expr`) and on `_1h`
/// (the fixed-width branch), because the two resolve the rate through different
/// expressions and only executing both proves the bucket end is right on each.
///
/// `0.588` here is the defect: it means the rate leg never applied and the stored
/// value is still denominated in USDC while wearing a dollar column name.
/// `0.0` means the rate was not found at all, which is the 0182 class of failure.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn a_pivot_leg_is_scaled_by_the_measured_usdc_rate_on_the_depeg_day() {
    for (table, ts) in [
        ("price_ohlcv_1d", DEPEG_DAY),
        ("price_ohlcv_1h", DEPEG_DAY + 12 * 3_600),
    ] {
        let db = &format!("it_enrich_0228_depeg_{}", table.replace("price_ohlcv_", ""));
        let client = setup_0228_pivot(db, table, ts).await;
        seed_external_rate(&client, db, DEPEG_DAY, DEPEG_RATE).await;

        let mut c = cfg(db);
        c.table = table.to_string();
        ChEnrichmentPass::new(c).run().await.unwrap();

        let unscaled = FOO_XLM_CLOSE * XLM_USDC_CLOSE;
        let expected = unscaled * DEPEG_RATE;
        let got = pivot_close_usd_in(&client, db, table, ts).await;
        assert!(
            (got - expected).abs() < 1e-6,
            "{table}: the pivot must scale by the measured USDC/USD rate — expected \
             {FOO_XLM_CLOSE} × {XLM_USDC_CLOSE} × {DEPEG_RATE} = {expected}, got {got}. \
             {unscaled} means the rate leg never applied (the 0228 defect); 0 means \
             no rate was found for the bucket at all."
        );
        // The stated acceptance figure, asserted as a figure and not as prose.
        let shortfall = (unscaled - got) / unscaled;
        assert!(
            (shortfall - 0.0319).abs() < 1e-3,
            "{table}: expected ≈3.19% below the unscaled value, got {:.4}%",
            shortfall * 100.0
        );

        client
            .query(&format!("DROP DATABASE {db}"))
            .execute()
            .await
            .unwrap();
    }
}

/// A valid ORACLE reading wins the bucket outright, even against an `external`
/// row stamped later — the same preference `views.sql`'s rank-first tuple and
/// `queries_ch::peg_series_sql`'s `multiIf` apply, so the write path and the two
/// read surfaces cannot disagree on a bucket that holds both.
///
/// The two rates are far apart on purpose: recency alone would pick the import.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn a_pivot_leg_prefers_the_oracle_rate_over_the_external_rate() {
    let db = "it_enrich_0228_oracle_wins";
    let client = setup_0228_pivot(db, "price_ohlcv_1d", DEPEG_DAY).await;
    // The oracle says 0.95 at day start; the import says 0.9681 an hour LATER.
    let usdc = ("credit", "USDC", USDC_ISSUER, "");
    seed_usd_rate(&client, db, usdc, (DEPEG_DAY, 0.95, "oracle"), 1).await;
    seed_external_rate(&client, db, DEPEG_DAY + 3_600, DEPEG_RATE).await;

    let mut c = cfg(db);
    c.table = "price_ohlcv_1d".to_string();
    ChEnrichmentPass::new(c).run().await.unwrap();

    let expected = FOO_XLM_CLOSE * XLM_USDC_CLOSE * 0.95;
    let got = pivot_close_usd_in(&client, db, "price_ohlcv_1d", DEPEG_DAY).await;
    assert!(
        (got - expected).abs() < 1e-6,
        "the oracle rate must win outright: expected {expected}, got {got}. \
         {} would mean the NEWER external row was taken, i.e. the preference \
         collapsed to recency.",
        FOO_XLM_CLOSE * XLM_USDC_CLOSE * DEPEG_RATE
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// 🔑 **NO RATE, NO WRITE.** A pivot leg whose bucket has no USDC/USD rate in
/// window is left at `close_usd = 0` — never written as `0 × close`, and never
/// written at the raw USDC-denominated vwap.
///
/// Both halves matter. Writing zero would publish an ambiguous value to ~130
/// unguarded `argMax(close_usd, …)` sites; writing the unscaled vwap is the 0228
/// defect itself. And the row must stay a CANDIDATE, which the second pass here
/// proves: that is the premise the campaign's reset rests on — a bucket the pivot
/// cannot price is one the reset must never re-open.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn a_pivot_leg_with_no_usdc_rate_in_window_is_left_unpriced() {
    let db = "it_enrich_0228_no_rate";
    let client = setup_0228_pivot(db, "price_ohlcv_1d", DEPEG_DAY).await;
    // 200 days early — far outside the derived one-day staleness bound.
    seed_external_rate(&client, db, DEPEG_DAY - 200 * 86_400, DEPEG_RATE).await;

    let mut c = cfg(db);
    c.table = "price_ohlcv_1d".to_string();
    ChEnrichmentPass::new(c.clone()).run().await.unwrap();

    let got = pivot_close_usd_in(&client, db, "price_ohlcv_1d", DEPEG_DAY).await;
    assert_eq!(
        got,
        0.0,
        "with no USDC rate in window the pivot must leave the row unpriced, got \
         {got} — {} would be the unscaled USDC-denominated value this task exists \
         to stop storing",
        FOO_XLM_CLOSE * XLM_USDC_CLOSE
    );

    // Still a candidate: seed the rate and a later pass prices it.
    seed_external_rate(&client, db, DEPEG_DAY, DEPEG_RATE).await;
    ChEnrichmentPass::new(c).run().await.unwrap();
    let after = pivot_close_usd_in(&client, db, "price_ohlcv_1d", DEPEG_DAY).await;
    assert!(
        (after - FOO_XLM_CLOSE * XLM_USDC_CLOSE * DEPEG_RATE).abs() < 1e-6,
        "an unpriced row must remain a candidate for a later pass, got {after}"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

// ---- task 0228: the pivot-leg reset mode -----------------------------------

/// The 0228 fixture: a FOO/XLM pivot leg already carrying its UNSCALED value
/// (`close × ref_vwap`, the 0228 defect) on two days — one the imported USDC
/// series covers, one it does not — with an XLM/USDC reference candle for each so
/// the ONLY thing separating them is the rate.
///
/// `price_ohlcv_1h` deliberately: a sub-daily coarse table, which is where the
/// 0268 mode needs its hourly-rates gate and this one does not (a pivoted row
/// leaves no par signature, so its repair can be redone).
async fn setup_0228_reset(db: &str, covered: u32, uncovered: u32) -> Client {
    let client = setup_scratch(db).await;
    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();
    let stored = FOO_XLM_CLOSE * XLM_USDC_CLOSE;
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1h \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) VALUES \
             ({covered},   {XLM}, {USDC}, 'sdex',    {XLM_USDC_CLOSE},{XLM_USDC_CLOSE},{XLM_USDC_CLOSE},{XLM_USDC_CLOSE}, 1000,58.8,0,0,{XLM_USDC_CLOSE},1,1), \
             ({uncovered}, {XLM}, {USDC}, 'sdex',    {XLM_USDC_CLOSE},{XLM_USDC_CLOSE},{XLM_USDC_CLOSE},{XLM_USDC_CLOSE}, 1000,58.8,0,0,{XLM_USDC_CLOSE},1,1), \
             ({covered},  {FOO}, {XLM}, 'phoenix', {FOO_XLM_CLOSE},{FOO_XLM_CLOSE},{FOO_XLM_CLOSE},{FOO_XLM_CLOSE}, 5,50,2.94,{stored},{FOO_XLM_CLOSE},1,1), \
             ({uncovered},{FOO}, {XLM}, 'phoenix', {FOO_XLM_CLOSE},{FOO_XLM_CLOSE},{FOO_XLM_CLOSE},{FOO_XLM_CLOSE}, 5,50,2.94,{stored},{FOO_XLM_CLOSE},1,1)"
        ))
        .execute()
        .await
        .unwrap();
    client
}

/// The first XLM/USDC reference candle in [`setup_0228_reset`] (its `covered`
/// argument everywhere) and in the pivot ITs' own fixtures (`with_ref`): 12:00
/// on the depeg day. Lore 0208: a pivot-leg reset epoch below it is now refused
/// (`ResetEpochBelowReference`), so every `pivot_reset` names this, not a day
/// before the depeg.
const PIVOT_FIRST_REF: u32 = DEPEG_DAY + 43_200;

/// A 0228-shaped spec over the fixture above: XLM's quote leg, bounded above by
/// the oracle epoch, and only where the imported series can refill.
fn pivot_reset(xlm: u64, not_before: u32) -> UsdResetSpec {
    UsdResetSpec {
        quote_asset_id: xlm,
        not_before,
        not_after: Some(USDC_ORACLE_EPOCH_S),
        require_external_rate: false,
        require_pivot_usdc_rate: true,
    }
}

/// `close_usd` and `version` of the FOO/XLM subject in `price_ohlcv_1h`.
async fn pivot_subject_1h(client: &Client, db: &str, ts: u32) -> (f64, u64) {
    client
        .query(&format!(
            "SELECT toFloat64(close_usd), toUInt64(version) FROM {db}.price_ohlcv_1h FINAL \
             WHERE asset_id = {FOO} AND quote_asset_id = {XLM} AND timestamp = ?"
        ))
        .bind(ts)
        .fetch_one::<(f64, u64)>()
        .await
        .unwrap()
}

/// The mirror image of `an_external_reset_refuses_a_quote_leg_that_is_not_canonical_usdc`.
///
/// Canonical USDC passes `assert_reset_target_is_priceable` — the peg and
/// external tiers can price it — so without this gate
/// `--reset-quote-asset-id <USDC> --reset-require-pivot-usdc-rate` would zero
/// USDC-quoted rows that no PIVOT pass ever touches, and the peg tier would write
/// $1 back over the lot. The error names the 0268 mode, because that mistake has
/// an exact right answer.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_pivot_reset_refuses_the_canonical_usdc_leg() {
    let db = "it_enrich_0228_usdc_leg";
    let (covered, uncovered) = (DEPEG_DAY + 43_200, DEPEG_DAY + 5 * 86_400 + 43_200);
    let client = setup_0228_reset(db, covered, uncovered).await;
    let ids = Ids::fetch(&client).await;
    seed_external_rate(&client, db, DEPEG_DAY, DEPEG_RATE).await;

    let mut c = cfg(db);
    c.table = "price_ohlcv_1h".to_string();
    c.one_shot = true;
    c.usd_reset = Some(UsdResetSpec {
        // Canonical USDC: priceable, so the priceability gate passes it, and
        // no pivot pass can refill it.
        quote_asset_id: ids.usdc,
        ..pivot_reset(ids.xlm, PIVOT_FIRST_REF)
    });
    let err = ChEnrichmentPass::new(c).run().await.unwrap_err();
    assert!(
        matches!(err, ChEnrichError::ResetPivotRateLegIsNotAPivotReference { quote_asset_id, .. }
                 if quote_asset_id == ids.usdc),
        "the pivot mode must refuse canonical USDC, got {err:?}"
    );
    let msg = err.to_string();
    assert!(
        msg.contains("--reset-require-external-rate"),
        "the refusal must name the mode that DOES fit this leg: {msg}"
    );
    // A refused reset writes nothing.
    let (v, _) = pivot_subject_1h(&client, db, covered).await;
    assert!((v - FOO_XLM_CLOSE * XLM_USDC_CLOSE).abs() < 1e-6, "got {v}");

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// The existing oracle-shadow guard, which the new mode reuses unchanged: the
/// oracle tier runs first and wins, so resetting while `oracle_prices` holds a
/// reading for the leg inside the span would re-apply the very rate the reset
/// exists to replace — and relabel it `method = 'oracle'`.
///
/// ⚠️ This is the campaign's likeliest real blocker, not a hypothetical: XLM has
/// held Reflector readings since 2026-03-11, and `--reset-not-after` defaults to
/// 14:00 that day. Any XLM reading stamped earlier that day refuses the entire
/// campaign, for every table and every month. Appendix C's precondition 5 is the
/// query that finds out before the operator starts.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_pivot_reset_refuses_an_oracle_shadowed_span() {
    let db = "it_enrich_0228_oracle_shadow";
    let (covered, uncovered) = (DEPEG_DAY + 43_200, DEPEG_DAY + 5 * 86_400 + 43_200);
    let client = setup_0228_reset(db, covered, uncovered).await;
    let ids = Ids::fetch(&client).await;
    seed_external_rate(&client, db, DEPEG_DAY, DEPEG_RATE).await;
    // One Reflector reading for XLM inside the reset's own window.
    client
        .query(&format!(
            "INSERT INTO {db}.oracle_prices (timestamp, asset_id, oracle_name, price_usd, raw_data) \
             VALUES ({covered}, {XLM}, 'reflector', 0.0588, '{{}}')"
        ))
        .execute()
        .await
        .unwrap();

    let mut c = cfg(db);
    c.table = "price_ohlcv_1h".to_string();
    c.one_shot = true;
    c.usd_reset = Some(pivot_reset(ids.xlm, PIVOT_FIRST_REF));
    let err = ChEnrichmentPass::new(c).run().await.unwrap_err();
    assert!(
        matches!(err, ChEnrichError::ResetBlockedByOracleRows { quote_asset_id, rows, .. }
                 if quote_asset_id == ids.xlm && rows == 1),
        "an oracle-shadowed span must refuse the pivot reset, got {err:?}"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// Zero `external` USDC rows is an ERROR, never a warning. With an empty day-set
/// the predicate matches nothing, so the campaign would report a clean, healthy,
/// entirely empty repair — the same green all-clear that hid task 0182 for a
/// month.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_pivot_reset_refuses_when_no_external_rates_are_loaded() {
    let db = "it_enrich_0228_no_rates";
    let (covered, uncovered) = (DEPEG_DAY + 43_200, DEPEG_DAY + 5 * 86_400 + 43_200);
    let client = setup_0228_reset(db, covered, uncovered).await;
    let ids = Ids::fetch(&client).await;
    // Deliberately no seed_external_rate call.

    let mut c = cfg(db);
    c.table = "price_ohlcv_1h".to_string();
    c.one_shot = true;
    c.usd_reset = Some(pivot_reset(ids.xlm, PIVOT_FIRST_REF));
    let err = ChEnrichmentPass::new(c).run().await.unwrap_err();
    assert!(
        matches!(err, ChEnrichError::ResetRequiresExternalRates { quote_asset_id }
                 if quote_asset_id == ids.xlm),
        "an unloaded 0267 series must refuse the pivot reset, got {err:?}"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// The refusal above, reached through the REPAIR DRIVER — which is how the
/// operator actually runs a reset (`coarse-repair`), and where it was not
/// reached at all until the 0228 prove run: the day-set predicate is part of the
/// driver's month enumeration, so with no `external` rows loaded the driver
/// found zero months, never built a pass, and exited green with "0 month(s)" —
/// while `--help` and the runbook promised `ResetRequiresExternalRates`. The
/// driver now runs the check BEFORE enumerating months, dry run included, so
/// the promise is kept from the first invocation.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_repair_driver_refuses_an_unloaded_series_before_enumerating_months() {
    let db = "it_enrich_0228_driver_no_rates";
    let (covered, uncovered) = (DEPEG_DAY + 43_200, DEPEG_DAY + 5 * 86_400 + 43_200);
    let client = setup_0228_reset(db, covered, uncovered).await;
    let ids = Ids::fetch(&client).await;
    // Deliberately no seed_external_rate call.

    let mut enrich = cfg(db);
    enrich.table = "price_ohlcv_1h".to_string();
    enrich.usd_reset = Some(pivot_reset(ids.xlm, PIVOT_FIRST_REF));
    let driver = |dry_run: bool| {
        CoarseRepairDriver::with_client(
            client.clone(),
            CoarseRepairConfig {
                enrich: enrich.clone(),
                start_month: 202_001,
                end_month: 202_603,
                snapshot: false,
                dry_run,
                one_shot: true,
                deadline: None,
            },
        )
    };

    // Both the rehearsal and the real run refuse — a dry run that accepts what
    // the real run refuses is a rehearsal of nothing (0228 review, WR-01).
    for dry_run in [true, false] {
        let err = driver(dry_run).run().await.unwrap_err();
        assert!(
            matches!(err, ChEnrichError::ResetRequiresExternalRates { quote_asset_id }
                     if quote_asset_id == ids.xlm),
            "dry_run={dry_run}: an unloaded 0267 series must refuse the driver, got {err:?}"
        );
    }
    // A refused run writes nothing.
    let (v, ver) = pivot_subject_1h(&client, db, covered).await;
    assert!(
        (v - FOO_XLM_CLOSE * XLM_USDC_CLOSE).abs() < 1e-6 && ver == 1,
        "got {v} v{ver}"
    );

    // The same driver, once the series is loaded, enumerates the month and runs.
    seed_external_rate(&client, db, DEPEG_DAY, DEPEG_RATE).await;
    let summary = driver(false).run().await.unwrap();
    assert_eq!(summary.months.len(), 1, "{summary:?}");
    let (v, ver) = pivot_subject_1h(&client, db, covered).await;
    assert!(
        (v - FOO_XLM_CLOSE * XLM_USDC_CLOSE * DEPEG_RATE).abs() < 1e-6 && ver == 3,
        "got {v} v{ver}"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// 0228 review finding 2. The pivot only runs when canonical USDC resolves in
/// `prices.assets` (`plan_peg_pivot_step` needs its `asset_id` for the
/// reference market), but the pivot-leg gate used to check `pivot_ids()` alone,
/// and the no-rates gate checks `usd_rate` by IDENTITY, not by `asset_id`. So
/// with the rates loaded and USDC missing from `assets`, every gate passed, the
/// reset zeroed the XLM leg, and no pivot ever refilled it — task 0182's
/// incident with a different missing piece.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_pivot_reset_refuses_when_canonical_usdc_is_not_a_tracked_asset() {
    let db = "it_enrich_0228_no_usdc_asset";
    let (covered, uncovered) = (DEPEG_DAY + 43_200, DEPEG_DAY + 5 * 86_400 + 43_200);
    let client = setup_0228_reset(db, covered, uncovered).await;
    let ids = Ids::fetch(&client).await;
    seed_external_rate(&client, db, DEPEG_DAY, DEPEG_RATE).await;
    // Everything but canonical USDC stays registered.
    client
        .query(&format!("TRUNCATE TABLE {db}.assets"))
        .execute()
        .await
        .unwrap();
    client
        .query(&assets_insert(db, &[XLM, FOO]))
        .execute()
        .await
        .unwrap();

    let mut c = cfg(db);
    c.table = "price_ohlcv_1h".to_string();
    c.one_shot = true;
    c.usd_reset = Some(pivot_reset(ids.xlm, PIVOT_FIRST_REF));
    let err = ChEnrichmentPass::new(c).run().await.unwrap_err();
    assert!(
        matches!(
            err,
            ChEnrichError::ResetPivotRateLegIsNotAPivotReference {
                quote_asset_id,
                usdc_id: 0,
                ..
            } if quote_asset_id == ids.xlm
        ),
        "with canonical USDC untracked no pivot can refill the leg, got {err:?}"
    );
    assert!(
        err.to_string().contains("not in prices.assets"),
        "the refusal must say USDC is the missing piece: {err}"
    );
    let (v, ver) = pivot_subject_1h(&client, db, covered).await;
    assert!(
        (v - FOO_XLM_CLOSE * XLM_USDC_CLOSE).abs() < 1e-6 && ver == 1,
        "got {v} v{ver}"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// 0228 review finding 3, and its 0268 twin. The two leg refusals —
/// `ResetPivotRateLegIsNotAPivotReference` and `ResetExternalRateLegIsNotUsdc`
/// — lived only in the per-month pass, which a dry run never builds. So a dry
/// run over the WRONG leg listed candidate months and ended green, and only the
/// real run refused, after freezing that month's partition. The driver now runs
/// both before enumerating months: the rehearsal refuses what the real run
/// refuses (WR-01's rule).
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn a_dry_run_refuses_the_wrong_leg_for_either_rate_gated_mode() {
    let db = "it_enrich_0228_dry_run_leg";
    let (covered, uncovered) = (DEPEG_DAY + 43_200, DEPEG_DAY + 5 * 86_400 + 43_200);
    let client = setup_0228_reset(db, covered, uncovered).await;
    let ids = Ids::fetch(&client).await;
    seed_external_rate(&client, db, DEPEG_DAY, DEPEG_RATE).await;

    let dry = |spec: UsdResetSpec| {
        let mut enrich = cfg(db);
        enrich.table = "price_ohlcv_1h".to_string();
        enrich.usd_reset = Some(spec);
        CoarseRepairDriver::with_client(
            client.clone(),
            CoarseRepairConfig {
                enrich,
                start_month: 202_001,
                end_month: 202_603,
                snapshot: true,
                dry_run: true,
                one_shot: true,
                deadline: None,
            },
        )
    };

    // The pivot mode on canonical USDC.
    let err = dry(UsdResetSpec {
        quote_asset_id: ids.usdc,
        ..pivot_reset(ids.xlm, PIVOT_FIRST_REF)
    })
    .run()
    .await
    .unwrap_err();
    assert!(
        matches!(
            err,
            ChEnrichError::ResetPivotRateLegIsNotAPivotReference {
                quote_asset_id,
                ..
            } if quote_asset_id == ids.usdc
        ),
        "a dry run of the pivot mode on USDC must refuse, got {err:?}"
    );

    // The external mode on the XLM leg.
    let err = dry(UsdResetSpec {
        quote_asset_id: ids.xlm,
        require_external_rate: true,
        require_pivot_usdc_rate: false,
        ..pivot_reset(ids.xlm, PIVOT_FIRST_REF)
    })
    .run()
    .await
    .unwrap_err();
    assert!(
        matches!(
            err,
            ChEnrichError::ResetExternalRateLegIsNotUsdc {
                quote_asset_id,
                ..
            } if quote_asset_id == ids.xlm
        ),
        "a dry run of the external mode on XLM must refuse, got {err:?}"
    );

    // The right leg still rehearses: one candidate month, nothing written.
    let summary = dry(pivot_reset(ids.xlm, PIVOT_FIRST_REF))
        .run()
        .await
        .unwrap();
    assert_eq!(summary.months.len(), 1, "{summary:?}");
    let (v, ver) = pivot_subject_1h(&client, db, covered).await;
    assert!(
        (v - FOO_XLM_CLOSE * XLM_USDC_CLOSE).abs() < 1e-6 && ver == 1,
        "got {v} v{ver}"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// 0228 review round 2, finding 2. Hoisting the two LEG refusals left four more
/// that a dry run still never reached, because they lived only in `reset_step`
/// and a dry run never builds a pass: the oracle-shadow guard and the
/// pricing-path guard (every spec), and the hourly-series and pre-epoch-oracle
/// guards (the 0268 mode). The oracle-shadow one is the refusal Appendix C's
/// precondition 5 calls the campaign's likeliest blocker — so the rehearsal
/// passed and the real run refused, on exactly the case the operator was most
/// likely to hit. Every month-independent refusal now runs in the driver before
/// any month is enumerated, dry run included, through ONE list that
/// `reset_step` runs too. That list includes the plain-mode leg refusal (task
/// 0208 review WR-04): a plain reset of the XLM leg is refused by the rehearsal
/// as `ResetPlainModeOnPivotLeg`, ahead of the oracle-shadow refusal (review
/// CR-01).
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn a_dry_run_refuses_every_month_independent_refusal_the_real_run_would() {
    let db = "it_enrich_0228_dry_run_all";
    let (covered, uncovered) = (DEPEG_DAY + 43_200, DEPEG_DAY + 5 * 86_400 + 43_200);
    let client = setup_0228_reset(db, covered, uncovered).await;
    let ids = Ids::fetch(&client).await;
    seed_external_rate(&client, db, DEPEG_DAY, DEPEG_RATE).await;

    let dry = |spec: UsdResetSpec| {
        let mut enrich = cfg(db);
        enrich.table = "price_ohlcv_1h".to_string();
        enrich.usd_reset = Some(spec);
        CoarseRepairDriver::with_client(
            client.clone(),
            CoarseRepairConfig {
                enrich,
                start_month: 202_001,
                end_month: 202_603,
                snapshot: true,
                dry_run: true,
                one_shot: true,
                deadline: None,
            },
        )
    };

    // A leg that no tier can price (asset_id 99 is not in `assets` at all), on
    // the plain 0182-shaped reset — the one spec neither leg guard covers.
    let err = dry(UsdResetSpec {
        quote_asset_id: 99,
        require_pivot_usdc_rate: false,
        ..pivot_reset(ids.xlm, PIVOT_FIRST_REF)
    })
    .run()
    .await
    .unwrap_err();
    assert!(
        matches!(
            err,
            ChEnrichError::ResetTargetHasNoPricingPath {
                quote_asset_id: 99,
                ..
            }
        ),
        "a dry run over an unpriceable leg must refuse, got {err:?}"
    );

    // The 0268 mode on a sub-daily table with only the DAILY series loaded.
    let err = dry(UsdResetSpec {
        quote_asset_id: ids.usdc,
        require_external_rate: true,
        require_pivot_usdc_rate: false,
        ..pivot_reset(ids.xlm, PIVOT_FIRST_REF)
    })
    .run()
    .await
    .unwrap_err();
    assert!(
        matches!(err, ChEnrichError::ResetRequiresHourlyRates { ref table } if table == "price_ohlcv_1h"),
        "a dry run of the external mode on _1h without hourly rates must refuse, got {err:?}"
    );

    // One Reflector reading for XLM inside the reset's own window: the
    // oracle-shadow guard, precondition 5.
    client
        .query(&format!(
            "INSERT INTO {db}.oracle_prices (timestamp, asset_id, oracle_name, price_usd, raw_data) \
             VALUES ({covered}, {XLM}, 'reflector', 0.0588, '{{}}')"
        ))
        .execute()
        .await
        .unwrap();

    // The plain 0182 mode on the XLM (pivot) leg (task 0208 review WR-04),
    // WITH that reading in its window: the rehearsal reports the wrong mode,
    // not the oracle rows, so the operator is never told to purge a polled
    // leg for a spec that is refused anyway.
    let err = dry(UsdResetSpec {
        require_pivot_usdc_rate: false,
        ..pivot_reset(ids.xlm, PIVOT_FIRST_REF)
    })
    .run()
    .await
    .unwrap_err();
    assert!(
        matches!(
            err,
            ChEnrichError::ResetPlainModeOnPivotLeg { quote_asset_id } if quote_asset_id == ids.xlm
        ),
        "a dry run of the plain mode on the XLM leg must refuse as \
         ResetPlainModeOnPivotLeg even with an XLM oracle reading in its \
         window, got {err:?}"
    );

    // The 0228 mode over the same span: the oracle-shadow refusal.
    let err = dry(pivot_reset(ids.xlm, PIVOT_FIRST_REF))
        .run()
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            ChEnrichError::ResetBlockedByOracleRows {
                quote_asset_id,
                rows: 1,
                ..
            } if quote_asset_id == ids.xlm
        ),
        "a dry run over an oracle-shadowed span must refuse, got {err:?}"
    );

    // Nothing was written by any of the refused rehearsals.
    let (v, ver) = pivot_subject_1h(&client, db, covered).await;
    assert!(
        (v - FOO_XLM_CLOSE * XLM_USDC_CLOSE).abs() < 1e-6 && ver == 1,
        "got {v} v{ver}"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// 🔑 **RE-OPENS NOTHING THE SAME PASS CANNOT REFILL.** The day the imported
/// series does not cover keeps its stored value; only the covered day is
/// re-priced.
///
/// This is the 157-candle lesson of task 0182 as a predicate. Both days carry an
/// XLM/USDC reference candle, so the reference is NOT what separates them — the
/// rate is, which is what the day-set predicate is for.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_pivot_reset_never_zeroes_a_bucket_it_cannot_refill() {
    let db = "it_enrich_0228_uncovered";
    let (covered, uncovered) = (DEPEG_DAY + 43_200, DEPEG_DAY + 5 * 86_400 + 43_200);
    let client = setup_0228_reset(db, covered, uncovered).await;
    let ids = Ids::fetch(&client).await;
    seed_external_rate(&client, db, DEPEG_DAY, DEPEG_RATE).await;

    let mut c = cfg(db);
    c.table = "price_ohlcv_1h".to_string();
    c.one_shot = true;
    c.usd_reset = Some(pivot_reset(ids.xlm, PIVOT_FIRST_REF));
    let stats = ChEnrichmentPass::new(c).run().await.unwrap();

    assert_eq!(
        stats.rows_reset, 1,
        "only the covered day may be re-opened — the uncovered one has no rate \
         to refill it with, and zeroing it would strand it at 0"
    );

    let stored = FOO_XLM_CLOSE * XLM_USDC_CLOSE;
    let (fixed, _) = pivot_subject_1h(&client, db, covered).await;
    assert!(
        (fixed - stored * DEPEG_RATE).abs() < 1e-6,
        "the covered day must be re-priced at the measured rate ({}), got {fixed}",
        stored * DEPEG_RATE
    );
    let (kept, _) = pivot_subject_1h(&client, db, uncovered).await;
    assert!(
        (kept - stored).abs() < 1e-6,
        "the uncovered day must keep its stored value, got {kept}. 0.0 means it \
         was re-opened and not refilled, which is worse than the defect."
    );

    // Both USD columns come from the one reference, or the row is incoherent.
    let vqu: f64 = client
        .query(&format!(
            "SELECT toFloat64(volume_quote_usd) FROM {db}.price_ohlcv_1h FINAL \
             WHERE asset_id = {FOO} AND quote_asset_id = {XLM} AND timestamp = {covered}"
        ))
        .fetch_one::<f64>()
        .await
        .unwrap();
    assert!(
        (vqu - 50.0 * XLM_USDC_CLOSE * DEPEG_RATE).abs() < 1e-6,
        "volume_quote_usd must be recomputed from the same rate, got {vqu}"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// 🔑 The same rule, for the OTHER thing the pivot needs (0228 review round 2,
/// finding 3). The test above separates its two days by the RATE; here both
/// days carry an imported rate and what separates them is the REFERENCE: the
/// second day has no XLM/USDC candle within `pivot_window_s` of it, so the
/// scaled pivot cannot price it. The 0228 candidate used to carry no
/// reference-market term at all — it re-opened "every written row of the leg on
/// a covered day" — so this row was zeroed, not refilled, and left at
/// `close_usd = 0` for the `reset > enriched` post-check to find AFTER the
/// write. The reset now also requires a usable reference candle on the bucket's
/// UTC day, at the same grain, in the same table the pivot reads.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_pivot_reset_never_zeroes_a_bucket_whose_reference_market_is_silent() {
    let db = "it_enrich_0228_no_reference";
    let (with_ref, without_ref) = (DEPEG_DAY + 43_200, DEPEG_DAY + 5 * 86_400 + 43_200);
    let client = setup_scratch(db).await;
    let ids = Ids::fetch(&client).await;
    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();
    let stored = FOO_XLM_CLOSE * XLM_USDC_CLOSE;
    // ONE XLM/USDC reference candle, on the first day only; a FOO/XLM subject on
    // both days, each carrying a stored (pre-0228) value.
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1h \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) VALUES \
             ({with_ref},    {XLM}, {USDC}, 'sdex',    {XLM_USDC_CLOSE},{XLM_USDC_CLOSE},{XLM_USDC_CLOSE},{XLM_USDC_CLOSE}, 1000,58.8,0,0,{XLM_USDC_CLOSE},1,1), \
             ({with_ref},   {FOO}, {XLM}, 'phoenix', {FOO_XLM_CLOSE},{FOO_XLM_CLOSE},{FOO_XLM_CLOSE},{FOO_XLM_CLOSE}, 5,50,2.94,{stored},{FOO_XLM_CLOSE},1,1), \
             ({without_ref},{FOO}, {XLM}, 'phoenix', {FOO_XLM_CLOSE},{FOO_XLM_CLOSE},{FOO_XLM_CLOSE},{FOO_XLM_CLOSE}, 5,50,2.94,{stored},{FOO_XLM_CLOSE},1,1)"
        ))
        .execute()
        .await
        .unwrap();
    // BOTH days are rate-covered: the rate is not what separates them here.
    seed_external_rate(&client, db, DEPEG_DAY, DEPEG_RATE).await;
    seed_external_rate(&client, db, DEPEG_DAY + 5 * 86_400, DEPEG_RATE).await;

    let mut c = cfg(db);
    c.table = "price_ohlcv_1h".to_string();
    c.one_shot = true;
    c.usd_reset = Some(pivot_reset(ids.xlm, PIVOT_FIRST_REF));
    let stats = ChEnrichmentPass::new(c).run().await.unwrap();

    assert_eq!(
        stats.rows_reset, 1,
        "only the day with a reference candle may be re-opened — the other has \
         nothing for the pivot to price it from, and zeroing it strands it at 0"
    );
    let (fixed, _) = pivot_subject_1h(&client, db, with_ref).await;
    assert!(
        (fixed - stored * DEPEG_RATE).abs() < 1e-6,
        "the day with a reference must be re-priced at the measured rate ({}), got {fixed}",
        stored * DEPEG_RATE
    );
    let (kept, ver) = pivot_subject_1h(&client, db, without_ref).await;
    assert!(
        (kept - stored).abs() < 1e-6 && ver == 1,
        "the day without a reference must keep its stored value untouched, got \
         {kept} v{ver}. 0.0 means it was re-opened and not refilled, which is \
         worse than the defect."
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// 🔑 **VALUE-IDEMPOTENCE (D-06).** A second run over an already-repaired month
/// recomputes IDENTICAL values and advances `version` by exactly 2 (reset +
/// refill).
///
/// ⚠️ Zero-candidates-on-rerun is deliberately NOT asserted, and that is a
/// documented deviation from BRIEF decision C rather than a gap. 0268 gets it for
/// free because its candidate is the self-erasing `close_usd = close`; a pivoted
/// row carries no such signature, and manufacturing one would need either a
/// correlated join (illegal at the month-enumeration site) or a stored provenance
/// column (a schema change). What IS guaranteed is that a rerun is a no-op in
/// VALUE — the same framing `repair_target_pred`'s doc already states for the
/// 0182 mode — and that the mode never reaches the recurring sweep, which pins
/// `usd_reset: None`.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_pivot_reset_is_value_idempotent_across_runs() {
    let db = "it_enrich_0228_idempotent";
    let (covered, uncovered) = (DEPEG_DAY + 43_200, DEPEG_DAY + 5 * 86_400 + 43_200);
    let client = setup_0228_reset(db, covered, uncovered).await;
    let ids = Ids::fetch(&client).await;
    seed_external_rate(&client, db, DEPEG_DAY, DEPEG_RATE).await;

    let pass = || {
        let mut c = cfg(db);
        c.table = "price_ohlcv_1h".to_string();
        c.one_shot = true;
        c.usd_reset = Some(pivot_reset(ids.xlm, PIVOT_FIRST_REF));
        c
    };

    ChEnrichmentPass::new(pass()).run().await.unwrap();
    let (first, v1) = pivot_subject_1h(&client, db, covered).await;
    assert!(
        (first - FOO_XLM_CLOSE * XLM_USDC_CLOSE * DEPEG_RATE).abs() < 1e-6,
        "run 1 must scale the stored value, got {first}"
    );
    assert_eq!(
        v1, 3,
        "reset (+1) then refill (+1) over the seeded version 1"
    );

    ChEnrichmentPass::new(pass()).run().await.unwrap();
    let (second, v2) = pivot_subject_1h(&client, db, covered).await;
    assert!(
        (second - first).abs() < 1e-12,
        "a rerun must recompute the IDENTICAL value: {first} then {second}. A \
         drift here would mean the pivot is re-scaling an already-scaled value."
    );
    assert_eq!(
        v2,
        v1 + 2,
        "each run costs exactly one reset and one refill — the price of \
         value-idempotence without a provenance column"
    );

    // The uncovered day is untouched by either run.
    let (kept, vk) = pivot_subject_1h(&client, db, uncovered).await;
    assert!(
        (kept - FOO_XLM_CLOSE * XLM_USDC_CLOSE).abs() < 1e-6,
        "got {kept}"
    );
    assert_eq!(vk, 1, "never re-opened, so never re-versioned");

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

// ---------------------------------------------------------------------------
// Task 0286 / ADR 0287 §6 — enrichment under the price-forming definition.
//
// A dust-only minute is a candle with volume and NO price: every fill in it was
// too small for its price to mean anything, so the ingest writes
// `open = high = low = close = 0` and `pf_trade_count = 0`. Enrichment has to
// price its VOLUME (the trades happened) without ever claiming a USD close for
// a price it does not have — and, having done so once, it must stop selecting
// the row, or the backlog never empties and the "enriched 0 rows despite a
// non-empty backlog" warning latches forever (task 0214's shape).
// ---------------------------------------------------------------------------

/// A dust-only minute on base id 11 (no `assets` row) alongside an ordinary
/// FOO/USDC one, both quoted in USDC with an oracle price in window.
/// `trade_count` and `pf_trade_count` differ on BOTH rows, so a
/// re-insert that drops the pf columns is visible: `pf_trade_count DEFAULT
/// trade_count` would silently restore them to `trade_count`.
async fn seed_dust_and_priced(client: &Client, db: &str, ts: u32) {
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, \
              version, pf_trade_count, pf_volume, pf_price_volume) VALUES \
             ({ts}, {FOO}, {USDC}, 'sdex', 5,5,5,5, 1, 5, 0, 0, 5, 5, 1, 2, 1, 5), \
             ({ts}, 11, {USDC}, 'sdex', 0,0,0,0, 1, 5, 0, 0, 5, 5, 1, 0, 0, 0)"
        ))
        .execute()
        .await
        .unwrap();
}

async fn pf_of(
    client: &Client,
    db: &str,
    asset: impl Display,
    quote: impl Display,
    ts: u32,
) -> (u32, u32) {
    client
        .query(&format!(
            "SELECT trade_count, pf_trade_count FROM {db}.price_ohlcv_1m FINAL \
             WHERE asset_id = {asset} AND quote_asset_id = {quote} AND timestamp = ?"
        ))
        .bind(ts)
        .fetch_one::<(u32, u32)>()
        .await
        .unwrap()
}

async fn candidates_left(client: &Client, db: &str) -> u64 {
    client
        .query(&format!(
            "SELECT count() FROM {db}.price_ohlcv_1m FINAL WHERE {pred}",
            pred = enrichment_worker::ch_enrich::CANDIDATE_PRED
        ))
        .fetch_one::<u64>()
        .await
        .unwrap()
}

/// The dust-only minute is priced ONCE and then left alone.
///
/// RED on the pre-0286 predicate. `close_usd = 0` was the candidate term, and a
/// candle with `close = 0` can only ever be priced at `0 × rate = 0` — so it
/// matched again on every pass, forever, and every pass after the first
/// enriched nothing while reporting a non-empty backlog. The new term
/// `(close_usd = 0 AND close > 0)` asks the question that can actually be
/// answered: is there a PRICE here that has not been valued yet.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn a_dust_only_minute_is_priced_once_and_is_never_reselected() {
    let db = "it_enrich_dust_once";
    let client = setup_scratch(db).await;
    let ts = 1_700_000_000u32;

    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();
    client
        .query(&format!(
            "INSERT INTO {db}.oracle_prices (timestamp, asset_id, oracle_name, price_usd, raw_data) \
             VALUES ({ts}, {USDC}, 'reflector', 1.0012, '{{}}')"
        ))
        .execute()
        .await
        .unwrap();
    seed_dust_and_priced(&client, db, ts).await;

    let first = ChEnrichmentPass::new(cfg(db)).run().await.unwrap();
    assert!(
        first.rows_enriched > 0,
        "the first pass must price both rows' volume"
    );

    // The dust row's VOLUME is valued — the trades happened — while its USD
    // close stays 0, because it has no price to value.
    let (vqusd, cusd): (f64, f64) = client
        .query(&format!(
            "SELECT toFloat64(volume_quote_usd), toFloat64(close_usd) \
             FROM {db}.price_ohlcv_1m FINAL WHERE asset_id = 11 AND timestamp = ?"
        ))
        .bind(ts)
        .fetch_one::<(f64, f64)>()
        .await
        .unwrap();
    assert!(vqusd > 0.0, "the dust minute's volume must be priced");
    assert_eq!(cusd, 0.0, "a candle with no price gets no USD close");

    assert_eq!(
        candidates_left(&client, db).await,
        0,
        "nothing may remain selectable: a row that can never change is not a \
         candidate, and counting it as one latches the backlog warning"
    );

    let second = ChEnrichmentPass::new(cfg(db)).run().await.unwrap();
    assert_eq!(second.candidates_before, 0, "second pass sees no backlog");
    assert_eq!(second.rows_enriched, 0);

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

async fn version_of(
    client: &Client,
    db: &str,
    asset: impl Display,
    quote: impl Display,
    ts: u32,
) -> u64 {
    client
        .query(&format!(
            "SELECT toUInt64(version) FROM {db}.price_ohlcv_1m FINAL \
             WHERE asset_id = {asset} AND quote_asset_id = {quote} AND timestamp = ?"
        ))
        .bind(ts)
        .fetch_one::<u64>()
        .await
        .unwrap()
}

/// ADR 0292: a write that changes nothing is not a write.
///
/// A candle HAS a price (`close = 1e-9`) and its quote asset HAS an oracle
/// reading (`1e-6`), but their product is `1e-15` — below the column's 14
/// decimal places, so `close_usd` is written as 0. The row then still reads
/// `close_usd = 0 AND close > 0`, i.e. a candidate, and nothing can ever change
/// that. RED without the guard: every pass re-inserts the identical row at
/// `version + 1`, forever, at the head of `ORDER BY timestamp LIMIT`.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn a_usd_close_that_rounds_to_zero_is_written_once_and_never_rewritten() {
    let db = "it_enrich_zero_product";
    let client = setup_scratch(db).await;
    let ts = 1_700_000_000u32;

    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();
    client
        .query(&format!(
            "INSERT INTO {db}.oracle_prices (timestamp, asset_id, oracle_name, price_usd, raw_data) \
             VALUES ({ts}, {EXO}, 'reflector', 0.000001, '{{}}')"
        ))
        .execute()
        .await
        .unwrap();
    // FOO/EXO: a real, price-forming close of 1e-9 EXO and 9 EXO of volume.
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, \
              version, pf_trade_count, pf_volume, pf_price_volume) VALUES \
             ({ts}, {FOO}, {EXO}, 'sdex', 0.000000001,0.000000001,0.000000001,0.000000001, \
              9000000000, 9, 0, 0, 0.000000001, 1, 1, 1, 9000000000, 9)"
        ))
        .execute()
        .await
        .unwrap();

    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();
    // The first pass is a real write: the volume gets its USD value.
    let after_first = version_of(&client, db, FOO, EXO, ts).await;
    assert_eq!(after_first, 2, "the first pass prices the volume");

    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();
    assert_eq!(
        version_of(&client, db, FOO, EXO, ts).await,
        after_first,
        "the second pass had nothing to change and must not re-insert the row"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// …and an oracle READING of zero prices nothing at all. `oracle_prices.price_usd`
/// is non-Nullable and nothing on the write path refuses a 0, so the statement's
/// `IS NOT NULL` never protected it. RED without the guard: the row is
/// re-inserted with both USD columns still 0 on every pass.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn an_oracle_reading_of_zero_writes_nothing() {
    let db = "it_enrich_zero_reading";
    let client = setup_scratch(db).await;
    let ts = 1_700_000_000u32;

    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();
    client
        .query(&format!(
            "INSERT INTO {db}.oracle_prices (timestamp, asset_id, oracle_name, price_usd, raw_data) \
             VALUES ({ts}, {EXO}, 'reflector', 0, '{{}}')"
        ))
        .execute()
        .await
        .unwrap();
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, \
              version, pf_trade_count, pf_volume, pf_price_volume) VALUES \
             ({ts}, {FOO}, {EXO}, 'sdex', 9,9,9,9, 1, 9, 0, 0, 9, 1, 1, 1, 1, 9)"
        ))
        .execute()
        .await
        .unwrap();

    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();
    assert_eq!(
        version_of(&client, db, FOO, EXO, ts).await,
        1,
        "a zero reading is not a price: the candle must be left exactly as it was"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// Every re-inserting statement carries the three price-forming columns.
///
/// RED on the pre-0286 15-column INSERT list. ClickHouse fills a column a NAMED
/// list omits from its DEFAULT, and `pf_trade_count DEFAULT trade_count` then
/// reports a dust-only minute as fully price-forming — silently, on the first
/// enrichment pass after the rollout (BRIEF F6b). This is the live hazard the
/// deploy order exists for.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn pf_columns_survive_every_enrichment_rewrite() {
    let db = "it_enrich_pf_survive";
    let client = setup_scratch(db).await;
    let ids = Ids::fetch(&client).await;
    let recent = 1_700_000_000u32;
    let deep = 1_600_000_000u32;

    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();
    client
        .query(&format!(
            "INSERT INTO {db}.oracle_prices (timestamp, asset_id, oracle_name, price_usd, raw_data) \
             VALUES ({recent}, {USDC}, 'reflector', 1.0012, '{{}}')"
        ))
        .execute()
        .await
        .unwrap();
    // One row per tier: oracle (recent FOO/USDC), peg (deep FOO/USDC), pivot
    // source (deep XLM/USDC) and pivot subject (deep FOO/XLM). Every one carries
    // `trade_count = 5, pf_trade_count = 2`, so a DEFAULT fallback shows up as a
    // pf count of 5.
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, \
              version, pf_trade_count, pf_volume, pf_price_volume) VALUES \
             ({recent}, {FOO}, {USDC}, 'sdex', 5,5,5,5, 1, 5, 0, 0, 5, 5, 1, 2, 1, 5), \
             ({deep}, {FOO}, {USDC}, 'sdex', 4,4,4,4, 1, 4, 0, 0, 4, 5, 1, 2, 1, 4), \
             ({deep}, {XLM}, {USDC}, 'sdex', 0.30,0.30,0.30,0.30, 1000, 300, 0, 0, 0.30, 5, 1, 2, 500, 150), \
             ({deep}, {FOO}, {XLM}, 'phoenix', 13.3333,13.3333,13.3333,13.3333, 3, 40, 0, 0, 13.3333, 5, 1, 2, 2, 27)"
        ))
        .execute()
        .await
        .unwrap();
    seed_external_rate(&client, db, DEEP_DAY_START, 1.0).await;

    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();

    for (asset, quote, ts, tier) in [
        (FOO, USDC, recent, "oracle"),
        (FOO, USDC, deep, "peg"),
        (XLM, USDC, deep, "pivot reference"),
        (FOO, XLM, deep, "pivot"),
    ] {
        let (tc, pf) = pf_of(&client, db, asset, quote, ts).await;
        assert_eq!(tc, 5, "{tier}: trade_count must survive");
        assert_eq!(
            pf, 2,
            "{tier}: pf_trade_count took its DEFAULT (= trade_count) — the \
             re-insert dropped the column and every dust-only minute this pass \
             touches now claims to be fully price-forming"
        );
        assert!(
            close_usd(&client, db, asset, quote, ts).await > 0.0,
            "{tier}: the fixture must actually exercise this tier"
        );
    }

    // And the reset path, which rewrites already-written values rather than
    // zeros — it zeroes the XLM-quoted leg and the pivot refills it in the same
    // draining run, so the row goes through TWO more re-inserts. The reset runs
    // in the task 0228 mode (`require_pivot_usdc_rate`), the only mode that
    // re-opens a pivot leg since task 0208 review WR-04: the `DEEP_DAY_START`
    // rate and the same-minute XLM/USDC reference above are the two inputs its
    // day gates need.
    let mut reset_cfg = cfg(db);
    reset_cfg.one_shot = true;
    reset_cfg.usd_reset = Some(UsdResetSpec {
        quote_asset_id: ids.xlm,
        not_before: deep,
        not_after: Some(USDC_ORACLE_EPOCH_S),
        require_external_rate: false,
        require_pivot_usdc_rate: true,
    });
    let reset_stats = ChEnrichmentPass::new(reset_cfg).run().await.unwrap();
    assert_eq!(
        reset_stats.rows_reset, 1,
        "the migrated (task 0228 mode) reset must still re-open the XLM-quoted \
         row, or the two extra re-inserts this test checks never happen"
    );

    for (asset, quote, ts) in [(FOO, XLM, deep), (FOO, USDC, recent), (FOO, USDC, deep)] {
        let (tc, pf) = pf_of(&client, db, asset, quote, ts).await;
        assert_eq!(tc, 5, "reset: trade_count must survive");
        assert_eq!(pf, 2, "reset: pf_trade_count must survive");
    }

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// Review B WR-01, the same reference against the LEGACY row shape: until phase
/// 3 every pre-0286 row reads `pf_trade_count` from its `DEFAULT trade_count`,
/// so a candle whose price underflowed `Decimal(38, 14)` and stored as `0`
/// reports itself fully price-forming. `pf_trade_count > 0` lets it in; only
/// `close > 0 AND volume_base > 0` — what `views.sql` and the reset's day set
/// already say — keeps it out.
///
/// RED before that term, twice over, exactly as the dust case: the mixed bucket
/// averages 0.30 with 0 to 0.15, and the later all-legacy bucket wins the ASOF
/// with a reference of 0.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_pivot_ignores_a_legacy_reference_minute_that_claims_a_price_it_has_not_got() {
    let db = "it_enrich_pivot_legacy_ref";
    let client = setup_scratch(db).await;
    let early = 1_600_000_000u32;
    let late = early + 600;

    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();
    // Identical to the dust case except for the contaminating rows: these carry
    // `pf_trade_count = trade_count = 3`, the migration's DEFAULT, with no price.
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, \
              version, pf_trade_count, pf_volume, pf_price_volume) VALUES \
             ({early}, {XLM}, {USDC}, 'sdex', 0.30,0.30,0.30,0.30, 1000, 300, 0, 0, 0.30, 5, 1, 2, 1000, 300), \
             ({early}, {XLM}, {USDC}, 'phoenix', 0,0,0,0, 1000, 1, 0, 0, 0.001, 3, 1, 3, 1000, 1), \
             ({late}, {XLM}, {USDC}, 'phoenix', 0,0,0,0, 1000, 1, 0, 0, 0.001, 3, 1, 3, 1000, 1), \
             ({late}, {FOO}, {XLM}, 'phoenix', 13.3333,13.3333,13.3333,13.3333, 3, 40, 0, 0, 13.3333, 5, 1, 2, 3, 40)"
        ))
        .execute()
        .await
        .unwrap();
    seed_external_rate(&client, db, DEEP_DAY_START, 1.0).await;

    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();

    let priced = close_usd(&client, db, FOO, XLM, late).await;
    assert!(
        (priced - 4.0).abs() < 1e-4,
        "the reference must be the priced row's 0.30 (13.3333 x 0.30 = 4.0), \
         got {priced}: 2.0 means a legacy zero-price row halved the \
         volume-weighted close, and 0.0 means it supplied the reference outright"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// The pivot's XLM/USDC reference ignores dust (BRIEF F9).
///
/// The reference is a volume-weighted close over the reference market's rows,
/// with no price filter of any kind — so a dust-only row with `close = 0` and a
/// thousand units of volume drags the reference toward zero, and a bucket made
/// only of dust produces a reference of exactly 0 which `IS NOT NULL` happily
/// admits. Both are silent: the pivot then writes `close × 0 = 0` and the row
/// looks un-enriched rather than wrong.
///
/// RED on the pre-0286 subquery, twice: the mixed bucket averages 0.30 with 0 to
/// 0.15, and the later all-dust bucket wins the ASOF and yields no rate at all.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_pivot_ignores_a_dust_only_reference_minute() {
    let db = "it_enrich_pivot_dust_ref";
    let client = setup_scratch(db).await;
    let early = 1_600_000_000u32;
    let late = early + 600;

    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();
    // XLM/USDC reference market:
    //  - `early`: one priced row (0.30) beside an equal-volume DUST row. An
    //    unfiltered volume-weighted close reads 0.15.
    //  - `late`:  nothing but dust. An unfiltered reference reads 0, and being
    //    the newest bucket it wins the ASOF outright.
    // FOO/XLM at `late` is the subject.
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, \
              version, pf_trade_count, pf_volume, pf_price_volume) VALUES \
             ({early}, {XLM}, {USDC}, 'sdex', 0.30,0.30,0.30,0.30, 1000, 300, 0, 0, 0.30, 5, 1, 2, 1000, 300), \
             ({early}, {XLM}, {USDC}, 'phoenix', 0,0,0,0, 1000, 1, 0, 0, 0.001, 3, 1, 0, 0, 0), \
             ({late}, {XLM}, {USDC}, 'phoenix', 0,0,0,0, 1000, 1, 0, 0, 0.001, 3, 1, 0, 0, 0), \
             ({late}, {FOO}, {XLM}, 'phoenix', 13.3333,13.3333,13.3333,13.3333, 3, 40, 0, 0, 13.3333, 5, 1, 2, 3, 40)"
        ))
        .execute()
        .await
        .unwrap();
    seed_external_rate(&client, db, DEEP_DAY_START, 1.0).await;

    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();

    let priced = close_usd(&client, db, FOO, XLM, late).await;
    assert!(
        (priced - 4.0).abs() < 1e-4,
        "the reference must be the priced row's 0.30 (13.3333 x 0.30 = 4.0), \
         got {priced}: 2.0 means the dust row halved the volume-weighted close, \
         and 0.0 means the all-dust bucket supplied a reference of zero"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

// ---- Task 0151 / ADR 0292: the guardrails the audit left behavioural-untested ----

/// A dust-only minute quoted in a PEGGED asset is priced once, for its volume,
/// by the peg tier — and never re-selected.
///
/// `a_dust_only_minute_is_priced_once_and_is_never_reselected` pins this on the
/// ORACLE tier at 1m; the peg tier had only a string assertion, and the "peg"
/// row of `pf_columns_survive_every_enrichment_rewrite` is actually priced by
/// the EXTERNAL tier (it seeds a rate of exactly 1.0 below the epoch, so the two
/// tiers are numerically identical and the mislabel is invisible).
///
/// Tier attribution is BY VALUE — there is no per-tier counter. The candle sits
/// ABOVE `USDC_ORACLE_EPOCH_S`, so the external tier is structurally excluded by
/// its own epoch bound, and the day carries a rate of 0.9681, so if it ever ran
/// anyway the volume would read 4.8405 instead of 5.0. No `oracle_prices` row
/// exists for USDC, so the oracle tier cannot write either. The peg tier is the
/// only writer left.
///
/// The FOO/EXO companion is load-bearing, not decoration: every tier statement
/// is issued only while `count_candidates(CANDIDATE_PRED) > 0`, so with a
/// one-row fixture "never re-selected" could not fail even if the predicate
/// were wide open. The exotic quote is a candidate no tier can price, which
/// keeps the loop alive for the second pass.
///
/// RED without `OR p.volume_quote_usd = 0` in `peg_sql`: the dust row is never
/// selected at all and its volume is never valued.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn a_dust_only_minute_quoted_in_a_pegged_asset_is_priced_once_by_the_peg_tier() {
    let db = "it_enrich_dust_on_peg";
    let client = setup_scratch(db).await;
    // 2026-03-11 + 1 min: above the epoch, so the external tier cannot run.
    let ts = USDC_ORACLE_EPOCH_S + 60;

    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();
    // FOO/USDC: dust — real volume, no price formed, so no close to value.
    // FOO/EXO: a permanent candidate no tier can price (keeps the loop alive).
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, \
              version, pf_trade_count, pf_volume, pf_price_volume) VALUES \
             ({ts}, {FOO}, {USDC}, 'sdex', 0,0,0,0, 1, 5, 0, 0, 5, 5, 1, 0, 0, 0), \
             ({ts}, {FOO}, {EXO}, 'sdex', 9,9,9,9, 1, 9, 0, 0, 9, 1, 1, 1, 1, 9)"
        ))
        .execute()
        .await
        .unwrap();
    // A rate that is NOT 1.0, on the candle's day: if the external tier ever
    // widened past the epoch this test goes red instead of quietly passing.
    seed_external_rate(&client, db, utc_day_start(ts), DEPEG_RATE).await;

    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();

    let volume_usd = client
        .query(&format!(
            "SELECT toFloat64(volume_quote_usd) FROM {db}.price_ohlcv_1m FINAL \
             WHERE asset_id = {FOO} AND quote_asset_id = {USDC} AND timestamp = ?"
        ))
        .bind(ts)
        .fetch_one::<f64>()
        .await
        .unwrap();
    assert!(
        (volume_usd - 5.0).abs() < 1e-9,
        "the peg tier values the dust row's volume at x $1 (5.0), got {volume_usd}: \
         0.0 means it was never selected — the `OR p.volume_quote_usd = 0` disjunct \
         is gone and a dust row's real volume is stranded — and 4.8405 means the \
         external tier priced a candle above the oracle epoch"
    );
    assert_eq!(
        close_usd(&client, db, FOO, USDC, ts).await,
        0.0,
        "a candle that formed no price has no close to value: close_usd stays 0"
    );

    let after_first = version_of(&client, db, FOO, USDC, ts).await;
    assert_eq!(after_first, 2, "the dust row is written exactly once");
    assert_eq!(
        candidates_left(&client, db).await,
        1,
        "only the exotic-quote companion may remain a candidate"
    );

    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();
    assert_eq!(
        version_of(&client, db, FOO, USDC, ts).await,
        after_first,
        "the dust row has nothing left to change and must not be re-selected; a \
         growing version is the pre-0286 `WHERE close_usd = 0` latch, re-inserting \
         an identical row on every pass"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// A reference minute that formed no price is ignored by the pivot — even
/// though it CLAIMS a close.
///
/// The two existing pivot reference ITs both seed `close = 0` on their
/// contaminating rows, so `close > 0` alone excludes them and the subquery's
/// `AND pf_trade_count > 0` never carries any weight. This is the fixture that
/// makes that term load-bearing: the `late` reference has a perfectly ordinary
/// `close` of 0.60 and 1000 of volume, and is disqualified by the pf count
/// alone.
///
/// RED without `AND pf_trade_count > 0`: the `late` bucket wins the ASOF
/// outright and the subject is priced from a close nobody traded at.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_pivot_ignores_a_reference_minute_that_formed_no_price() {
    let db = "it_enrich_pivot_pf_only_ref";
    let client = setup_scratch(db).await;
    let early = 1_600_000_000u32;
    let late = early + 600;

    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();
    // XLM/USDC reference market:
    //  - `early`: a genuinely price-forming row at 0.30.
    //  - `late`:  claims 0.60 on 1000 of volume but formed NO price. Being the
    //    newest bucket it wins the ASOF unless the pf term excludes it.
    // FOO/XLM at `late` is the subject.
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1m \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, \
              version, pf_trade_count, pf_volume, pf_price_volume) VALUES \
             ({early}, {XLM}, {USDC}, 'sdex', 0.30,0.30,0.30,0.30, 1000, 300, 0, 0, 0.30, 5, 1, 2, 1000, 300), \
             ({late}, {XLM}, {USDC}, 'sdex', 0.60,0.60,0.60,0.60, 1000, 600, 0, 0, 0.60, 3, 1, 0, 0, 0), \
             ({late}, {FOO}, {XLM}, 'phoenix', 13.3333,13.3333,13.3333,13.3333, 3, 40, 0, 0, 13.3333, 5, 1, 2, 3, 40)"
        ))
        .execute()
        .await
        .unwrap();
    seed_external_rate(&client, db, DEEP_DAY_START, 1.0).await;

    ChEnrichmentPass::new(cfg(db)).run().await.unwrap();

    let priced = close_usd(&client, db, FOO, XLM, late).await;
    assert!(
        (priced - 4.0).abs() < 1e-4,
        "the reference must be the price-forming row's 0.30 (13.3333 x 0.30 = 4.0), \
         got {priced}: 8.0 means `AND pf_trade_count > 0` is gone from the pivot's \
         reference subquery and a close nobody traded at priced the subject"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// A pivot reset does not re-open a day whose only reference candles are dust.
///
/// `the_pivot_reset_never_zeroes_a_bucket_whose_reference_market_is_silent`
/// pins the day with NO reference candle at all. This one pins the day that has
/// a reference candle carrying real volume and no price — the post-0286
/// dust-only shape, `close = 0` with `pf_trade_count = 0` — which the day set
/// refuses on its `close > 0` term. Both days carry the same imported rate, so
/// the rate is not what separates them.
///
/// ⚠️ NOT pinned here, and admitted on purpose: a LEGACY reference minute with
/// `close > 0` and `pf_trade_count = 0`. The day set omits the pf term (it is a
/// DEFAULT on every pre-0286 row), so that day IS re-opened and then not
/// refilled — see the comment on `PRICED_REFERENCE_ROW` in `ch_enrich.rs`.
///
/// RED with `close > 0` dropped from the day set: the dust day is admitted, the
/// subject is zeroed and then not refilled — strictly worse than the stale
/// value it replaced.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_pivot_reset_never_re_opens_a_day_whose_only_reference_is_dust() {
    let db = "it_enrich_0228_dust_reference_day";
    let (with_ref, dust_ref) = (DEPEG_DAY + 43_200, DEPEG_DAY + 5 * 86_400 + 43_200);
    let client = setup_scratch(db).await;
    let ids = Ids::fetch(&client).await;
    client
        .query(&assets_insert(db, &ASSETS))
        .execute()
        .await
        .unwrap();
    let stored = FOO_XLM_CLOSE * XLM_USDC_CLOSE;
    // Day 1: a price-forming XLM/USDC reference. Day 2: an XLM/USDC candle with
    // 1000 of volume that formed no price at all. A FOO/XLM subject on both,
    // each carrying a stored (pre-0228) value. All 18 columns: left to its
    // DEFAULT, `pf_trade_count` would take `trade_count` and turn the dust
    // reference into a healthy one.
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1h \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, \
              version, pf_trade_count, pf_volume, pf_price_volume) VALUES \
             ({with_ref}, {XLM}, {USDC}, 'sdex', {XLM_USDC_CLOSE},{XLM_USDC_CLOSE},{XLM_USDC_CLOSE},{XLM_USDC_CLOSE}, 1000,58.8,0,0,{XLM_USDC_CLOSE},1,1, 1,1000,58.8), \
             ({with_ref},{FOO}, {XLM}, 'phoenix', {FOO_XLM_CLOSE},{FOO_XLM_CLOSE},{FOO_XLM_CLOSE},{FOO_XLM_CLOSE}, 5,50,2.94,{stored},{FOO_XLM_CLOSE},1,1, 1,5,50), \
             ({dust_ref}, {XLM}, {USDC}, 'sdex', 0,0,0,0, 1000,1,0,0,0.001,3,1, 0,0,0), \
             ({dust_ref},{FOO}, {XLM}, 'phoenix', {FOO_XLM_CLOSE},{FOO_XLM_CLOSE},{FOO_XLM_CLOSE},{FOO_XLM_CLOSE}, 5,50,2.94,{stored},{FOO_XLM_CLOSE},1,1, 1,5,50)"
        ))
        .execute()
        .await
        .unwrap();
    seed_external_rate(&client, db, DEPEG_DAY, DEPEG_RATE).await;
    seed_external_rate(&client, db, DEPEG_DAY + 5 * 86_400, DEPEG_RATE).await;

    let mut c = cfg(db);
    c.table = "price_ohlcv_1h".to_string();
    c.one_shot = true;
    c.usd_reset = Some(pivot_reset(ids.xlm, PIVOT_FIRST_REF));
    let stats = ChEnrichmentPass::new(c).run().await.unwrap();

    assert_eq!(
        stats.rows_reset, 1,
        "only the day with a PRICE-FORMING reference may be re-opened: a day whose \
         only reference candle is dust has nothing the pivot can refill from"
    );
    let (kept, ver) = pivot_subject_1h(&client, db, dust_ref).await;
    assert!(
        (kept - stored).abs() < 1e-6 && ver == 1,
        "the dust-reference day must keep its stored value untouched, got {kept} \
         v{ver}. 0.0 at v2 means the day set admitted it on volume alone, the row \
         was zeroed, and the refill subquery — which also asks pf_trade_count > 0 — \
         found nothing to price it with"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

// ---- task 0208: the reset epoch is checked against its reference -----------

/// The epoch task 0182 passed on 2026-08-18: 2021-02-07 00:00 UTC — the right
/// DATE, 19 hours below the first USDT/USDC candle.
const INCIDENT_EPOCH: u32 = 1_612_656_000;
/// USDT/USDC's first priced candle on `_1h`: 2021-02-07 19:00 UTC. The only
/// safe `--reset-not-before` for the USDT leg on that table (lore 0182/0208).
const USDT_FIRST_REFERENCE: u32 = 1_612_724_400;

/// The 2026-08-18 shape on `price_ohlcv_1h`: a USDT/USDC reference from
/// `USDT_FIRST_REFERENCE` (hours 19-23 of 2021-02-07) and 24 FOO/USDT subject
/// candles from `INCIDENT_EPOCH` (hours 00-23). Hours 00-18 have no reference at
/// or before them, so the pivot can never price them.
///
/// `zeroed = false`: the subjects carry the written `$1` peg (`close_usd` 10,
/// `volume_quote_usd` 50) — what a reset would re-open. `zeroed = true`: both
/// USD columns are already 0 — exactly what `reset_sql` writes — so an ordinary
/// pass shows what the pivot can and cannot refill.
async fn setup_0208(db: &str, zeroed: bool) -> Client {
    setup_0208_with(db, zeroed, true).await
}

/// [`setup_0208`], optionally WITHOUT the USDT/USDC reference rows
/// (`reference = false`): the leg then has no reference on the table at all.
async fn setup_0208_with(db: &str, zeroed: bool, reference: bool) -> Client {
    let client = setup_scratch(db).await;
    client
        .query(&assets_insert(db, &[XLM, USDC, USDT, FOO]))
        .execute()
        .await
        .unwrap();
    let (vq_usd, c_usd) = if zeroed { (0, 0) } else { (50, 10) };
    let reference = (0..if reference { 5u32 } else { 0 }).map(|h| {
        let ts = USDT_FIRST_REFERENCE + h * 3600;
        format!("({ts}, {USDT}, {USDC},'sdex', 0.13,0.13,0.13,0.13, 1000,130, 0,0, 0.13, 1,1)")
    });
    let subjects = (0..24u32).map(|h| {
        let ts = INCIDENT_EPOCH + h * 3600;
        format!("({ts}, {FOO}, {USDT},'sdex', 10,10,10,10, 5,50, {vq_usd},{c_usd}, 10, 1,1)")
    });
    let values = reference.chain(subjects).collect::<Vec<_>>().join(", ");
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1h \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) \
             VALUES {values}"
        ))
        .execute()
        .await
        .unwrap();
    // The pivot needs a measured USDC/USD rate at every bucket end, or it leaves
    // the row unpriced (task 0228). Exactly 1.0, so 10 x 0.13 = 1.3 holds.
    for ts in [INCIDENT_EPOCH, INCIDENT_EPOCH + 86_400] {
        seed_external_rate(&client, db, ts, 1.0).await;
    }
    client
}

/// A FOO/USDT subject inside a USDT/USDC reference gap: 2021-02-11 12:00 UTC.
const GAP_TS: u32 = 1_613_044_800;

/// Lore 0312's example, on [`setup_0208`]: one more FOO/USDT written-peg row at
/// `GAP_TS`, with a seeded USDC/USD rate for its day. The USDT/USDC market is
/// silent from 2021-02-07 23:00 to past 02-11 12:00 — 3 days 13 h, far outside
/// the 1-day `--pivot-window-s` — so the reference is the only missing input.
/// The plain mode would zero this row above an admitted epoch and nothing could
/// refill it; the 0228 mode's reference day gate skips the day.
async fn setup_0208_gap(db: &str) -> Client {
    let client = setup_0208(db, false).await;
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1h \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) VALUES \
             ({GAP_TS}, {FOO}, {USDT},'sdex', 10,10,10,10, 5,50, 50,10, 10, 1,1)"
        ))
        .execute()
        .await
        .unwrap();
    seed_external_rate(&client, db, utc_day_start(GAP_TS), 1.0).await;
    client
}

/// How many FOO/USDT subjects in `price_ohlcv_1h` match `pred`.
async fn count_0208(client: &Client, db: &str, pred: &str) -> u64 {
    client
        .query(&format!(
            "SELECT count() FROM {db}.price_ohlcv_1h FINAL \
             WHERE asset_id = {FOO} AND quote_asset_id = {USDT} AND ({pred})"
        ))
        .fetch_one::<u64>()
        .await
        .unwrap()
}

/// `(close_usd, volume_quote_usd, version)` of the FOO/USDT subject at `ts`.
async fn subject_0208(client: &Client, db: &str, ts: u32) -> (f64, f64, u64) {
    client
        .query(&format!(
            "SELECT toFloat64(close_usd), toFloat64(volume_quote_usd), toUInt64(version) \
             FROM {db}.price_ohlcv_1h FINAL \
             WHERE asset_id = {FOO} AND quote_asset_id = {USDT} AND timestamp = ?"
        ))
        .bind(ts)
        .fetch_one::<(f64, f64, u64)>()
        .await
        .unwrap()
}

/// The 2026-08-18 epoch, `--reset-not-before 1612656000` on the USDT leg of
/// `_1h`, replayed in the task 0228 mode (`--reset-require-pivot-usdc-rate`).
/// In production it destroyed 121 `_1h` candles; it must now be refused — by
/// the pass and by the repair driver, dry run included — before a single row
/// is written.
///
/// The literal 2026-08-18 invocation was the plain task 0182 mode. Since task
/// 0208 review WR-04 that is refused earlier, as `ResetPlainModeOnPivotLeg`, in
/// `a_plain_reset_of_a_pivot_leg_is_refused_before_any_write`. In the 0228 mode
/// the only thing that stops the damage is the epoch guard: the mode's
/// `pivot_reference_day_pred` is day-granular, and the 19:00 reference makes
/// the whole of 2021-02-07 eligible, so it admits hours 00-18.
///
/// The stranded-row count is asserted BEFORE the error, so that with the guard
/// disabled this test reports the damage (19 rows at `close_usd = 0`) rather
/// than an opaque unwrap.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_0182_epoch_is_refused_below_the_first_usdt_reference_candle_before_any_write() {
    let db = "it_enrich_0208_refused";
    let client = setup_0208(db, false).await;
    let ids = Ids::fetch(&client).await;

    let c = usdt_pivot_reset_1h(db, ids.usdt, INCIDENT_EPOCH);
    let res = ChEnrichmentPass::new(c.clone()).run().await.map(|_| ());

    let stranded = count_0208(&client, db, "close_usd = 0 AND close > 0").await;
    assert_eq!(
        stranded, 0,
        "{stranded} row(s) stranded at close_usd = 0 — the 2026-08-18 damage"
    );
    let is_refusal = |res: &Result<(), ChEnrichError>| {
        matches!(
            res,
            Err(ChEnrichError::ResetEpochBelowReference {
                quote_asset_id,
                not_before,
                first_reference,
                table,
            }) if *quote_asset_id == ids.usdt
                && *not_before == INCIDENT_EPOCH
                && *first_reference == USDT_FIRST_REFERENCE
                && table == "price_ohlcv_1h"
        )
    };
    assert!(is_refusal(&res), "the pass must refuse, got {res:?}");
    let msg = res.unwrap_err().to_string();
    for needle in [
        "1612724400",
        "2021-02-07 19:00:00 UTC",
        "2021-02-07 00:00:00 UTC",
        "--reset-not-before 1612724400",
    ] {
        assert!(msg.contains(needle), "missing {needle:?} in: {msg}");
    }

    // The driver runs the same list before it enumerates months — the
    // rehearsal refuses exactly what the real run refuses.
    for dry_run in [true, false] {
        let res = CoarseRepairDriver::with_client(
            client.clone(),
            CoarseRepairConfig {
                enrich: c.clone(),
                start_month: 202_102,
                end_month: 202_102,
                snapshot: false,
                dry_run,
                one_shot: true,
                deadline: None,
            },
        )
        .run()
        .await
        .map(|_| ());
        assert!(
            is_refusal(&res),
            "dry_run={dry_run}: the driver must refuse, got {res:?}"
        );
    }

    // A refused reset writes nothing: every subject keeps its stored value.
    for h in 0..24u32 {
        let ts = INCIDENT_EPOCH + h * 3600;
        let (v, _, ver) = subject_0208(&client, db, ts).await;
        assert!(
            (v - 10.0).abs() < 1e-9 && ver == 1,
            "hour {h}: a refused reset must leave close_usd 10 at v1, got {v} v{ver}"
        );
    }

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// AC-2's PERMANENT non-vacuity proof: the damage the epoch guard prevents,
/// shown without disabling the guard (a library IT cannot compile a
/// `cfg(test)` bypass into the crate it links).
///
/// The subjects start exactly as `reset_sql` leaves them — both USD columns 0 —
/// and an ordinary pass runs. Hours 19-23 are refilled by the pivot; hours
/// 00-18 stay at `close_usd = 0` forever, because no tier can reach them: USDT
/// is not in `stable_ids()` (USDC only), there are no oracle rows, and the
/// pivot's ASOF finds no USDT/USDC reference at or before 18:00. That is what a
/// reset from `INCIDENT_EPOCH` would leave behind — and did, on 2026-08-18.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn a_row_zeroed_below_the_first_reference_candle_is_never_refilled() {
    let db = "it_enrich_0208_stranded";
    let client = setup_0208(db, true).await;

    let mut c = cfg(db);
    c.table = "price_ohlcv_1h".to_string();
    c.one_shot = true;
    c.usd_reset = None;
    ChEnrichmentPass::new(c).run().await.unwrap();

    let stranded = count_0208(
        &client,
        db,
        &format!("timestamp < {USDT_FIRST_REFERENCE} AND close_usd = 0"),
    )
    .await;
    assert_eq!(
        stranded, 19,
        "hours 00-18 have no reference at or before them and must stay at \
         close_usd = 0 — if they were refilled, the guard would be protecting \
         nothing"
    );
    let refilled = count_0208(
        &client,
        db,
        &format!("timestamp >= {USDT_FIRST_REFERENCE} AND abs(toFloat64(close_usd) - 1.3) < 1e-4"),
    )
    .await;
    assert_eq!(
        refilled, 5,
        "hours 19-23 are covered by the reference and must be priced at \
         10 x 0.13 x 1.0 = 1.3"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// The companion to the refusal: the MEASURED first reference epoch is
/// admitted, and every row it re-opens is refilled — nothing is left at
/// `close_usd = 0`.
///
/// It runs in the task 0228 mode (`--reset-require-pivot-usdc-rate`), where the
/// refill is guaranteed by the mode: it re-opens only days that have a seeded
/// USDC/USD rate and a priced reference, and `setup_0208` and this test seed
/// both for every covered day. The plain mode, which could zero rows that have
/// neither, is refused on this leg (task 0208 review WR-04).
///
/// It goes through the two-month repair driver on purpose. `reset_step`
/// re-runs `assert_reset_is_admissible` per month with
/// `time_window = Some(month)` (`repair.rs`); if the first-reference query ever
/// took that window, March's first reference would read 2021-03-01 and March
/// would be refused here (or an empty window would be admitted vacuously).
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_measured_first_reference_epoch_is_admitted_and_every_reset_row_is_refilled() {
    let db = "it_enrich_0208_admitted";
    let client = setup_0208(db, false).await;
    let ids = Ids::fetch(&client).await;
    // A second month: 2021-03-01 12:00, reference and a written-peg subject.
    let march = 1_614_600_000u32;
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1h \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) VALUES \
             ({march}, {USDT}, {USDC},'sdex', 0.13,0.13,0.13,0.13, 1000,130, 0,0, 0.13, 1,1), \
             ({march}, {FOO}, {USDT},'sdex', 10,10,10,10, 5,50, 50,10, 10, 1,1)"
        ))
        .execute()
        .await
        .unwrap();
    seed_external_rate(&client, db, 1_614_556_800, 1.0).await;

    let mut enrich = cfg(db);
    enrich.table = "price_ohlcv_1h".to_string();
    enrich.usd_reset = Some(UsdResetSpec {
        quote_asset_id: ids.usdt,
        not_before: USDT_FIRST_REFERENCE,
        not_after: Some(USDC_ORACLE_EPOCH_S),
        require_external_rate: false,
        require_pivot_usdc_rate: true,
    });
    let summary = CoarseRepairDriver::with_client(
        client.clone(),
        CoarseRepairConfig {
            enrich,
            start_month: 202_102,
            end_month: 202_103,
            snapshot: false,
            dry_run: false,
            one_shot: true,
            deadline: None,
        },
    )
    .run()
    .await
    .unwrap();
    assert_eq!(summary.months.len(), 2, "{summary:?}");
    assert_eq!(
        summary.total_reset(),
        6,
        "hours 19-23 of 2021-02-07 and the March row: {summary:?}"
    );

    let reset_rows = (0..5u32)
        .map(|h| USDT_FIRST_REFERENCE + h * 3600)
        .chain([march]);
    for ts in reset_rows {
        let (v, vq, _) = subject_0208(&client, db, ts).await;
        assert!(
            (v - 1.3).abs() < 1e-4 && (vq - 6.5).abs() < 1e-4,
            "{ts}: a re-opened row must be refilled at 10 x 0.13 = 1.3 / \
             50 x 0.13 = 6.5, got close_usd {v}, volume_quote_usd {vq}"
        );
    }
    for h in 0..19u32 {
        let ts = INCIDENT_EPOCH + h * 3600;
        let (v, _, ver) = subject_0208(&client, db, ts).await;
        assert!(
            (v - 10.0).abs() < 1e-9 && ver == 1,
            "hour {h} is below the epoch and must keep its stored par value, \
             got {v} v{ver}"
        );
    }
    let stranded = count_0208(&client, db, "close_usd = 0 AND close > 0").await;
    assert_eq!(stranded, 0, "{stranded} row(s) left at close_usd = 0");

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// AC-3 in the 0228 mode: an epoch on the SAME DAY as the first XLM/USDC
/// reference, 12 hours below it, is refused.
///
/// `pivot_reference_day_pred` is day-granular: the 12:00 reference makes the
/// whole depeg day eligible, so it admits the 01:00 subject. Only the seconds
/// comparison refuses this — the exact 00:00-vs-19:00 shape of 0182, in the
/// other reset mode (BRIEF §2, D1: both modes).
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_pivot_mode_refuses_an_epoch_hours_below_its_first_reference_on_the_same_day() {
    let db = "it_enrich_0208_pivot_same_day";
    let client = setup_0228_reset(db, PIVOT_FIRST_REF, DEPEG_DAY + 5 * 86_400 + 43_200).await;
    let ids = Ids::fetch(&client).await;
    seed_external_rate(&client, db, DEPEG_DAY, DEPEG_RATE).await;
    let early = DEPEG_DAY + 3_600;
    let stored = FOO_XLM_CLOSE * XLM_USDC_CLOSE;
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1h \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) VALUES \
             ({early}, {FOO}, {XLM},'phoenix', {FOO_XLM_CLOSE},{FOO_XLM_CLOSE},{FOO_XLM_CLOSE},{FOO_XLM_CLOSE}, 5,50,2.94,{stored},{FOO_XLM_CLOSE},1,1)"
        ))
        .execute()
        .await
        .unwrap();

    let mut c = cfg(db);
    c.table = "price_ohlcv_1h".to_string();
    c.one_shot = true;
    c.usd_reset = Some(pivot_reset(ids.xlm, DEPEG_DAY));
    let res = ChEnrichmentPass::new(c).run().await;

    let (v, ver) = pivot_subject_1h(&client, db, early).await;
    assert!(
        (v - stored).abs() < 1e-6 && ver == 1,
        "the 01:00 row must keep its stored value {stored} at v1, got \
         close_usd {v} v{ver} — zeroed with no reference at or before it"
    );
    assert!(
        matches!(
            &res,
            Err(ChEnrichError::ResetEpochBelowReference {
                quote_asset_id,
                not_before,
                first_reference,
                table,
            }) if *quote_asset_id == ids.xlm
                && *not_before == DEPEG_DAY
                && *first_reference == PIVOT_FIRST_REF
                && table == "price_ohlcv_1h"
        ),
        "the pivot mode must refuse a same-day epoch below its first reference, got {res:?}"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// A plain (task 0182 mode) USDT reset on `price_ohlcv_1h` from `not_before`.
/// Refused on this leg since task 0208 review WR-04, so only refusal ITs use it.
fn usdt_plain_reset_1h(db: &str, usdt: u64, not_before: u32) -> ChEnrichConfig {
    let mut c = cfg(db);
    c.table = "price_ohlcv_1h".to_string();
    c.one_shot = true;
    c.usd_reset = Some(UsdResetSpec {
        quote_asset_id: usdt,
        not_before,
        not_after: None,
        require_external_rate: false,
        require_pivot_usdc_rate: false,
    });
    c
}

/// A task 0228 mode (`require_pivot_usdc_rate`) USDT reset on `price_ohlcv_1h`
/// from `not_before`: the only mode that can re-open the USDT leg.
fn usdt_pivot_reset_1h(db: &str, usdt: u64, not_before: u32) -> ChEnrichConfig {
    let mut c = cfg(db);
    c.table = "price_ohlcv_1h".to_string();
    c.one_shot = true;
    c.usd_reset = Some(UsdResetSpec {
        quote_asset_id: usdt,
        not_before,
        not_after: Some(USDC_ORACLE_EPOCH_S),
        require_external_rate: false,
        require_pivot_usdc_rate: true,
    });
    c
}

/// Every FOO/USDT subject still holds its written `$1` peg at v1 — the proof a
/// refused reset wrote nothing.
async fn assert_0208_subjects_untouched(client: &Client, db: &str) {
    for h in 0..24u32 {
        let ts = INCIDENT_EPOCH + h * 3600;
        let (v, _, ver) = subject_0208(client, db, ts).await;
        assert!(
            (v - 10.0).abs() < 1e-9 && ver == 1,
            "hour {h}: a refused reset must leave close_usd 10 at v1, got {v} v{ver}"
        );
    }
}

/// D3 at DB level (review WR-02): the USDT leg has NO reference row on the
/// table, so the guard's `minOrNull` is NULL and every epoch is refused — here
/// the one that is correct when the reference exists.
///
/// Runs in the task 0228 mode (`require_pivot_usdc_rate`), the only mode that
/// re-opens the USDT leg since task 0208 review WR-04. Non-vacuous against the
/// emptiness mutation the review names: if the empty set were read as a
/// minimum of 0 (`Some(0)`, the 1970 default a bare `min` returns), this epoch
/// would be admitted. In the 0228 mode the day gate then finds no reference
/// day either and re-opens nothing, so that mutation fails this test on the
/// variant (`Ok` instead of `ResetEpochHasNoReference`), not on stranded rows.
/// The stranded count stays as a harmless first check.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn a_leg_with_no_reference_rows_on_the_table_refuses_every_epoch() {
    let db = "it_enrich_0208_no_reference";
    let client = setup_0208_with(db, false, false).await;
    let ids = Ids::fetch(&client).await;

    let res = ChEnrichmentPass::new(usdt_pivot_reset_1h(db, ids.usdt, USDT_FIRST_REFERENCE))
        .run()
        .await
        .map(|_| ());

    let stranded = count_0208(&client, db, "close_usd = 0 AND close > 0").await;
    assert_eq!(
        stranded, 0,
        "{stranded} row(s) stranded at close_usd = 0 — an empty reference set \
         was read as a first reference"
    );
    assert!(
        matches!(
            &res,
            Err(ChEnrichError::ResetEpochHasNoReference {
                quote_asset_id,
                table,
            }) if *quote_asset_id == ids.usdt && table == "price_ohlcv_1h"
        ),
        "no reference on the table must refuse every epoch, got {res:?}"
    );
    assert_0208_subjects_untouched(&client, db).await;

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// D2 at DB level, term by term (review WR-02): three USDT/USDC rows BEFORE the
/// real 19:00 reference, each failing exactly one term of the shared
/// predicate — 00:00 with `pf_trade_count = 0`, 01:00 with `close = 0`, 02:00
/// with `volume_base = 0`. The pivot cannot use any of them, so neither may
/// the guard: the incident epoch is still refused (in the task 0228 mode, the
/// only mode that re-opens the USDT leg), and the first reference it names is
/// still 19:00.
///
/// Non-vacuous per term. A guard that dropped `pf_trade_count > 0` would read
/// 00:00 = the epoch and ADMIT it — 19 rows stranded, asserted first. Dropping
/// `close > 0` or `volume_base > 0` would name 01:00 or 02:00 as the first
/// reference, which the exact `first_reference` match rejects.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn an_earlier_reference_row_the_pivot_cannot_use_is_not_the_first_reference() {
    let db = "it_enrich_0208_unusable_reference";
    let client = setup_0208(db, false).await;
    let ids = Ids::fetch(&client).await;
    let (h0, h1, h2) = (INCIDENT_EPOCH, INCIDENT_EPOCH + 3600, INCIDENT_EPOCH + 7200);
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_1h \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, \
              version, pf_trade_count) VALUES \
             ({h0}, {USDT}, {USDC},'sdex', 0.13,0.13,0.13,0.13, 1000,130, 0,0, 0.13, 1,1, 0), \
             ({h1}, {USDT}, {USDC},'sdex', 0,0,0,0,             1000,0,   0,0, 0,    1,1, 1), \
             ({h2}, {USDT}, {USDC},'sdex', 0.13,0.13,0.13,0.13, 0,0,      0,0, 0.13, 1,1, 1)"
        ))
        .execute()
        .await
        .unwrap();

    let res = ChEnrichmentPass::new(usdt_pivot_reset_1h(db, ids.usdt, INCIDENT_EPOCH))
        .run()
        .await
        .map(|_| ());

    let stranded = count_0208(&client, db, "close_usd = 0 AND close > 0").await;
    assert_eq!(
        stranded, 0,
        "{stranded} row(s) stranded at close_usd = 0 — a reference row the \
         pivot cannot use was taken as the first reference"
    );
    assert!(
        matches!(
            &res,
            Err(ChEnrichError::ResetEpochBelowReference {
                quote_asset_id,
                not_before,
                first_reference,
                table,
            }) if *quote_asset_id == ids.usdt
                && *not_before == INCIDENT_EPOCH
                && *first_reference == USDT_FIRST_REFERENCE
                && table == "price_ohlcv_1h"
        ),
        "the first reference must be the 19:00 row the pivot can use, got {res:?}"
    );
    assert_0208_subjects_untouched(&client, db).await;

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// D3's other cause, in the PLAIN 0182 mode (review WR-02): canonical USDC is
/// not in `prices.assets`. USDT still resolves as a pivot leg, so the
/// priceability gate passes it. Since task 0208 review WR-04 the plain mode on
/// USDT is refused whether or not USDC resolves (`ResetPlainModeOnPivotLeg`),
/// and this test pins that the leg check is keyed on `pivot_ids()`: one keyed
/// on `can_pivot()` would admit this spec and let the epoch guard answer
/// `ResetEpochUsdcUnresolved` instead. That variant's own branch is pinned by
/// the unit test `the_epoch_guard_refuses_an_unresolved_usdc_on_its_own`.
///
/// Without any refusal the reset would zero hours 19-23 and, with no USDC to
/// pivot from, no tier could refill them.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_plain_reset_refuses_when_canonical_usdc_is_not_a_tracked_asset() {
    let db = "it_enrich_0208_no_usdc_asset";
    let client = setup_0208(db, false).await;
    let ids = Ids::fetch(&client).await;
    client
        .query(&format!("TRUNCATE TABLE {db}.assets"))
        .execute()
        .await
        .unwrap();
    client
        .query(&assets_insert(db, &[XLM, USDT, FOO]))
        .execute()
        .await
        .unwrap();

    let res = ChEnrichmentPass::new(usdt_plain_reset_1h(db, ids.usdt, USDT_FIRST_REFERENCE))
        .run()
        .await
        .map(|_| ());

    let stranded = count_0208(&client, db, "close_usd = 0 AND close > 0").await;
    assert_eq!(
        stranded, 0,
        "{stranded} row(s) stranded at close_usd = 0 — reset with no USDC to pivot from"
    );
    assert!(
        matches!(
            &res,
            Err(ChEnrichError::ResetPlainModeOnPivotLeg { quote_asset_id }) if *quote_asset_id == ids.usdt
        ),
        "the plain mode on the USDT leg must be refused whether or not USDC \
         resolves, got {res:?}"
    );
    assert_0208_subjects_untouched(&client, db).await;

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// Task 0208 review WR-04 (option b; absorbs lore 0312): a plain-mode reset of
/// a PIVOT leg is refused before any write — by the pass and by the repair
/// driver, dry run included — even at an epoch the epoch guard admits.
///
/// Non-vacuous on lore 0312's reference-gap shape (`setup_0208_gap`): without
/// the refusal, step 1 zeroes hours 19-23 and the gap row, the pivot refills
/// hours 19-23, and the gap row — no reference inside `--pivot-window-s` —
/// stays at `close_usd = 0`. The stranded count is asserted BEFORE the variant,
/// so a removed refusal reports 1 row stranded.
///
/// It also pins the order: the literal 2026-08-18 invocation (plain mode,
/// `INCIDENT_EPOCH`) reads `ResetPlainModeOnPivotLeg`, not
/// `ResetEpochBelowReference`. And it runs the operator's fix — the same epoch
/// in the task 0228 mode — which re-opens the 5 rows it can refill and skips
/// the gap day.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn a_plain_reset_of_a_pivot_leg_is_refused_before_any_write() {
    let db = "it_enrich_0208_plain_pivot";
    let client = setup_0208_gap(db).await;
    let ids = Ids::fetch(&client).await;

    // 1. The plain mode at an epoch the epoch guard ADMITS.
    let c = usdt_plain_reset_1h(db, ids.usdt, USDT_FIRST_REFERENCE);
    let res = ChEnrichmentPass::new(c.clone()).run().await.map(|_| ());

    // 2. The damage first, so a removed refusal reports it.
    let stranded = count_0208(&client, db, "close_usd = 0 AND close > 0").await;
    assert_eq!(
        stranded, 0,
        "{stranded} row(s) stranded at close_usd = 0 — the reference-gap row, \
         zeroed by a plain-mode reset with no reference inside --pivot-window-s"
    );
    // 3. The variant and the advice.
    let is_refusal = |res: &Result<(), ChEnrichError>, leg: u64| {
        matches!(
            res,
            Err(ChEnrichError::ResetPlainModeOnPivotLeg { quote_asset_id }) if *quote_asset_id == leg
        )
    };
    assert!(
        is_refusal(&res, ids.usdt),
        "the pass must refuse, got {res:?}"
    );
    let msg = res.unwrap_err().to_string();
    assert!(
        msg.contains("--reset-require-pivot-usdc-rate"),
        "the refusal must name the mode to re-run with: {msg}"
    );

    // 4. The driver runs the same list before it enumerates months.
    for dry_run in [true, false] {
        let res = CoarseRepairDriver::with_client(
            client.clone(),
            CoarseRepairConfig {
                enrich: c.clone(),
                start_month: 202_102,
                end_month: 202_102,
                snapshot: false,
                dry_run,
                one_shot: true,
                deadline: None,
            },
        )
        .run()
        .await
        .map(|_| ());
        assert!(
            is_refusal(&res, ids.usdt),
            "dry_run={dry_run}: the driver must refuse, got {res:?}"
        );
    }

    // 5. The literal 2026-08-18 invocation: the wrong mode is reported, not
    //    the epoch — switching mode is the fix, and the epoch is then measured.
    let res = ChEnrichmentPass::new(usdt_plain_reset_1h(db, ids.usdt, INCIDENT_EPOCH))
        .run()
        .await
        .map(|_| ());
    assert!(
        is_refusal(&res, ids.usdt),
        "the literal 2026-08-18 invocation must read ResetPlainModeOnPivotLeg, got {res:?}"
    );

    // 6. The other pivot leg.
    let mut xlm = usdt_plain_reset_1h(db, ids.usdt, USDT_FIRST_REFERENCE);
    if let Some(spec) = xlm.usd_reset.as_mut() {
        spec.quote_asset_id = ids.xlm;
    }
    let res = ChEnrichmentPass::new(xlm).run().await.map(|_| ());
    assert!(
        is_refusal(&res, ids.xlm),
        "a plain reset of the XLM leg must be refused, got {res:?}"
    );

    // 7. Nothing was written.
    assert_0208_subjects_untouched(&client, db).await;
    let (v, _, ver) = subject_0208(&client, db, GAP_TS).await;
    assert!(
        (v - 10.0).abs() < 1e-9 && ver == 1,
        "the gap row must keep close_usd 10 at v1, got {v} v{ver}"
    );

    // 8. The operator's fix: the same epoch in the task 0228 mode.
    let stats = ChEnrichmentPass::new(usdt_pivot_reset_1h(db, ids.usdt, USDT_FIRST_REFERENCE))
        .run()
        .await
        .unwrap();
    assert_eq!(
        stats.rows_reset, 5,
        "the 0228 mode must re-open hours 19-23 of 2021-02-07 and skip the gap day"
    );
    for h in 0..5u32 {
        let ts = USDT_FIRST_REFERENCE + h * 3600;
        let (v, vq, _) = subject_0208(&client, db, ts).await;
        assert!(
            (v - 1.3).abs() < 1e-4 && (vq - 6.5).abs() < 1e-4,
            "{ts}: a re-opened row must be refilled at 1.3 / 6.5, got {v} / {vq}"
        );
    }
    let (v, _, ver) = subject_0208(&client, db, GAP_TS).await;
    assert!(
        (v - 10.0).abs() < 1e-9 && ver == 1,
        "the gap day has no reference, so the 0228 mode must leave its row at \
         10 v1, got {v} v{ver}"
    );
    for h in 0..19u32 {
        let ts = INCIDENT_EPOCH + h * 3600;
        let (v, _, ver) = subject_0208(&client, db, ts).await;
        assert!(
            (v - 10.0).abs() < 1e-9 && ver == 1,
            "hour {h} is below the epoch and must keep 10 at v1, got {v} v{ver}"
        );
    }
    let stranded = count_0208(&client, db, "close_usd = 0 AND close > 0").await;
    assert_eq!(stranded, 0, "{stranded} row(s) left at close_usd = 0");

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// Task 0208 review CR-01: on production the pivot legs hold LIVE Reflector
/// readings (XLM since 2026-03-11), and the plain mode has no default upper
/// bound, so the oracle-shadow guard counts them to the end of time. With the
/// plain-mode leg check behind that query, the realistic mistake — a plain
/// XLM or USDT reset — was refused as `ResetBlockedByOracleRows`, whose
/// all-time advice is a purge: the operator would delete live readings, which
/// cannot be undone, only to meet `ResetPlainModeOnPivotLeg` on the re-run.
///
/// Here both legs have a live reading above the epoch. A plain reset of either
/// is refused as `ResetPlainModeOnPivotLeg` — by the pass and by the repair
/// driver, dry run included — no reading is touched, nothing is written, and
/// the operator's fix (the task 0228 mode, bounded at `USDC_ORACLE_EPOCH_S` by
/// default) is admitted with the readings still in place.
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn a_plain_pivot_reset_is_refused_before_the_oracle_shadow_query() {
    let db = "it_enrich_0208_plain_before_oracle";
    let client = setup_0208_gap(db).await;
    let ids = Ids::fetch(&client).await;
    let live = USDC_ORACLE_EPOCH_S + 3_600;
    client
        .query(&format!(
            "INSERT INTO {db}.oracle_prices \
             (asset_id, oracle_name, timestamp, price_usd) VALUES \
             ({XLM}, 'reflector', {live}, 0.25), ({USDT}, 'reflector', {live}, 1.0)"
        ))
        .execute()
        .await
        .unwrap();
    let readings = || async {
        client
            .query(&format!("SELECT count() FROM {db}.oracle_prices"))
            .fetch_one::<u64>()
            .await
            .unwrap()
    };

    for leg in [ids.usdt, ids.xlm] {
        let mut c = usdt_plain_reset_1h(db, ids.usdt, USDT_FIRST_REFERENCE);
        if let Some(spec) = c.usd_reset.as_mut() {
            spec.quote_asset_id = leg;
        }
        let res = ChEnrichmentPass::new(c.clone()).run().await.map(|_| ());
        assert!(
            matches!(
                &res,
                Err(ChEnrichError::ResetPlainModeOnPivotLeg { quote_asset_id }) if *quote_asset_id == leg
            ),
            "leg {leg}: the pass must refuse the plain mode before the oracle-shadow \
             query, got {res:?}"
        );
        for dry_run in [true, false] {
            let res = CoarseRepairDriver::with_client(
                client.clone(),
                CoarseRepairConfig {
                    enrich: c.clone(),
                    start_month: 202_102,
                    end_month: 202_102,
                    snapshot: false,
                    dry_run,
                    one_shot: true,
                    deadline: None,
                },
            )
            .run()
            .await
            .map(|_| ());
            assert!(
                matches!(
                    &res,
                    Err(ChEnrichError::ResetPlainModeOnPivotLeg { quote_asset_id }) if *quote_asset_id == leg
                ),
                "leg {leg}, dry_run={dry_run}: the driver must refuse the plain mode \
                 before the oracle-shadow query, got {res:?}"
            );
        }
    }
    assert_eq!(readings().await, 2, "no oracle reading may be touched");
    assert_0208_subjects_untouched(&client, db).await;

    // The fix the refusal names: the 0228 mode, bounded below the readings.
    let stats = ChEnrichmentPass::new(usdt_pivot_reset_1h(db, ids.usdt, USDT_FIRST_REFERENCE))
        .run()
        .await
        .unwrap();
    assert_eq!(
        stats.rows_reset, 5,
        "the 0228 mode must be admitted with the live readings in place"
    );
    assert_eq!(readings().await, 2, "the readings are still there");

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// Per table, end to end (review IN-06): the guard measures the first
/// reference on the pass's OWN table. `_4h` holds the 2021-02-07 16:00 bucket
/// (it contains the 19:00 trade); `_1h` starts at 19:00. The same epoch,
/// 16:00, is admitted on `_4h` and refused on `_1h` — and on `_4h` the
/// incident's midnight epoch is refused against 16:00, not 19:00.
///
/// A guard that always read `_1h` would refuse the `_4h` reset; one that always
/// read `_4h` would admit the `_1h` one. Checked through
/// `assert_reset_is_admissible`, the list the driver runs before any write, on
/// task 0228 mode specs (the only mode that re-opens the USDT leg).
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn the_epoch_is_measured_on_the_pass_s_own_table() {
    let db = "it_enrich_0208_per_table";
    let client = setup_0208(db, false).await;
    let ids = Ids::fetch(&client).await;
    let bucket_4h = 1_612_713_600u32; // 2021-02-07 16:00 UTC
    client
        .query(&format!(
            "INSERT INTO {db}.price_ohlcv_4h \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) VALUES \
             ({bucket_4h}, {USDT}, {USDC},'sdex', 0.13,0.13,0.13,0.13, 5000,650, 0,0, 0.13, 5,1)"
        ))
        .execute()
        .await
        .unwrap();

    let on = |table: &str, not_before: u32| {
        let mut c = usdt_pivot_reset_1h(db, ids.usdt, not_before);
        c.table = table.to_string();
        c
    };

    let res = ChEnrichmentPass::new(on("price_ohlcv_4h", bucket_4h))
        .assert_reset_is_admissible()
        .await;
    assert!(
        res.is_ok(),
        "_4h's own first reference is the 16:00 bucket, so 16:00 is admitted there, got {res:?}"
    );

    let res = ChEnrichmentPass::new(on("price_ohlcv_1h", bucket_4h))
        .assert_reset_is_admissible()
        .await;
    assert!(
        matches!(
            &res,
            Err(ChEnrichError::ResetEpochBelowReference {
                not_before,
                first_reference,
                table,
                ..
            }) if *not_before == bucket_4h
                && *first_reference == USDT_FIRST_REFERENCE
                && table == "price_ohlcv_1h"
        ),
        "on _1h 16:00 is below the 19:00 first reference, got {res:?}"
    );

    let res = ChEnrichmentPass::new(on("price_ohlcv_4h", INCIDENT_EPOCH))
        .assert_reset_is_admissible()
        .await;
    assert!(
        matches!(
            &res,
            Err(ChEnrichError::ResetEpochBelowReference {
                not_before,
                first_reference,
                table,
                ..
            }) if *not_before == INCIDENT_EPOCH
                && *first_reference == bucket_4h
                && table == "price_ohlcv_4h"
        ),
        "on _4h the midnight epoch is refused against the 16:00 bucket, got {res:?}"
    );

    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

// --- Task 0331: pre-2021 candles priced from the hourly XLM/USD rate ---

const USDX: AssetFixture = AssetFixture::new("USD", "classic", "GUSDX", "");
/// 2020-06-01 00:00 UTC, a Monday.
const D0331: u32 = 1_590_969_600;
const H1: &str = "price_ohlcv_1h";
const WIDE: [&str; 4] = [
    "price_ohlcv_4h",
    "price_ohlcv_1d",
    "price_ohlcv_1w",
    "price_ohlcv_1M",
];
const END: u32 = PRE_USDC_END_S;

const fn h(n: u32) -> u32 {
    D0331 + n * 3600
}

/// (ts, rate, method) of `('native','XLM','')` rows in `usd_rate`.
type Rate = (u32, f64, &'static str);
/// (label, table, ts, asset, quote, close, volume_base, volume_quote, close_usd, volume_quote_usd)
#[rustfmt::skip]
type Leg = (&'static str, &'static str, u32, AssetFixture<'static>, AssetFixture<'static>, f64, f64, f64, f64, f64);

const XLM_RATE: (&str, &str, &str, &str) = ("native", "XLM", "", XLM_RATE_SOURCE);
/// An `external` XLM row from another source, which no 0331 reader may take:
/// at h(30) it would price the h(48) and h(53) legs.
const OTHER_XLM_RATE: (&str, &str, &str, &str) = ("native", "XLM", "", "other-source");
const RATES_0331: &[Rate] = &[
    (h(10), 0.25, "external"),
    (h(23), 0.20, "external"),
    (h(24), 0.50, "external"),
    (h(29), 0.40, "external"),
    (h(11), 9.0, "external-candidate"),
    (h(81), 0.25, "external"),
    (END - 3600, 0.30, "external"),
];

// No dollar-quoted expectation equals par: a token is 5 XLM via USDT/XLM, 3 via
// XLM/USDX and 4.5 where both USDT orientations pool at h(13). Wide tiers are
// Σ of their hours' USD volume and close × the last priced hour's ratio.
#[rustfmt::skip]
const LEGS_0331: &[Leg] = &[
    ("FOO/XLM 1h", H1, h(10), FOO, XLM, 10.0, 3.0, 30.0, 2.5, 7.5),
    ("FOO/XLM ignores the candidate's 9.0", H1, h(11), FOO, XLM, 10.0, 3.0, 30.0, 2.5, 7.5),
    ("FOO/XLM 23:00 takes 23:00, not midnight", H1, h(23), FOO, XLM, 10.0, 3.0, 30.0, 2.0, 6.0),
    ("FOO/XLM, rate 20 h old", H1, h(48), FOO, XLM, 10.0, 3.0, 30.0, 4.0, 12.0),
    ("FOO/XLM, newest rate 25 h old", H1, h(53), FOO, XLM, 10.0, 3.0, 30.0, 0.0, 0.0),
    ("FOO/XLM, rate 2 h old", H1, h(82), FOO, XLM, 10.0, 3.0, 30.0, 2.5, 7.5),
    ("USDT/XLM", H1, h(10), USDT, XLM, 5.0, 10.0, 50.0, 1.25, 12.5),
    ("XLM/USDX", H1, h(10), XLM, USDX, 0.4, 30.0, 10.0, 0.3, 7.5),
    ("FOO/USDT via USDT/XLM", H1, h(10), FOO, USDT, 2.0, 3.0, 6.0, 2.5, 7.5),
    ("FOO/USDX via XLM/USDX", H1, h(10), FOO, USDX, 2.0, 3.0, 6.0, 1.5, 4.5),
    ("FOO/USDT, market 2 h old", H1, h(12), FOO, USDT, 2.0, 3.0, 6.0, 2.5, 7.5),
    ("USDT/XLM pooled", H1, h(13), USDT, XLM, 5.0, 10.0, 50.0, 1.25, 12.5),
    ("XLM/USDT pooled: XLM's own USD candle", H1, h(13), XLM, USDT, 0.24, 40.0, 10.0, 0.27, 11.25),
    ("FOO/USDT via the pooled market", H1, h(13), FOO, USDT, 2.0, 3.0, 6.0, 2.25, 6.75),
    ("FOO/USDT, market 69 h old", H1, h(82), FOO, USDT, 2.0, 3.0, 6.0, 0.0, 0.0),
    ("FOO/XLM 2021-01-31 23:00", H1, END - 3600, FOO, XLM, 10.0, 3.0, 30.0, 3.0, 9.0),
    ("FOO/XLM at 2021-02-01", H1, END, FOO, XLM, 10.0, 3.0, 30.0, 0.0, 0.0),
    ("XLM/USDC (canonical)", H1, h(10), XLM, USDC, 0.25, 40.0, 10.0, 0.0, 0.0),
    ("FOO/USDC (canonical)", H1, h(10), FOO, USDC, 4.0, 1.0, 4.0, 0.0, 0.0),
    ("4h FOO/XLM", WIDE[0], h(8), FOO, XLM, 10.0, 6.0, 60.0, 2.5, 15.0),
    ("1d FOO/XLM, hours at 0.25 and 0.20", WIDE[1], D0331, FOO, XLM, 10.0, 9.0, 90.0, 2.0, 21.0),
    ("1d FOO/XLM, last hour unpriced", WIDE[1], h(48), FOO, XLM, 10.0, 6.0, 60.0, 4.0, 12.0),
    ("1d FOO/USDT", WIDE[1], D0331, FOO, USDT, 2.0, 9.0, 18.0, 2.25, 21.75),
    ("1w FOO/XLM, hours at three rates", WIDE[2], D0331, FOO, XLM, 10.0, 18.0, 180.0, 2.5, 40.5),
    ("1w FOO/XLM ending at 2021-02-01", WIDE[2], END - 7 * 86_400, FOO, XLM, 10.0, 3.0, 30.0, 3.0, 9.0),
    ("1M FOO/XLM 2021-01", WIDE[3], 1_609_459_200, FOO, XLM, 10.0, 3.0, 30.0, 3.0, 9.0),
    ("1w FOO/XLM at 2021-02-01", WIDE[2], END, FOO, XLM, 10.0, 3.0, 30.0, 0.0, 0.0),
];

async fn seed_leg(client: &Client, db: &str, leg: &Leg) {
    let (_, table, ts, asset, quote, close, vb, vq, _, _) = *leg;
    client
        .query(&format!(
            "INSERT INTO {db}.{table} \
             (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
              volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) \
             VALUES ({ts}, {asset}, {quote}, 'sdex', {close}, {close}, {close}, {close}, \
              {vb}, {vq}, 0, 0, {close}, 1, 1)"
        ))
        .execute()
        .await
        .unwrap();
}

/// (close_usd, volume_quote_usd, version) of a leg, read FINAL.
async fn usd_of(client: &Client, db: &str, leg: &Leg) -> (f64, f64, u64) {
    let (_, table, ts, asset, quote, ..) = *leg;
    client
        .query(&format!(
            "SELECT toFloat64(close_usd), toFloat64(volume_quote_usd), version \
             FROM {db}.{table} FINAL \
             WHERE asset_id = {asset} AND quote_asset_id = {quote} AND timestamp = {ts}"
        ))
        .fetch_one::<(f64, f64, u64)>()
        .await
        .unwrap()
}

async fn setup_0331(db: &str, rates: &[Rate], legs: &[Leg]) -> Client {
    let client = setup_scratch(db).await;
    client
        .query(&assets_insert(db, &[XLM, USDC, USDT, FOO, USDX]))
        .execute()
        .await
        .unwrap();
    for r in rates {
        seed_usd_rate(&client, db, XLM_RATE, *r, 1).await;
    }
    seed_usd_rate(&client, db, OTHER_XLM_RATE, (h(30), 9.0, "external"), 1).await;
    for l in legs {
        seed_leg(&client, db, l).await;
    }
    client
}

fn cfg_0331(db: &str, table: &str) -> ChEnrichConfig {
    ChEnrichConfig {
        table: table.to_string(),
        one_shot: true,
        pre_usdc_xlm_rate: Some(PreUsdcXlmRate::default()),
        ..cfg(db)
    }
}

fn written_in(table: &str) -> u64 {
    LEGS_0331
        .iter()
        .filter(|l| l.1 == table && l.8 != 0.0)
        .count() as u64
}

async fn assert_legs<'a>(
    client: &Client,
    db: &str,
    legs: impl IntoIterator<Item = &'a Leg>,
    scale: impl Fn(&str) -> f64,
) -> Vec<u64> {
    let mut versions = Vec::new();
    for leg in legs {
        let (cu, vqu, v) = usd_of(client, db, leg).await;
        let (want_cu, want_vqu) = (leg.8 * scale(leg.0), leg.9 * scale(leg.0));
        assert!(
            (cu - want_cu).abs() < 1e-9 && (vqu - want_vqu).abs() < 1e-9,
            "{}: got ({cu}, {vqu}), want ({want_cu}, {want_vqu})",
            leg.0
        );
        versions.push(v);
    }
    versions
}

#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn pre_usdc_xlm_rate_prices_xlm_and_dollar_quoted_legs() {
    let db = "test_ch_enrich_pre_usdc_prices";
    let client = setup_0331(db, RATES_0331, LEGS_0331).await;
    let run = async |table: &str| {
        let pass = ChEnrichmentPass::new(cfg_0331(db, table));
        pass.run().await.unwrap().rows_enriched
    };
    assert_eq!(
        run(WIDE[1]).await,
        0,
        "a wide tier before its 1h writes nothing"
    );
    for table in std::iter::once(H1).chain(WIDE) {
        assert_eq!(run(table).await, written_in(table), "{table}");
    }
    let versions = assert_legs(&client, db, LEGS_0331, |_| 1.0).await;
    // Only written rows bump their version; unreachable and out-of-scope ones stay at 1.
    let want: Vec<u64> = LEGS_0331
        .iter()
        .map(|l| 1 + u64::from(l.8 != 0.0))
        .collect();
    assert_eq!(versions, want);
    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn pre_usdc_xlm_rate_rewrites_only_values_that_differ() {
    let db = "test_ch_enrich_pre_usdc_rewrite";
    let client = setup_0331(db, RATES_0331, LEGS_0331).await;
    let run = async |pivot_window_s| {
        let pass = ChEnrichmentPass::new(ChEnrichConfig {
            pivot_window_s,
            ..cfg_0331(db, H1)
        });
        let stats = pass.run().await.unwrap();
        (stats.rows_enriched, stats.rows_reset)
    };
    let h1 = || LEGS_0331.iter().filter(|l| l.1 == H1);
    assert_eq!(run(86_400).await, (written_in(H1), 0));
    let first = assert_legs(&client, db, h1(), |_| 1.0).await;

    assert_eq!(
        run(86_400).await,
        (0, 0),
        "a re-run with the same rate writes nothing"
    );
    assert_eq!(
        assert_legs(&client, db, h1(), |_| 1.0).await,
        first,
        "and bumps no version"
    );

    // A corrected h(10) rate re-prices exactly the priced 1h legs of h(10)..h(13).
    seed_usd_rate(&client, db, XLM_RATE, (h(10), 0.5, "external"), 2).await;
    let on_h10: Vec<&str> = h1()
        .filter(|l| (h(10)..=h(13)).contains(&l.2) && l.8 != 0.0)
        .map(|l| l.0)
        .collect();
    assert_eq!(run(86_400).await, (on_h10.len() as u64, 0));
    let doubled = |l: &str| if on_h10.contains(&l) { 2.0 } else { 1.0 };
    assert_legs(&client, db, h1(), doubled).await;

    // A 1 h window can no longer reach the 2 h old USDT market: written back to 0.
    assert_eq!(run(3600).await, (1, 1));
    let narrowed = |l: &str| {
        if l == "FOO/USDT, market 2 h old" {
            0.0
        } else {
            doubled(l)
        }
    };
    assert_legs(&client, db, h1(), narrowed).await;
    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn pre_usdc_xlm_rate_repair_refuses_unpromoted_rates_and_previews_exactly() {
    let driver = |client: &Client, db: &str, dry_run, snapshot| {
        CoarseRepairDriver::with_client(
            client.clone(),
            CoarseRepairConfig {
                enrich: cfg_0331(db, H1),
                start_month: 202_001,
                end_month: 202_103,
                snapshot,
                dry_run,
                one_shot: true,
                deadline: None,
            },
        )
    };
    let refused = |res: &Result<_, ChEnrichError>, why: &str| matches!(res, Err(ChEnrichError::PreUsdcXlmRateRefused(m)) if m.contains(why));
    // (i) Only a staged row: refused before any write, in a dry run too.
    let db = "test_ch_enrich_pre_usdc_refuse";
    let client = setup_0331(db, &[(h(10), 0.25, "external-candidate")], &LEGS_0331[..1]).await;
    for dry_run in [true, false] {
        let res = driver(&client, db, dry_run, false).run().await.map(|_| ());
        assert!(refused(&res, "promote"), "{res:?}");
    }
    assert_eq!(usd_of(&client, db, &LEGS_0331[0]).await.2, 1);
    // (ii) Never combined with a reset.
    let spec = UsdResetSpec {
        quote_asset_id: 1,
        not_before: 1,
        not_after: None,
        require_external_rate: false,
        require_pivot_usdc_rate: false,
    };
    let res = ChEnrichmentPass::new(ChEnrichConfig {
        usd_reset: Some(spec),
        ..cfg_0331(db, H1)
    })
    .assert_reset_is_admissible()
    .await;
    assert!(refused(&res, "--reset-*"), "{res:?}");
    // (iii) Native XLM does not resolve.
    client
        .query(&format!("TRUNCATE TABLE {db}.assets"))
        .execute()
        .await
        .unwrap();
    let res = driver(&client, db, true, false).run().await.map(|_| ());
    assert!(refused(&res, "native XLM"), "{res:?}");
    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();

    // (iv) The dry run reports exactly what the real run then writes; a month
    // with nothing to write is skipped, FREEZE included.
    let db = "test_ch_enrich_pre_usdc_preview";
    let client = setup_0331(db, RATES_0331, LEGS_0331).await;
    // (month, to write / written, left unpriced, set back to 0, frozen)
    let months = async |dry_run, snapshot| {
        let summary = driver(&client, db, dry_run, snapshot).run().await.unwrap();
        let n = |m: &MonthRepair| {
            if dry_run {
                m.zeros_before
            } else {
                m.rows_enriched
            }
        };
        let row = |m: &MonthRepair| {
            let frozen = m.snapshot_name.is_some();
            (m.month, n(m), m.zeros_after, m.rows_reset, frozen)
        };
        summary.months.iter().map(row).collect::<Vec<_>>()
    };
    let want = [(202_006, 13, 2, 0, false), (202_101, 1, 0, 0, false)];
    assert_eq!(months(true, false).await, want);
    assert_eq!(
        usd_of(&client, db, &LEGS_0331[0]).await.2,
        1,
        "the dry run wrote nothing"
    );
    assert_eq!(months(false, false).await, want);
    let rerun = [(202_006, 0, 2, 0, false), (202_101, 0, 0, 0, false)];
    assert_eq!(months(false, true).await, rerun);

    // (v) On 1m a run that would set a priced row back to 0 needs allow_unprice.
    #[rustfmt::skip]
    let legs: &[Leg] = &[
        ("USDT/XLM", "price_ohlcv_1m", h(10), USDT, XLM, 5.0, 10.0, 50.0, 1.25, 12.5),
        ("FOO/USDT, market 2 h old", "price_ohlcv_1m", h(12), FOO, USDT, 2.0, 3.0, 6.0, 2.5, 7.5),
    ];
    for l in legs {
        seed_leg(&client, db, l).await;
    }
    let run = async |pivot_window_s, allow_unprice| {
        ChEnrichmentPass::new(ChEnrichConfig {
            pivot_window_s,
            pre_usdc_xlm_rate: Some(PreUsdcXlmRate { allow_unprice }),
            ..cfg_0331(db, "price_ohlcv_1m")
        })
        .run()
        .await
        .map(|s| (s.rows_enriched, s.rows_reset))
    };
    assert_eq!(run(86_400, false).await.unwrap(), (2, 0));
    let res = run(3600, false).await.map(|_| ());
    assert!(refused(&res, "--allow-unprice"), "{res:?}");
    assert_legs(&client, db, legs, |_| 1.0).await;
    assert_eq!(run(3600, true).await.unwrap(), (1, 1));
    assert_legs(&client, db, &legs[..1], |_| 1.0).await;
    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn pre_usdc_xlm_rate_repair_reaches_across_a_month_edge() {
    let db = "test_ch_enrich_pre_usdc_month_edge";
    let day = |n: u32| D0331 + n * 86_400;
    // 2020-06-29 is a Monday: its week runs into July.
    let (week, jun30, jul1, jul2) = (day(28), day(29), day(30), day(31));
    let rates: &[Rate] = &[
        (jun30 + 10 * 3600, 0.25, "external"),
        (jul1, 0.30, "external"),
        (jul2 + 10 * 3600, 0.20, "external"),
    ];
    #[rustfmt::skip]
    let legs: &[Leg] = &[
        ("USDT/XLM 06-30 20:00", H1, jun30 + 20 * 3600, USDT, XLM, 5.0, 10.0, 50.0, 1.25, 12.5),
        ("FOO/USDT 07-01 via June's market", H1, jul1, FOO, USDT, 2.0, 3.0, 6.0, 3.0, 9.0),
        ("FOO/XLM 06-30 10:00", H1, jun30 + 10 * 3600, FOO, XLM, 10.0, 3.0, 30.0, 2.5, 7.5),
        ("FOO/XLM 07-02 10:00", H1, jul2 + 10 * 3600, FOO, XLM, 10.0, 3.0, 30.0, 2.0, 6.0),
        ("1w FOO/XLM from 06-29 rolls up July's hour", WIDE[2], week, FOO, XLM, 10.0, 6.0, 60.0, 2.0, 13.5),
    ];
    let client = setup_0331(db, rates, legs).await;
    for table in [H1, WIDE[2]] {
        CoarseRepairDriver::with_client(
            client.clone(),
            CoarseRepairConfig {
                enrich: cfg_0331(db, table),
                start_month: 202_006,
                end_month: 202_007,
                snapshot: false,
                dry_run: false,
                one_shot: true,
                deadline: None,
            },
        )
        .run()
        .await
        .unwrap();
    }
    assert_legs(&client, db, legs, |_| 1.0).await;
    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}

/// A wide tier's USD volume is a Σ of its hours; past Decimal(38, 14) it is
/// written as 0, never as the sum wrapped negative (three hours of 6e23 do).
#[tokio::test]
#[ignore = "requires ClickHouse — run via tools/scripts/ignored-tests.sh (CI runs it)"]
async fn pre_usdc_xlm_rate_rollup_volume_never_wraps() {
    let db = "test_ch_enrich_pre_usdc_rollup_overflow";
    #[rustfmt::skip]
    let day: Leg = ("1d FOO/XLM over three huge hours", WIDE[1], D0331, FOO, XLM, 10.0, 9.0, 90.0, 2.5, 0.0);
    let client = setup_0331(db, RATES_0331, &[day]).await;
    for ts in [h(10), h(11), h(12)] {
        client
            .query(&format!(
                "INSERT INTO {db}.{H1} \
                 (timestamp, asset_id, quote_asset_id, source, open, high, low, close, \
                  volume_base, volume_quote, volume_quote_usd, close_usd, vwap, trade_count, version) \
                 VALUES ({ts}, {FOO}, {XLM}, 'sdex', 10, 10, 10, 10, 3, 30, \
                  '600000000000000000000000', 2.5, 10, 1, 1)"
            ))
            .execute()
            .await
            .unwrap();
    }
    let pass = ChEnrichmentPass::new(cfg_0331(db, WIDE[1]));
    assert_eq!(pass.run().await.unwrap().rows_enriched, 1);
    assert_legs(&client, db, &[day], |_| 1.0).await;
    client
        .query(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}
