-- prices ClickHouse schema — production DDL (task 0060, mirrors BE
-- crates/db-clickhouse/schema/init.sql layout).
--
-- Single source of truth for the `prices` database. Applied by:
--   - the prices-clickhouse-init binary (local dev / CI schema-apply)
--   - cargo run -p prices-clickhouse --bin prices-clickhouse-init
--   - docker-entrypoint-initdb.d on first ClickHouse start
--
-- All statements are idempotent (CREATE … IF NOT EXISTS); applying twice
-- is a no-op. Keep this file free of inline string literals containing `;`
-- and of block comments — the Rust applier splits naively on `;` and strips
-- `-- …` line comments only (see src/lib.rs::split_statements).
--
-- ## Design references
--   - ADR 0003 — price_ohlcv PK includes quote_asset_id
--   - ADR 0004 — per-source rows; cross-source merge at read time
--   - ADR 0007 — live data sink on shared Hetzner ClickHouse
--   - docs/database-schema/database-schema-overview.md — full design
--
-- ## Column-type contract (load-bearing)
-- The tables the SDEX/soroban backfill writer touches — `assets`,
-- `price_ohlcv_1m`, `backfill_sdex_ledgers` — MUST keep these exact column
-- names and types. The ingest writer lives in
-- packages/prices-ingest-core/src/writer.rs and is NAME-routed, not positional
-- (task 0286): the clickhouse crate emits `INSERT INTO t(<struct field names>)
-- FORMAT RowBinary`, so a column MISSING from the Row struct does not error —
-- it silently takes this file's column DEFAULT. That is why
-- prices_clickhouse::CANDLE_COLUMNS pins the DDL below and
-- CANDLE_WRITER_COLUMNS the writer's field names, with a unit test on each
-- side. Do not add, reorder or retype a candle column without updating both
-- lists and the Row structs.
--
-- ## asset_id is derived by ClickHouse (task 0139)
-- Every asset id is xxh3 of the identity, rendered by prices_clickhouse::asset_id
-- (a unit test pins each expression below to its rendering). No writer sends an
-- id: `assets` computes it (MATERIALIZED, so naming it is refused), and candle
-- and oracle writers send the identity in EPHEMERAL columns that the id's
-- DEFAULT reads. DEFAULT rather than MATERIALIZED on those, because the rollup
-- MVs and enrichment copy ids between tiers with INSERT … SELECT. A CHECK
-- refuses 0 and the id of a blank identity wherever an id must be an asset's.
--
-- ## Engine assignment
--   - OHLCV fact tables       → ReplacingMergeTree(version), monthly partitions
--   - state / registry tables → ReplacingMergeTree(updated_at)
--   - oracle reference table  → MergeTree (append-only), monthly partitions
--
-- ## Rollup chain
-- The _15m … _1M granularities are populated in production by the refreshable
-- MV chain in schema/rollups.sql (mechanism finalised in task 0051). Backfill
-- streams instead PRE-ROLL the coarse granularities with an explicit
-- INSERT … SELECT … FROM _1m FINAL GROUP BY bucket (overview §3.2). The MV
-- chain is intentionally NOT part of init.sql so schema-apply stays version-
-- agnostic (refreshable MVs need ClickHouse ≥ 23.12 + an experimental flag).

CREATE DATABASE IF NOT EXISTS prices;

----------------------------------------------------------------------
-- Asset registry (ReplacingMergeTree, last-write-wins on updated_at)
-- §3.1. Populated by the backfill's AssetRegistry and, in production, the
-- Asset Discovery Lambda. asset_id is derived from the identity (task 0139):
-- two identities can never share one, so `FINAL` keeps one row per id.
----------------------------------------------------------------------

CREATE TABLE IF NOT EXISTS prices.assets (
    asset_id         UInt64        MATERIALIZED xxh3(concat(asset_code, ':', issuer_address, ':', contract_address)),
    asset_code       String,
    asset_type       String,
    issuer_address   String        DEFAULT '',
    contract_address String        DEFAULT '',
    sac_address      String        DEFAULT '',
    -- DEPRECATED (task 0067): enrichment moved to the single-writer
    -- `prices.asset_metadata`. Neither written nor read — do NOT wire a writer
    -- here (that re-arms the two-writer RMT clobber). Kept only to avoid a
    -- destructive DROP; safe to remove once no env references it.
    home_domain      String        DEFAULT '',
    is_active        UInt8         DEFAULT 1,
    created_at       DateTime      DEFAULT now(),
    updated_at       DateTime      DEFAULT now(),
    CONSTRAINT asset_id_derived CHECK asset_id != 0 AND asset_id != xxh3(concat('', ':', '', ':', ''))
)
ENGINE = ReplacingMergeTree(updated_at)
ORDER BY (asset_code, issuer_address, contract_address)
SETTINGS index_granularity = 8192;

-- The SAC contract address that wraps a classic asset (task 0061 §12.4): the
-- §12.4 collapse is write-time, so a SAC-wrapped leg's price lives under the
-- classic identity. This column lets a read-time consumer resolve their SAC
-- contract address back to the classic asset (see prices.identity_by_contract).
-- Added to the base CREATE; idempotent ALTER for pre-0061 databases.
ALTER TABLE prices.assets ADD COLUMN IF NOT EXISTS sac_address String DEFAULT '' AFTER contract_address;

----------------------------------------------------------------------
-- Asset enrichment (ReplacingMergeTree, last-write-wins on updated_at) — §0067.
-- SINGLE-WRITER table: only the discovery/enrichment worker writes here. Split
-- out of `prices.assets` because that table is a full-row-replace RMT with TWO
-- writers (ledger processor + discovery); a full-row `write_assets` re-emit
-- would clobber any enrichment column set on the shared row back to its default.
-- Keeping enrichment in its own single-writer table (same pattern as
-- `asset_supply`) makes it survive, and read views LEFT JOIN it. `home_domain`
-- stays as a DEFAULT '' column on `assets` for back-compat but is no longer read.
----------------------------------------------------------------------

CREATE TABLE IF NOT EXISTS prices.asset_metadata (
    asset_id     UInt64,
    home_domain  String        DEFAULT '',
    updated_at   DateTime      DEFAULT now()
)
ENGINE = ReplacingMergeTree(updated_at)
ORDER BY (asset_id)
SETTINGS index_granularity = 8192;

----------------------------------------------------------------------
-- 1-minute OHLCV candles, per-source rows (ADR 0004). Live writes from the
-- Prices Ledger Processor; backfill streams write here with source in
-- ('sdex','phoenix','soroswap','aquarius','sushiswap','comet','curve'). version =
-- ledger_seq × 1000 + intra-ledger order; ReplacingMergeTree(version) collapses
-- duplicate PKs. §3.2.
--
-- Price semantics (task 0286, ADR 0287): open/high/low/close come ONLY from the
-- bucket's PRICE-FORMING fills — open is the first such fill and close the last,
-- in fill order; high/low are their extremes. A bucket with none has no price
-- (all four zero) but keeps its volumes and trade_count. pf_trade_count,
-- pf_volume and pf_price_volume are that price-forming subset's count, base
-- volume and Σ price × base volume. Their DEFAULT expressions give a pre-0286
-- row its OLD meaning (every fill was price-forming); only a re-ingest changes
-- that (0286 phase 3).
--
-- DEPLOY ORDER for 0286 (task §4.9 — this order, not any other):
--   1. this schema,
--   2. enrichment worker + the coarse sweep + prices-api,
--   3. the rollup MV re-CREATE,
--   4. ingest LAST (ledger-processor, backfill binaries).
-- Reason: a pre-0286 MV takes min(low) over a dust-only minute and turns the new
-- zero low into a zero low for the whole coarse bucket, and pre-0286 enrichment
-- re-inserts a candle row WITHOUT the pf columns, so they fall back to the
-- DEFAULT expressions above and a dust-only minute starts reporting itself as
-- fully price-forming. Both are silent. Shipping ingest last means nothing
-- writes a zero-priced row until everything downstream understands one.
----------------------------------------------------------------------

CREATE TABLE IF NOT EXISTS prices.price_ohlcv_1m (
    timestamp        DateTime      CODEC(DoubleDelta),
    asset_id         UInt64        DEFAULT xxh3(concat(base_code, ':', base_issuer, ':', base_contract)),
    quote_asset_id   UInt64        DEFAULT xxh3(concat(quote_code, ':', quote_issuer, ':', quote_contract)),
    source           LowCardinality(String),
    open             Decimal(38, 14),
    high             Decimal(38, 14),
    low              Decimal(38, 14),
    close            Decimal(38, 14),
    volume_base      Decimal(38, 14) DEFAULT 0,
    volume_quote     Decimal(38, 14) DEFAULT 0,
    volume_quote_usd Decimal(38, 14) DEFAULT 0,
    close_usd        Decimal(38, 14) DEFAULT 0,
    vwap             Decimal(38, 14),
    trade_count      UInt32        DEFAULT 0,
    version          UInt64,
    pf_trade_count   UInt32          DEFAULT trade_count,
    pf_volume        Decimal(38, 14) DEFAULT volume_base,
    pf_price_volume  Decimal(38, 14) DEFAULT volume_quote,
    -- The identities the writer sends (task 0139). Not stored: the ids above
    -- are their xxh3. Native XLM is code 'XLM' with empty issuer and contract.
    base_code        String EPHEMERAL,
    base_issuer      String EPHEMERAL,
    base_contract    String EPHEMERAL,
    quote_code       String EPHEMERAL,
    quote_issuer     String EPHEMERAL,
    quote_contract   String EPHEMERAL,
    CONSTRAINT asset_ids_derived CHECK asset_id != 0 AND asset_id != xxh3(concat('', ':', '', ':', '')) AND quote_asset_id != 0 AND quote_asset_id != xxh3(concat('', ':', '', ':', ''))
)
ENGINE = ReplacingMergeTree(version)
PARTITION BY toYYYYMM(timestamp)
ORDER BY (asset_id, quote_asset_id, source, timestamp)
SETTINGS index_granularity = 8192;

-- Rolled granularities — identical shape/engine/partition/order to _1m
-- (CREATE … AS copies the full schema). Populated by the rollup chain
-- (schema/rollups.sql) live, or pre-rolled by the backfill.

CREATE TABLE IF NOT EXISTS prices.price_ohlcv_15m AS prices.price_ohlcv_1m;
CREATE TABLE IF NOT EXISTS prices.price_ohlcv_1h  AS prices.price_ohlcv_1m;
CREATE TABLE IF NOT EXISTS prices.price_ohlcv_4h  AS prices.price_ohlcv_1m;
CREATE TABLE IF NOT EXISTS prices.price_ohlcv_1d  AS prices.price_ohlcv_1m;
CREATE TABLE IF NOT EXISTS prices.price_ohlcv_1w  AS prices.price_ohlcv_1m;
CREATE TABLE IF NOT EXISTS prices.price_ohlcv_1M  AS prices.price_ohlcv_1m;

-- Historical USD close (task 0061). close_usd = oracle_usd × close, computed at
-- enrichment time (DEFAULT 0 until the enrichment pass fills it, mirroring
-- volume_quote_usd).
--
-- ⚠️ That 0 is a SENTINEL with four meanings, kept on purpose (ADR 0292): not yet
-- enriched; never priceable (no oracle or reference market for the quote asset);
-- genuinely zero (assumed not to occur); and — since ADR 0287 — "this bucket has
-- no price" (`pf_trade_count = 0`, so `close = 0` and `rate × 0 = 0`, permanent
-- and correct). No aggregate may read it as a number: every reader and its guard
-- is listed in docs/database-schema/close-usd-zero-guardrails.md, and a new one
-- belongs there in the same PR. Added to the base CREATE above so fresh AS-copies inherit
-- it; these idempotent ALTERs add it to databases created before 0061, where the
-- AS-copies do NOT inherit a post-hoc base-table ALTER — so apply per table.
ALTER TABLE prices.price_ohlcv_1m  ADD COLUMN IF NOT EXISTS close_usd Decimal(38, 14) DEFAULT 0 AFTER volume_quote_usd;
ALTER TABLE prices.price_ohlcv_15m ADD COLUMN IF NOT EXISTS close_usd Decimal(38, 14) DEFAULT 0 AFTER volume_quote_usd;
ALTER TABLE prices.price_ohlcv_1h  ADD COLUMN IF NOT EXISTS close_usd Decimal(38, 14) DEFAULT 0 AFTER volume_quote_usd;
ALTER TABLE prices.price_ohlcv_4h  ADD COLUMN IF NOT EXISTS close_usd Decimal(38, 14) DEFAULT 0 AFTER volume_quote_usd;
ALTER TABLE prices.price_ohlcv_1d  ADD COLUMN IF NOT EXISTS close_usd Decimal(38, 14) DEFAULT 0 AFTER volume_quote_usd;
ALTER TABLE prices.price_ohlcv_1w  ADD COLUMN IF NOT EXISTS close_usd Decimal(38, 14) DEFAULT 0 AFTER volume_quote_usd;
ALTER TABLE prices.price_ohlcv_1M  ADD COLUMN IF NOT EXISTS close_usd Decimal(38, 14) DEFAULT 0 AFTER volume_quote_usd;

-- Price-forming aggregates (task 0286, ADR 0287). Added to the base CREATE
-- above so fresh AS-copies inherit them; these idempotent ALTERs add them to
-- databases created before 0286, where the AS-copies do NOT inherit a post-hoc
-- base-table ALTER — so apply per table, exactly like close_usd above. They run
-- AFTER the close_usd block on purpose: a pre-0061 database must get close_usd
-- into its mid-table position first.
--
-- The DEFAULT expressions are what make this migration safe on a live database.
-- ClickHouse computes a DEFAULT over other columns on READ for parts written
-- before the ALTER, so every existing candle keeps reporting the pre-0286
-- meaning (every fill was price-forming) instead of reading zero. Nothing is
-- rewritten and no history is re-rolled in phase 1 (task 0286 §4.9).
ALTER TABLE prices.price_ohlcv_1m
    ADD COLUMN IF NOT EXISTS pf_trade_count UInt32 DEFAULT trade_count AFTER version,
    ADD COLUMN IF NOT EXISTS pf_volume Decimal(38, 14) DEFAULT volume_base AFTER pf_trade_count,
    ADD COLUMN IF NOT EXISTS pf_price_volume Decimal(38, 14) DEFAULT volume_quote AFTER pf_volume;
ALTER TABLE prices.price_ohlcv_15m
    ADD COLUMN IF NOT EXISTS pf_trade_count UInt32 DEFAULT trade_count AFTER version,
    ADD COLUMN IF NOT EXISTS pf_volume Decimal(38, 14) DEFAULT volume_base AFTER pf_trade_count,
    ADD COLUMN IF NOT EXISTS pf_price_volume Decimal(38, 14) DEFAULT volume_quote AFTER pf_volume;
ALTER TABLE prices.price_ohlcv_1h
    ADD COLUMN IF NOT EXISTS pf_trade_count UInt32 DEFAULT trade_count AFTER version,
    ADD COLUMN IF NOT EXISTS pf_volume Decimal(38, 14) DEFAULT volume_base AFTER pf_trade_count,
    ADD COLUMN IF NOT EXISTS pf_price_volume Decimal(38, 14) DEFAULT volume_quote AFTER pf_volume;
ALTER TABLE prices.price_ohlcv_4h
    ADD COLUMN IF NOT EXISTS pf_trade_count UInt32 DEFAULT trade_count AFTER version,
    ADD COLUMN IF NOT EXISTS pf_volume Decimal(38, 14) DEFAULT volume_base AFTER pf_trade_count,
    ADD COLUMN IF NOT EXISTS pf_price_volume Decimal(38, 14) DEFAULT volume_quote AFTER pf_volume;
ALTER TABLE prices.price_ohlcv_1d
    ADD COLUMN IF NOT EXISTS pf_trade_count UInt32 DEFAULT trade_count AFTER version,
    ADD COLUMN IF NOT EXISTS pf_volume Decimal(38, 14) DEFAULT volume_base AFTER pf_trade_count,
    ADD COLUMN IF NOT EXISTS pf_price_volume Decimal(38, 14) DEFAULT volume_quote AFTER pf_volume;
ALTER TABLE prices.price_ohlcv_1w
    ADD COLUMN IF NOT EXISTS pf_trade_count UInt32 DEFAULT trade_count AFTER version,
    ADD COLUMN IF NOT EXISTS pf_volume Decimal(38, 14) DEFAULT volume_base AFTER pf_trade_count,
    ADD COLUMN IF NOT EXISTS pf_price_volume Decimal(38, 14) DEFAULT volume_quote AFTER pf_volume;
ALTER TABLE prices.price_ohlcv_1M
    ADD COLUMN IF NOT EXISTS pf_trade_count UInt32 DEFAULT trade_count AFTER version,
    ADD COLUMN IF NOT EXISTS pf_volume Decimal(38, 14) DEFAULT volume_base AFTER pf_trade_count,
    ADD COLUMN IF NOT EXISTS pf_price_volume Decimal(38, 14) DEFAULT volume_quote AFTER pf_volume;

----------------------------------------------------------------------
-- Current per-asset state (§3.3). One row per asset. Written by the Current
-- Price Updater Lambda; not exercised by the backfill (current-state, not
-- historical). Included for schema completeness.
----------------------------------------------------------------------

CREATE TABLE IF NOT EXISTS prices.current_prices (
    asset_id         UInt64,
    price_usd        Decimal(38, 14),
    price_xlm        Decimal(38, 14),
    change_24h_pct   Decimal(10, 4),
    change_7d_pct    Decimal(10, 4),
    volume_24h_usd   Decimal(38, 14),
    market_cap_usd   Decimal(38, 14),
    vwap_24h         Decimal(38, 14),
    sources          String,
    updated_at       DateTime      DEFAULT now(),
    method           LowCardinality(String) DEFAULT '',
    as_of            DateTime      DEFAULT toDateTime(0),
    price_status     LowCardinality(String) DEFAULT '',
    price_basis      LowCardinality(String) DEFAULT ''
)
ENGINE = ReplacingMergeTree(updated_at)
ORDER BY (asset_id)
SETTINGS index_granularity = 8192;

-- Price provenance (task 0178). Extends [[0165]]'s price_usd_series vocabulary
-- to the tip surface, so a consumer can tell a MEASURED 1.0000 from a filled
-- one — without it, `price_usd` repeats the `close_usd = 0` mistake of one
-- value meaning several things.
--
--   'traded' — a real aggregate of candles some pricing tier already priced.
--   'oracle' — a measured depeg-aware rate from prices.usd_rate. USDC ONLY;
--              see the allowlist warning in current.sql before widening it.
--   ''       — the "unavailable" SENTINEL, not a vocabulary word: the asset has
--              no priced candle in the window, so `price_usd` is the 0 sentinel
--              and no method applies. This column is non-nullable like every
--              other column on this table, so absence must be a value.
--   'peg'    — reserved by 0165 and deliberately NOT emitted here. This surface
--              reads the real rate, so "no measured rate was available" is
--              never true of it.
--
-- ⚠️ Do NOT conflate with prices.usd_rate.method, which is a RATE-provenance
-- enum ('oracle'/'peg'/'pivot'/'pivot2') answering a different question. 0165
-- made them distinct deliberately (views.sql:171-174).
--
-- Idempotent ALTER for databases created before 0178, mirroring the close_usd
-- pattern above.
ALTER TABLE prices.current_prices ADD COLUMN IF NOT EXISTS method LowCardinality(String) DEFAULT '' AFTER updated_at;

-- The price's own age and what kind of price it is (task 0216). `updated_at` is
-- when this snapshot was REFRESHED — every row carries a timestamp a minute old
-- no matter how old the price is — so before these two columns no consumer
-- could apply a freshness policy at all.
--
--   as_of        — the timestamp of the candle `price_usd` was read from, i.e.
--                  the SAME predicate `price_usd` itself is chosen by. For the
--                  oracle arm it is the rate reading's own timestamp.
--   price_status — 'priced'   the price is the asset's newest price-forming
--                             candle (every oracle row reads this too).
--                  'carried'  a real priced close exists, but a NEWER
--                             price-forming candle has not been priced yet.
--                  'unpriced' `price_usd` is the 0 sentinel: no priced candle
--                             in the window, and `method` is '' for the same
--                             reason.
--                  ''         the "not yet rewritten" SENTINEL, not a
--                             vocabulary word: a row this table carries from
--                             before the MV was re-created. It can only be seen
--                             between this ALTER and that re-CREATE.
--
-- Both are non-nullable like every other column here, so absence must be a
-- value — and that is exactly the trap to respect on as_of. `maxIf(timestamp,
-- …)` over a window with no matching candle returns the DateTime DEFAULT, not
-- NULL: 1970-01-01, an ordinary-looking 56-year-old price sitting beside a 0.
-- The MV forces the epoch deliberately whenever there is no price
-- (current.sql's as_of projection) so the API can map exactly that value to ''
-- rather than publishing an age that is a coincidence of an empty aggregate.
--
-- Idempotent ALTERs for databases created before 0216, mirroring the method
-- pattern above. Kept as two statements, one per column, for the same reason
-- the method ALTER is its own statement: each is independently re-runnable.
ALTER TABLE prices.current_prices ADD COLUMN IF NOT EXISTS as_of DateTime DEFAULT toDateTime(0) AFTER method;
ALTER TABLE prices.current_prices ADD COLUMN IF NOT EXISTS price_status LowCardinality(String) DEFAULT '' AFTER as_of;

-- What the price rests on (task 0274). Since 0286 an order-book fill always
-- forms price at the resting offer's N/D, however small — so a 1-stroop fill
-- against an offer nobody else trades prices the asset, and `price_status`
-- (which is about AGE) cannot say so.
--
--   price_basis — 'trades'     at least one priced candle in the 24h window
--                              `price_usd` is read from has a price-forming
--                              fill above ADR 0287's rounding bound, or the
--                              price is the oracle rate.
--                 'offer_dust' every priced candle in that window rests only
--                              on order-book fills below the bound: each
--                              proves an offer existed at that price, not
--                              that the price clears. The price is kept — it
--                              is often right, and nothing here can tell.
--                 ''           no price (`price_usd` = 0), or a row this table
--                              carries from before the MV was re-created.
--
-- The window, not the as_of candle: an asset with real fills whose LATEST
-- print is a 1-stroop ping still reads 'trades'.
ALTER TABLE prices.current_prices ADD COLUMN IF NOT EXISTS price_basis LowCardinality(String) DEFAULT '' AFTER price_status;

----------------------------------------------------------------------
-- Per-asset circulating supply (task 0039 supply worker). Its OWN
-- single-writer table so supply (slow, hourly) and price (fast, per-minute
-- MV) never fight over a shared ReplacingMergeTree row. The current_prices
-- MV LEFT JOINs this for market_cap_usd; NULL/absent supply → NULL market
-- cap (best-effort, general-overview §3.3). Sole writer = the supply worker.
----------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS prices.asset_supply (
    asset_id      UInt64,
    token_supply  Decimal(38, 14),
    fetched_at    DateTime      DEFAULT now()
)
ENGINE = ReplacingMergeTree(fetched_at)
ORDER BY (asset_id)
SETTINGS index_granularity = 8192;

----------------------------------------------------------------------
-- Per-contract Soroban token symbol (task 0210). Soroban tokens carry no
-- asset_code -- the symbol lives on the token contract and is read over RPC.
--
-- Its OWN single-writer table, for two reasons:
--   1. It cannot live in `assets.asset_code`: that column is part of that
--      table's sort key, so amending it writes a SECOND row rather than
--      replacing (one asset_id on two natural identities -- task 0139's live
--      fan-out, deliberately widened).
--   2. It cannot be a column on `asset_metadata`: `write_asset_metadata`
--      replaces the WHOLE row, so a symbol writer and the home_domain writer
--      would clobber each other -- the task-0067 hazard `asset_supply` exists
--      to avoid.
--
-- Keyed on `contract_address`, not `asset_id`: the symbol belongs to the
-- contract, and 10 of the 52 soroban rows share an asset_id with another row
-- (0139), which would make an asset_id-keyed symbol unattributable.
--
-- An empty `symbol` is a NEGATIVE ANSWER, not missing data: it records "asked,
-- and this contract gave nothing usable". `attempts` is what turns a run of
-- those into a permanent sentinel, at MAX_SYMBOL_ATTEMPTS.
--
-- The counter exists because the simulation's `error` field mixes causes that
-- look identical from here: a contract that was never deployed or has no
-- `symbol()` (deterministic, should stop being polled) and a ledger-entry read
-- failure or a node behind the network (transient, must not be recorded as
-- fact). Telling them apart would mean matching on the host's error text, which
-- is a protocol-version detail. Counting observes the difference instead: a
-- deterministic failure repeats and exhausts the counter, a transient one
-- resolves and `attempts` returns to 0.
--
-- The asymmetry is why this is worth a column. A wrong retry costs one RPC call
-- per run; a wrong sentinel publishes an empty symbol that nothing re-polls, and
-- undoing it means hand-editing a ReplacingMergeTree on the shared box.
--
-- Sole writer = the asset-discovery worker's symbol stage.
----------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS prices.asset_symbol (
    contract_address  String,
    symbol            String    DEFAULT '',
    attempts          UInt8     DEFAULT 0,
    fetched_at        DateTime  DEFAULT now()
)
ENGINE = ReplacingMergeTree(fetched_at)
ORDER BY (contract_address)
SETTINGS index_granularity = 8192;

----------------------------------------------------------------------
-- `decimals()` of each pure Soroban token an AMM swap has touched (task 0329).
-- The ingest scales each swap leg's raw i128 amount by its token's decimals.
-- Before this table it assumed 7 for every token, the classic convention, and
-- priced every other token off by 10^(7 - decimals). A classic identity is 7
-- by protocol and needs no row. A SAC the ingest does not yet know as one (its
-- classic asset not seen yet, task 0242) is held as a contract like any token:
-- it is resolved over RPC and gets a row, with 7.
--
-- Written by the ingest itself (live processor, events-backfill, sdex-backfill)
-- the first time a swap names a token it has no row for: one Soroban RPC
-- `decimals()` call, then this row. Never refreshed: decimals are fixed at
-- deploy, the same reasoning as `asset_symbol`. Only answers are stored; a
-- token whose call failed has no row and is asked again later.
--
-- Read in full at cold start. The live processor's init FAILS if the table is
-- absent, so apply this before deploying an ingest that reads it.
----------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS prices.asset_decimals (
    contract_address  String,
    decimals          UInt8,
    fetched_at        DateTime  DEFAULT now()
)
ENGINE = ReplacingMergeTree(fetched_at)
ORDER BY (contract_address)
SETTINGS index_granularity = 8192;

----------------------------------------------------------------------
-- Oracle reference prices (§3.4). ReplacingMergeTree, monthly partitions.
-- Written by the Oracle Fetcher Lambda in production; the backfill writes
-- REFLECTOR/REDSTONE samples decoded from soroban events. raw_data keeps the
-- forensic JSON of the decoded event.
--
-- ReplacingMergeTree (dedup on the full sort key (asset_id, oracle_name,
-- timestamp)) so a re-run / crash-resume that re-decodes the same ledger does
-- not accumulate duplicate samples — matching the idempotent re-INSERT
-- guarantee the price_ohlcv tables get from ReplacingMergeTree(version). Read
-- with FINAL (or rely on background merges) for the collapsed view.
----------------------------------------------------------------------

CREATE TABLE IF NOT EXISTS prices.oracle_prices (
    timestamp     DateTime      CODEC(DoubleDelta),
    asset_id      UInt64        DEFAULT if(concat(asset_code, ':', issuer_address, ':', contract_address) = '::', 0, xxh3(concat(asset_code, ':', issuer_address, ':', contract_address))),
    oracle_name   LowCardinality(String),
    price_usd     Decimal(38, 14),
    raw_data      String        CODEC(ZSTD(3)),
    -- The sampled asset's identity (task 0139). A feed with no asset (REDSTONE)
    -- sends a blank one and is stored under the sentinel id 0.
    asset_code       String EPHEMERAL,
    issuer_address   String EPHEMERAL,
    contract_address String EPHEMERAL
)
ENGINE = ReplacingMergeTree
PARTITION BY toYYYYMM(timestamp)
ORDER BY (asset_id, oracle_name, timestamp)
SETTINGS index_granularity = 8192;

----------------------------------------------------------------------
-- prices.usd_rate — the USD rate of an asset, as a first-class value.
-- Task 0167; shape specified by 0154, scoped by the 0151 decision.
--
-- ## Why this table exists
-- close_usd is not a stored fact, it is a CACHED PRODUCT. All three enrichment
-- tiers compute the same shape (ch_enrich.rs):
--     close_usd = close * <USD rate of the candle's QUOTE asset at that time>
-- The rate is a function of (quote asset, timestamp) ONLY — never of the candle
-- being priced. So today we look the rate up, multiply it into hundreds of
-- millions of rows, and DISCARD it. This table writes it down instead: a handful
-- of assets per bucket rather than one product per candle.
--
-- ⏳ The urgent reason is retention. oracle_prices is pruned at INTERVAL 13
-- MONTH (cleanup-worker/src/lib.rs), so the earliest depeg-aware history ages
-- out permanently. A view CANNOT solve this by joining oracle_prices directly:
-- the published series would MUTATE as rows age out (a bucket reading 0.9993
-- silently reverting to 1.0000), which is why views.sql forbids that join. The
-- rate must be snapshotted into a forever-retained table.
--
-- ## ⚠️ Key is NATURAL IDENTITY, never asset_id
-- Task 0139 is confirmed as genuine asset_id collisions between unrelated
-- assets — measured 2026-08-10 at 3,281 asset_ids serving 6,568 identities
-- (asset_id 4194 is both STW and ARBRIDGE). A rate keyed on asset_id would be
-- ambiguous for exactly those ids and would bake a non-unique key into new
-- infrastructure. Natural identity sidesteps 0139 whichever way its fix lands.
--
-- ## ⚠️ Deliberately ABSENT from cleanup-worker's RETENTION list
-- That list is OPT-IN: a table not named there is retained forever, which is
-- exactly what this table needs. Do NOT "helpfully" add it — adding it would
-- re-create the very expiry problem the table exists to escape.
--
-- ## Resolution rule — ASOF at-or-before, bounded by staleness. NEVER averaged.
-- Rows are OBSERVATIONS at the source's own cadence, not bucket aggregates. A
-- consumer needing the rate at time T takes the newest row with timestamp <= T,
-- and refuses it past a staleness window (unbounded forward-fill would present a
-- three-day-old reading as current). For a bucket-grained consumer such as
-- price_usd_series, T is the BUCKET'S END — i.e. the bucket's closing rate.
--
-- Three reasons this is not an average or a vwap:
--   1. It is the rule the codebase already uses — the oracle tier is an
--      ASOF LEFT JOIN ... ON o.timestamp <= p.timestamp with a staleness floor
--      (ch_enrich.rs), and the XLM pivot forward-fills the same way.
--   2. It COMPOSES ACROSS ALL SIX GRANULARITIES FOR FREE. A daily close is the
--      ASOF at day-end, which IS the last hourly close. Averages do not compose
--      (the mean of hourly means is not the daily mean unless counts match), so
--      an averaging rule would need six definitions plus a consistency proof.
--   3. price_usd_series means "one USD CLOSE per bucket" — a bucket average
--      would be a different statistic wearing the same column name.
-- vwap is impossible regardless: oracle observations carry no volume.
--
-- Accepted cost: a close is more exposed to a single outlier reading at a bucket
-- boundary than an average is. Negligible for peg assets (~0.1% band), and task
-- 0154 ASOFs at the CANDLE's timestamp so the boundary case does not arise there.
--
-- ## Columns
--   method  'oracle'   — a measured reading, polled from Reflector (hops = 0)
--           'external' — a measured reading IMPORTED from an outside USD
--                        series (task 0267, hops = 0). Same standing as
--                        'oracle' as evidence, different provenance: nobody
--                        here polled it. Kept a distinct word because task
--                        0247 forbids publishing an import as 'oracle'.
--           'external-candidate'
--                      — task 0267's PRE-PROMOTION STAGING value. The
--                        `load-external-rate` tool writes every imported row
--                        under this word first, an operator verifies the staged
--                        rows against the runbook's three checks, and only then
--                        does `--promote` add the same observations under
--                        'external'. NO read predicate anywhere names this word:
--                        not the views, not queries_ch::ohlcv_peg_series, and
--                        emphatically not enrichment-worker's
--                        ch_enrich::external_sql, which is what makes staging
--                        safe — unverified rows are inert by construction rather
--                        than by anyone's discipline. Staged rows are never
--                        deleted (they are a different sorting key, see below),
--                        so a promote ADDS a key rather than moving one.
--           'peg'      — the $1 assumption (hops = 0)
--           'pivot'    — via XLM (hops = 1)          } owned by 0154,
--           'pivot2'   — via another rated asset (2) } not written here
--   ⚠️ NO WORD IS COINED FOR THE ENRICHMENT PIVOT, deliberately (task 0228).
--   Since 0228 a pivot-leg candle's stored `close_usd` is the reference asset's
--   own MEASURED close against USDC, scaled by the measured USDC/USD rate from
--   this table (`ch_enrich::pivot_sql` ASOF-joins the 'oracle' series, else the
--   'external' one, at the bucket's end). That composition changes no provenance:
--   `/ohlcv` still labels such a candle `traded`, because the label names how the
--   price was reached — through the reference asset's own market — not which
--   factors the arithmetic carried. The rows READ here are ordinary 'oracle' /
--   'external' rows; nothing new is WRITTEN here on that account.
--   quality — task 0267. The IMPORTING series' own confidence in the day's
--             observation, carried through 1:1 from the composed CSV so a
--             consumer can decide whether to trust it:
--               'measured'          — a real observation from the primary feed
--               'measured-disputed' — observed, but the cross-check between two
--                                     independent sources disagreed beyond the
--                                     composer's spread tolerance
--               'fallback'          — no primary observation for the day; the
--                                     composer substituted its secondary source
--             Every other writer leaves it at the '' DEFAULT — in particular
--             ORACLE ROWS CARRY '', because "how confident was the outside
--             series" is not a question a polled Reflector reading answers.
--             '' therefore means "not applicable", not "unknown quality".
--   ⚠️ ABSENCE IS THE SIGNAL for pre-oracle history. Deep history (before the
--   oracle window, ~2025-09) gets NO ROW, and the consumer's own peg fallback
--   applies. Do NOT write synthetic method='peg' rows at $1 to "fill" it — that
--   makes a fallback indistinguishable from a measurement, which is precisely
--   the close_usd = 0 mistake (one value meaning several things) in a new place.
--
--   That prohibition stands, and 'external' does NOT relax it: an IMPORTED
--   MEASUREMENT is not a synthetic fill. A method='external' row says an
--   outside series observed this rate at this instant — on 2023-03-11 it says
--   0.9681, which no $1 fill could ever say. What the rule forbids is inventing
--   a value, not sourcing one elsewhere. Task 0267's backfill is therefore
--   allowed to reach into deep history where a 'peg' fill would not be.
--
--   ⚠️ There is NO 'assumed-par' here, deliberately, and it is not an omission
--   to "fix". That value exists only on the /ohlcv wire, where it is DERIVED at
--   read time from a candle's close_usd = close signature (see
--   prices-api queries_ch::usd_method_expr). Nothing writes it to this table,
--   because a row asserting "we assumed a dollar" is exactly the synthetic fill
--   the warning above forbids.
--
--   ⚠️ `method` IS PART OF THE SORTING KEY, deliberately. RMT dedups on the
--   sorting key, so without it a 'pivot' row written by 0154 at the same
--   (identity, timestamp) as a measured 'oracle' reading would silently REPLACE
--   it — and the winner would be whichever was written later, not whichever is
--   better evidence. With `method` in the key the two coexist and the consumer
--   chooses. Fixed while the table was still empty; changing a sorting key
--   afterwards means a rebuild.
--
--   version — the write time. A re-run writes nothing (the copy skips
--   observations already stored with the same value), and a genuine upstream
--   CORRECTION at an already-stored timestamp differs in value, so it is
--   re-copied and its higher version wins.
----------------------------------------------------------------------

CREATE TABLE IF NOT EXISTS prices.usd_rate (
    asset_kind        LowCardinality(String),
    asset_code        String,
    issuer_address    String,
    contract_address  String,
    timestamp         DateTime      CODEC(DoubleDelta),
    usd_rate          Decimal(38, 14),
    method            LowCardinality(String),
    reference_asset   String        DEFAULT '',
    hops              UInt8         DEFAULT 0,
    version           UInt64
)
ENGINE = ReplacingMergeTree(version)
PARTITION BY toYYYYMM(timestamp)
ORDER BY (asset_kind, asset_code, issuer_address, contract_address, timestamp, method)
SETTINGS index_granularity = 8192;

-- Idempotent ALTER for databases created before task 0267, mirroring the
-- current_prices.method pattern above. Positioned AFTER reference_asset so the
-- two PROVENANCE columns (which outside series, and how good was its
-- observation) sit together and ahead of the hops/version bookkeeping.
ALTER TABLE prices.usd_rate ADD COLUMN IF NOT EXISTS quality LowCardinality(String) DEFAULT '' AFTER reference_asset;

----------------------------------------------------------------------
-- Backfill bookkeeping.
----------------------------------------------------------------------

-- One row per processed ledger sequence. Resume source: startup queries this
-- to skip already-done ledgers. ReplacingMergeTree dedups re-inserts.
CREATE TABLE IF NOT EXISTS prices.backfill_sdex_ledgers (
    sequence         UInt32
)
ENGINE = ReplacingMergeTree()
ORDER BY (sequence)
SETTINGS index_granularity = 8192;

-- Per-stream progress for GET /backfill/status (§3.5).
CREATE TABLE IF NOT EXISTS prices.backfill_progress (
    task_name        LowCardinality(String),
    start_ledger     UInt64,
    target_ledger    UInt64,
    current_ledger   UInt64,
    status           Enum8('running' = 1, 'paused' = 2, 'completed' = 3, 'error' = 4)
                     DEFAULT 'running',
    last_push_at     Nullable(DateTime),
    started_at       DateTime      DEFAULT now(),
    completed_at     Nullable(DateTime),
    updated_at       DateTime      DEFAULT now()
)
ENGINE = ReplacingMergeTree(updated_at)
ORDER BY (task_name)
SETTINGS index_granularity = 8192;

-- earliest_data_available (overview §4.5; task 0073 producer-half folded into
-- 0053): stored timestamp of the oldest OHLCV row this stream has landed,
-- recorded by the backfill as it lands older candles — NOT computed live via
-- MIN(timestamp) (timestamp is not the sort key → full scan). Nullable: unset
-- until the stream lands its first candle. The `?timeframe=all` backfill_note
-- and /backfill/status read it as-is (O(1)).
ALTER TABLE prices.backfill_progress ADD COLUMN IF NOT EXISTS earliest_data_available Nullable(DateTime) AFTER last_push_at;

-- newest_data_available (task 0053): companion to earliest_data_available — the
-- timestamp of the MOST RECENT OHLCV row this stream has landed. Together the
-- pair is the covered time-window of the stream, and both ends advance
-- monotonically per-partition in the forward single-pass (direction-agnostic,
-- unlike the ledger-directional current_ledger). Nullable: unset until the
-- stream lands its first candle. Read as-is (O(1)); never a live MAX() scan.
ALTER TABLE prices.backfill_progress ADD COLUMN IF NOT EXISTS newest_data_available Nullable(DateTime) AFTER earliest_data_available;

-- ---------------------------------------------------------------------
-- `prices.discovery_state` (task 0054) used to be created here: the cursor of
-- asset-discovery's hourly ledger scan. The scan never ran in production and
-- task 0256 removed it, so a fresh database no longer gets the table. This file
-- is CREATE-IF-NOT-EXISTS only and never drops anything: on a database that
-- already has the (empty) table, dropping it is an operator step — see 0256.
-- ---------------------------------------------------------------------

-- ---------------------------------------------------------------------
-- Unresolved AMM pools (task 0053, decision #3). One row per
-- (contract_id, source): a Soroban contract that emitted a swap-shaped event
-- while absent from the venue registry, so the swap could not be classified to
-- a venue/pool and its volume was dropped. On a clean forward-discovery
-- backfill (AMM window starting at Soroban activation) this table is EMPTY.
-- A still_unresolved=1 row is a genuine extractor gap to investigate:
-- sample_topics carries the event shape; first/last_ledger + swap_count size
-- the dropped volume. still_unresolved=0 means the pool registered later in the
-- run (only its early swaps were dropped). source is 'backfill' or 'live' — the
-- live processor may append the same shape. ReplacingMergeTree(version) with
-- version = last_ledger collapses re-runs on the (contract_id, source) key.
-- ---------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS prices.unresolved_pools (
    contract_id      String,
    source           LowCardinality(String),
    first_ledger     UInt32,
    last_ledger      UInt32,
    swap_count       UInt64,
    sample_topics    String        CODEC(ZSTD(3)),
    still_unresolved UInt8         DEFAULT 1,
    version          UInt64,
    updated_at       DateTime      DEFAULT now()
)
ENGINE = ReplacingMergeTree(version)
ORDER BY (contract_id, source)
SETTINGS index_granularity = 8192;

-- ---------------------------------------------------------------------
-- Discovered AMM pool registry (task 0053, decision #4). One row per pool the
-- forward-discovery backfill classified from a factory event — the persisted
-- output of the in-window registry so a partial re-backfill (a mid-history
-- window) or the live processor can LOAD it instead of re-deriving from Soroban
-- activation (this inverts task 0069: registry-as-output, not required-input).
-- venue = 'soroswap' | 'phoenix' | 'aquarius' | 'sushiswap' (task 0290) | 'comet' (task 0300) | 'curve' (task 0369).
-- token0/token1 are the pair tokens of the pair-backed venues — Soroswap
-- (from `new_pair`), SushiSwap V3 (from `pool_created`) and Curve 2-coin pools
-- (coin 0 / coin 1 from `plain_pool_deployed`, task 0369) — needed because
-- their swap events omit them; pool_type / wasm_hash are Phoenix pool details;
-- both default empty for venues that don't use them. A pair-backed row with
-- blank tokens does NOT resolve: it loads its venue only, and the pool is
-- reported in `prices.unresolved_pools` rather than priced against an empty
-- asset. ReplacingMergeTree(updated_at) on contract_id collapses re-runs;
-- read with FINAL.
-- ---------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS prices.pool_registry (
    contract_id   String,
    venue         LowCardinality(String),
    token0        String        DEFAULT '',
    token1        String        DEFAULT '',
    pool_type     UInt32        DEFAULT 0,
    wasm_hash     String        DEFAULT '',
    updated_at    DateTime      DEFAULT now()
)
ENGINE = ReplacingMergeTree(updated_at)
ORDER BY (contract_id)
SETTINGS index_granularity = 8192;

-- ---------------------------------------------------------------------
-- Live ingestion cursor (task 0064). One row per consumer `id` holding the
-- last contiguous ledger the doorbell-cursor reconcile loop has processed.
-- Replaces the ledger-processor's ephemeral `/tmp` file cursor (StubFileCursor),
-- which was wiped on every Lambda execution-environment recycle and reseeded
-- from the static INITIAL_CURSOR — so the loop rewound to the backfill floor
-- forever and the live frontier could never advance. Durable here, the cursor
-- survives container churn and the processor resumes where it left off.
-- The reconcile loop writes this row LAST each run (after the candle write), so
-- a crash before it re-processes the run (idempotent — RMT candles). Read with
-- FINAL; ReplacingMergeTree(**ledger**) collapses re-writes on the `id` key and
-- keeps the HIGHEST ledger — the cursor is monotonic-forward, so a stray lower
-- write (a spurious re-seed after a transient read error) can never rewind it,
-- and equal-millisecond writes can't tie the way a time-based version would. A
-- deliberate operator rewind therefore needs an explicit DELETE/TRUNCATE, not
-- just a lower INSERT (intentional — accidental rewind is the bug we fixed).
-- `updated_at` is informational (last-written wall time), not the version.
-- Nothing seeds it: with no row the processor stops at its start, until an
-- operator inserts the ledger to start after (infra/README.md §8). A rewind needs
-- that INSERT too, after the DELETE, and it repairs no enriched candle:
-- docs/database-schema/database-schema-overview.md §3.12.
-- ---------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS prices.ingest_cursor (
    id          String,
    ledger      UInt64,
    updated_at  DateTime64(3) DEFAULT now64(3)
)
ENGINE = ReplacingMergeTree(ledger)
ORDER BY (id)
SETTINGS index_granularity = 8192;

-- ---------------------------------------------------------------------
-- Enrichment sweep frontier (task 0111). One row per (table, monthly
-- partition) recording whether the historical USD-enrichment sweep still has
-- work to do there. The scheduled pass is bounded to the newest few partitions
-- (`ENRICH_LIVE_PARTITIONS`); the historical drain walks the rest one partition
-- at a time, and this is how it remembers where it got to across invocations.
--
-- Third instance of the pattern `ingest_cursor` / `backfill_progress`
-- already establish here: a tiny ReplacingMergeTree state
-- table in `prices`, written by our own workers. ~102 partitions × 6 tiers is
-- under 700 rows and well under 100 KB permanently — on a disk we are 3.3% of.
-- Not a materialized view, not in the rollup chain, and NOT in the cleanup
-- worker's retention list.
--
-- 🔴 ADVISORY, NEVER AUTHORITATIVE. The sweep re-confirms a month with a
-- partition-bounded `count_candidates` (~0.2 s) before working it, so a wrong
-- or stale row costs one cheap query and never skipped rows. Skipped rows that
-- read as healthy are precisely the failure class that cost 26 days in task
-- 0215; a performance hint cannot cause it, an authoritative cursor can. A
-- slow-cadence full re-enumeration corrects drift for the same reason.
--
-- `state`:
--   * `pending`   — believed to still hold enrichable zeros.
--   * `exhausted` — a bounded pass made no progress here, so what remains has
--                   no USD reference of any kind. That is the normal terminal
--                   state, not an error: 5.34M rows predate the XLM/USDC
--                   reference market (first candle 2021-02) and are permanently
--                   unpriceable by this design. Marking them exhausted on first
--                   visit is what stops the sweep revisiting them forever,
--                   WITHOUT a hard-coded cutoff constant.
--
-- `version` is monotonic-forward, deliberately mirroring `ingest_cursor`:
-- three invocation attempts run per hour (one EventBridge trigger plus two
-- Lambda async retries), so writes race. RMT(version) keeps the highest, and
-- because the frontier is advisory a race costs duplicated work rather than
-- lost work. An operator rewind therefore needs an explicit DELETE, not a lower
-- INSERT — the same intentional asymmetry as the ingest cursor.
--
-- `zeros_seen` is informational (the count at the last sweep), for drain-progress
-- metrics; never read as a decision input.
-- ---------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS prices.enrichment_frontier (
    tbl         LowCardinality(String),
    month       UInt32,
    state       Enum8('pending' = 1, 'exhausted' = 2),
    zeros_seen  UInt64,
    swept_at    DateTime DEFAULT now(),
    version     UInt64
)
ENGINE = ReplacingMergeTree(version)
ORDER BY (tbl, month)
SETTINGS index_granularity = 8192;
