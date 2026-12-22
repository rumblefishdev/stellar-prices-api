//! Transport-agnostic ClickHouse writer for `prices.*`.
//!
//! Holds a `clickhouse::Client` and knows how to write the shared row shapes
//! (`price_ohlcv_1m`, `assets`, `oracle_prices`) and load the asset registry.
//! It does **not** care how the client was built: a plaintext local-dev client
//! ([`OhlcvWriter::plaintext`]) and the task-0052 mTLS client (passed to
//! [`OhlcvWriter::new`]) are both just a `clickhouse::Client`, so the same
//! writer serves the local backfill and the live Lambda's remote mTLS sink.
//!
//! Backfill-only bookkeeping (`backfill_sdex_ledgers` resume set) is **not**
//! here — it lives in `sdex-backfill`'s thin wrapper, since the live Lambda
//! uses its own doorbell cursor instead.

use clickhouse::Client;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use tracing::info;

use crate::bucket::OhlcvCandle;
use crate::canonical::{AssetIdentity, AssetRegistry};
use crate::decimals::DecimalsRow;
use crate::error::IngestError;
use crate::price::CANDLE_PRICE_SCALE;
use crate::registry_io::PoolRegistryRow;
use crate::soroban::Registries;

/// Earliest plausible oracle observation, as an epoch second. Anything at or
/// below this is a task-0086 unit bug (real epoch divided by ~1000, landing in
/// 1970-01), not a real reading — no oracle we poll existed before Soroban.
/// Used to keep that junk out of the forever-retained `prices.usd_rate`.
pub const ORACLE_EPOCH_FLOOR: u32 = 1_577_836_800; // 2020-01-01T00:00:00Z

/// Convert a `Decimal` to the `i128` mantissa ClickHouse expects for a
/// `Decimal(38, 14)` column. Saturates rather than panicking: AMM
/// amounts/prices are i128-derived and can exceed the 38-digit budget, and an
/// out-of-range value should clamp, not abort the whole run.
pub fn decimal_to_i128(d: Decimal) -> i128 {
    // The same rounding `price::price_survives_column_scale` asks its question
    // with: a price this turns into 0 must never have been price-forming
    // (task 0286, VERIFY-0286-local discrepancy 4).
    let d = d.round_dp(CANDLE_PRICE_SCALE);
    let factor = 10i128.pow(CANDLE_PRICE_SCALE - d.scale());
    d.mantissa().saturating_mul(factor)
}

/// A ClickHouse writer over `prices.*`. Cheap to clone (the client is).
#[derive(Clone)]
pub struct OhlcvWriter {
    client: Client,
}

impl OhlcvWriter {
    /// Wrap an already-built client (e.g. the mTLS client from
    /// `prices_clickhouse::mtls::client_from_lambda_env`).
    pub fn new(client: Client) -> Self {
        Self { client }
    }

    /// Build a plaintext client for local-dev / Docker ClickHouse.
    pub fn plaintext(url: &str) -> Self {
        Self {
            client: Client::default().with_url(url),
        }
    }

    /// Borrow the underlying client (e.g. for backfill-only resume queries).
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Cheap connectivity probe (`SELECT 1`).
    pub async fn preflight(&self) -> Result<(), IngestError> {
        self.client.query("SELECT 1").execute().await?;
        Ok(())
    }

    /// Load the identities already in `prices.assets`, so a run writes only
    /// the ones it discovers. Ids are not loaded: ClickHouse derives them from
    /// the identity (task 0139).
    pub async fn load_assets(&self) -> Result<Vec<AssetIdentity>, IngestError> {
        let rows = self
            .client
            .query("SELECT asset_code, issuer_address, contract_address FROM prices.assets")
            .fetch_all::<ExistingAssetRow>()
            .await?;

        let assets: Vec<AssetIdentity> = rows
            .into_iter()
            .map(|r| {
                if !r.contract_address.is_empty() {
                    AssetIdentity::Contract(r.contract_address)
                } else if r.asset_code == "XLM" && r.issuer_address.is_empty() {
                    AssetIdentity::Native
                } else {
                    AssetIdentity::Credit {
                        code: r.asset_code,
                        issuer: r.issuer_address,
                    }
                }
            })
            .collect();

        info!(
            existing_assets = assets.len(),
            "loaded asset registry from ClickHouse"
        );
        Ok(assets)
    }

    /// Load every resolved Soroban token decimals from `prices.asset_decimals`
    /// into `registry` (task 0329), so a cold start scales known tokens
    /// without an RPC call. The table must exist: an ingest that cannot read
    /// it fails init rather than dropping every pure Soroban token's trades.
    pub async fn load_decimals(&self, registry: &mut AssetRegistry) -> Result<(), IngestError> {
        let rows = self
            .client
            .query("SELECT contract_address, decimals FROM prices.asset_decimals FINAL")
            .fetch_all::<(String, u8)>()
            .await?;
        info!(tokens = rows.len(), "loaded soroban token decimals");
        for (contract, decimals) in rows {
            registry.set_decimals(contract, decimals.into());
        }
        Ok(())
    }

    /// Persist decimals a run resolved over RPC to `prices.asset_decimals`
    /// (task 0329). A no-op on an empty slice.
    pub async fn write_decimals(&self, rows: &[DecimalsRow]) -> Result<(), IngestError> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut insert = self.client.insert("prices.asset_decimals")?;
        for row in rows {
            insert.write(row).await?;
        }
        insert.end().await?;
        Ok(())
    }

    /// Rehydrate the discovered AMM pool [`Registries`] from `prices.pool_registry`
    /// so a consumer resolves pools created before its processing window instead of
    /// re-deriving from Soroban activation (task 0053 decision #4). Returns empty
    /// registries when the table has not been seeded. Shared by the SDEX backfill
    /// startup and the live ledger-processor cold start (task 0078) — a single
    /// query so the two paths can never drift.
    pub async fn load_pool_registry(&self) -> Result<Registries, IngestError> {
        let rows = self
            .client
            .query(
                "SELECT contract_id, venue, token0, token1, pool_type, wasm_hash \
                 FROM prices.pool_registry FINAL",
            )
            .fetch_all::<PoolRegistryRow>()
            .await?;
        let mut reg = Registries::new();
        reg.load_pool_rows(&rows);
        info!(
            entries = rows.len(),
            "loaded discovered pool registry from ClickHouse"
        );
        Ok(reg)
    }

    /// Persist the discovered AMM pool [`Registries`] to `prices.pool_registry`
    /// (task 0053 decision #4). The durable counterpart of [`load_pool_registry`]
    /// so read and write share one row shape and table name and can never drift.
    /// Idempotent: ReplacingMergeTree on `contract_id`, so a re-run replaces
    /// rather than duplicates. A no-op (no INSERT) when the registry is empty.
    ///
    /// Shared by the SDEX backfill's end-of-run persist and the periodic
    /// asset-discovery worker's pool-registry maintenance (task 0069).
    pub async fn write_pool_registry(&self, reg: &Registries) -> Result<(), IngestError> {
        self.write_pool_rows(&reg.to_pool_rows()).await
    }

    /// Persist the given `prices.pool_registry` rows — the live processor's
    /// write path, which passes only the pools a run newly learned (task 0291,
    /// see [`Registries::pool_rows_unpersisted`]). Same table and row shape as
    /// [`write_pool_registry`](Self::write_pool_registry). A no-op (no INSERT)
    /// on an empty slice, so an idle reconcile makes no round-trip.
    pub async fn write_pool_rows(&self, rows: &[PoolRegistryRow]) -> Result<(), IngestError> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut insert = self.client.insert("prices.pool_registry")?;
        for row in rows {
            insert.write(row).await?;
        }
        insert.end().await?;
        info!(pools = rows.len(), "persisted discovered pool registry");
        Ok(())
    }

    /// Write a batch of candles for one `source` into `prices.price_ohlcv_1m`.
    ///
    /// DEPLOY ORDER (task 0286 §4.9): schema first, then the enrichment worker
    /// plus the coarse sweep plus prices-api, then the rollup MV re-CREATE, and
    /// this — the ingest — LAST. A pre-0286 MV takes `min(low)` over a
    /// dust-only minute and propagates the new zero low into the whole coarse
    /// bucket; pre-0286 enrichment re-inserts a row without the pf columns, so
    /// they silently fall back to their column DEFAULTs. Nothing should write a
    /// zero-priced candle until everything downstream understands one.
    pub async fn write_candles(
        &self,
        candles: &[OhlcvCandle],
        source: &str,
    ) -> Result<(), IngestError> {
        self.write_candles_into("prices.price_ohlcv_1m", candles, source)
            .await
    }

    /// [`write_candles`](Self::write_candles) against an explicit table. The
    /// production table name is hardcoded one level up, which is why no ingest
    /// test could own a scratch database; this seam exists so the round-trip
    /// test can (task 0286). Not part of the supported API — the only caller
    /// outside this crate's tests should be `write_candles`. The table name is
    /// validated as a plain (optionally `db.`-qualified) identifier before use,
    /// so the seam cannot become an injection path into whatever the writer's
    /// credentials reach.
    #[doc(hidden)]
    pub async fn write_candles_into(
        &self,
        table: &str,
        candles: &[OhlcvCandle],
        source: &str,
    ) -> Result<(), IngestError> {
        validate_table(table)?;
        if candles.is_empty() {
            return Ok(());
        }

        let mut insert = self.client.insert(table)?;

        for candle in candles {
            insert.write(&candle_row(candle, source)).await?;
        }
        insert.end().await?;
        Ok(())
    }

    /// Write the **whole** asset registry into `prices.assets` (idempotent via
    /// ReplacingMergeTree on the asset sort key). Used by one-shot paths — the
    /// backfill's end-of-run persist and the discovery/oracle workers — where a
    /// single full write per run is cheap.
    ///
    /// The **live** ledger-processor must NOT use this: re-emitting all ~200k
    /// rows on every reconcile is a 9,413× write amplification billed as AWS→
    /// Hetzner egress (task 0132). It uses [`write_new_assets`] instead.
    ///
    /// [`write_new_assets`]: OhlcvWriter::write_new_assets
    pub async fn write_assets(&self, registry: &AssetRegistry) -> Result<(), IngestError> {
        self.write_asset_rows(registry, registry.assets()).await
    }

    /// Write only the registry's pending identities ([`AssetRegistry::pending_new`])
    /// — those this process interned and has not yet persisted. A run that
    /// discovered no new assets writes **nothing**. This is the live processor's
    /// asset write path: it replaces the full-registry re-emit that caused
    /// ~$337/mo of redundant egress (task 0132). A new asset's row (including its
    /// deterministic `sac_address`) is complete when interned. The caller clears
    /// the pending set only after this returns `Ok`.
    pub async fn write_new_assets(&self, registry: &AssetRegistry) -> Result<(), IngestError> {
        self.write_asset_rows(registry, registry.pending_new())
            .await
    }

    /// Write the `prices.assets` rows of those `identities` the table does not
    /// hold yet, and return how many that was. For a writer that needs a few
    /// assets to exist without loading the ~210k-row registry (the oracle
    /// worker). A row already present is not re-emitted.
    pub async fn write_absent_assets(
        &self,
        identities: &[AssetIdentity],
    ) -> Result<usize, IngestError> {
        let mut absent = AssetRegistry::from_existing(Vec::new());
        for identity in identities {
            let (code, issuer, contract) = identity_strings(identity);
            let present: u64 = self
                .client
                .query(
                    "SELECT count() FROM prices.assets \
                     WHERE asset_code = ? AND issuer_address = ? AND contract_address = ?",
                )
                .bind(code)
                .bind(issuer)
                .bind(contract)
                .fetch_one()
                .await?;
            if present == 0 {
                absent.intern(identity);
            }
        }
        self.write_new_assets(&absent).await?;
        Ok(absent.pending_new().count())
    }

    /// Shared row-builder for [`write_assets`] / [`write_new_assets`]. Skips the
    /// INSERT entirely when `rows` is empty (matching every other writer here),
    /// so an idle reconcile makes no network round-trip. `registry` is borrowed
    /// for the deterministic `sac_address` derivation.
    ///
    /// [`write_assets`]: OhlcvWriter::write_assets
    /// [`write_new_assets`]: OhlcvWriter::write_new_assets
    async fn write_asset_rows<'a>(
        &self,
        registry: &AssetRegistry,
        rows: impl Iterator<Item = &'a AssetIdentity>,
    ) -> Result<(), IngestError> {
        let mut rows = rows.peekable();
        if rows.peek().is_none() {
            return Ok(());
        }

        let mut insert = self.client.insert("prices.assets")?;
        let mut written = 0u64;
        for identity in rows {
            let (asset_code, asset_type, issuer_address, contract_address) = match identity {
                AssetIdentity::Native => {
                    ("XLM".to_string(), "classic", String::new(), String::new())
                }
                AssetIdentity::Credit { code, issuer } => {
                    (code.clone(), "classic", issuer.clone(), String::new())
                }
                AssetIdentity::Contract(addr) => {
                    (String::new(), "soroban", String::new(), addr.clone())
                }
            };
            // The SAC that wraps this classic asset (§12.4) — '' for a pure
            // Soroban token. Lets a read-time consumer resolve a SAC-wrapped leg.
            let sac_address = registry.sac_address_of(identity).unwrap_or_default();

            insert
                .write(&AssetRow {
                    asset_code,
                    asset_type: asset_type.to_string(),
                    issuer_address,
                    contract_address,
                    sac_address,
                    is_active: 1,
                })
                .await?;
            written += 1;
        }
        insert.end().await?;
        info!(assets = written, "wrote asset rows");
        Ok(())
    }

    /// Write asset enrichment (`home_domain`, …) into `prices.asset_metadata`
    /// (task 0067). This is the **single-writer** enrichment surface: identity
    /// columns live in `prices.assets` (written by the ledger processor — a delta
    /// of newly-interned assets per run via [`write_new_assets`], and in full by
    /// the one-shot backfill/discovery paths via [`write_assets`]), enrichment
    /// lives here (written only by the discovery/enrichment worker). Keeping them
    /// in separate tables stops any `prices.assets` re-emit from clobbering
    /// enrichment back to its default on a shared ReplacingMergeTree row.
    /// Idempotent (RMT on `asset_id`); a no-op when `entries` is empty.
    ///
    /// [`write_assets`]: OhlcvWriter::write_assets
    /// [`write_new_assets`]: OhlcvWriter::write_new_assets
    pub async fn write_asset_metadata(&self, entries: &[AssetMetadata]) -> Result<(), IngestError> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut insert = self.client.insert("prices.asset_metadata")?;
        for e in entries {
            insert
                .write(&AssetMetadataRow {
                    asset_id: e.asset_id,
                    home_domain: e.home_domain.clone(),
                })
                .await?;
        }
        insert.end().await?;
        Ok(())
    }

    /// Write aggregated unresolved-pool observations into
    /// `prices.unresolved_pools` (see [`UnresolvedPool`]). Idempotent via
    /// `ReplacingMergeTree(version)` on `(contract_id, source)`.
    pub async fn write_unresolved_pools(
        &self,
        pools: &[UnresolvedPool],
    ) -> Result<(), IngestError> {
        if pools.is_empty() {
            return Ok(());
        }
        let mut insert = self.client.insert("prices.unresolved_pools")?;
        for p in pools {
            insert
                .write(&UnresolvedPoolRow {
                    contract_id: p.contract_id.clone(),
                    source: p.source.clone(),
                    first_ledger: p.first_ledger,
                    last_ledger: p.last_ledger,
                    swap_count: p.swap_count,
                    sample_topics: p.sample_topics.clone(),
                    still_unresolved: p.still_unresolved,
                    // Latest observation wins the RMT collapse.
                    version: p.last_ledger as u64,
                })
                .await?;
        }
        insert.end().await?;
        Ok(())
    }

    /// Write decoded oracle price samples into `prices.oracle_prices`.
    pub async fn write_oracle(&self, samples: &[OracleSample]) -> Result<(), IngestError> {
        if samples.is_empty() {
            return Ok(());
        }
        let mut insert = self.client.insert("prices.oracle_prices")?;
        for s in samples {
            insert.write(&oracle_row(s)).await?;
        }
        insert.end().await?;
        Ok(())
    }

    /// Snapshot peg-asset USD rates from `oracle_prices` into `prices.usd_rate`
    /// (task 0167).
    ///
    /// **Why the copy exists.** `oracle_prices` is pruned at `INTERVAL 13
    /// MONTH`, so the earliest depeg-aware readings age out permanently. A
    /// consumer cannot join `oracle_prices` instead: the published series would
    /// *mutate* as rows age out — a bucket reading `0.9993` silently reverting
    /// to a `$1` fallback — which is why `views.sql` forbids that join.
    ///
    /// **Gap-filling, not watermarked.** An earlier version resumed from
    /// `max(timestamp)` and copied only rows newer than that. That was wrong:
    /// `write_oracle` is *also* called by `sdex-backfill` and the ledger
    /// processor's reconcile path, which write readings decoded from
    /// **historical** ledgers — i.e. BELOW the frontier. Once the scheduled
    /// worker had advanced the watermark to now, any backdated reading would
    /// never be snapshotted, and would then age out of `oracle_prices` at 13
    /// months: precisely the permanent loss this table exists to prevent. The
    /// copy therefore anti-joins on `(timestamp, value)` and fills any gap
    /// wherever it sits. Both tables are small (a few assets), so this is cheap.
    ///
    /// Anti-joining on the **value** as well as the timestamp also means a
    /// genuine upstream correction at an already-stored timestamp differs, gets
    /// re-copied, and wins on the higher `version` — while an unchanged reading
    /// matches and is skipped, keeping re-runs free.
    ///
    /// ⚠️ **Junk timestamps are filtered out, and this is not defensive
    /// decoration either.** Task 0086 is an open, confirmed bug: the oracle
    /// worker intermittently writes `oracle_prices` rows whose `timestamp` is
    /// the real epoch divided by ~1000, landing them in `1970-01` with a
    /// *correct* `price_usd`. Copying those verbatim would be worse here than
    /// upstream — `oracle_prices` sheds them after 13 months, whereas
    /// `usd_rate` is retained FOREVER, so a known upstream defect would become
    /// permanent. [`ORACLE_EPOCH_FLOOR`] drops them. It does not fix 0086, and
    /// is not a reason to leave 0086 open: the same junk still pollutes
    /// `oracle_prices` and anything else reading it.
    ///
    /// ⚠️ **The 0139 guard runs as a PRE-PASS over every identity before any
    /// write.** `oracle_prices` is keyed on `asset_id` and `usd_rate` on natural
    /// identity, so this is the one place the two key spaces meet, and 0139 is
    /// confirmed as genuine collisions (3,281 ids serving 6,568 identities;
    /// `asset_id 4194` is both `STW` and `ARBRIDGE`). Translating unchecked
    /// would file one asset's readings under another's identity, permanently.
    /// Guarding per-identity *inside* the write loop was the first shape and it
    /// was wrong twice over: a failure on the first identity silently skipped
    /// every later one, and a failure on a later identity left the earlier ones
    /// already written — a partial write, which is the exact failure mode the
    /// guard exists to prevent. All identities are checked first; if any fails,
    /// nothing is written and the error names every offender.
    ///
    /// Since 0139 ClickHouse derives the id from the identity, so a shared id
    /// can no longer be stored. The guard stays as a cheap assertion.
    pub async fn populate_usd_rate_from_oracle(
        &self,
        pegs: &[AssetIdentity],
        oracle_name: &str,
    ) -> Result<UsdRateStats, IngestError> {
        // ---- pre-pass: resolve + guard EVERY identity before writing ----
        let mut resolved: Vec<(&AssetIdentity, u64)> = Vec::with_capacity(pegs.len());
        let mut problems: Vec<String> = Vec::new();

        for identity in pegs {
            let (_, code, issuer, contract) = identity_columns(identity);
            // `toUInt64`: reads the id on either schema width (task 0139).
            let ids: Vec<u64> = self
                .client
                .query(
                    "SELECT toUInt64(asset_id) FROM prices.assets FINAL \
                     WHERE asset_code = ? AND issuer_address = ? AND contract_address = ?",
                )
                .bind(code)
                .bind(issuer)
                .bind(contract)
                .fetch_all::<u64>()
                .await?;
            let [asset_id] = ids[..] else {
                problems.push(format!(
                    "{code} resolves to {} asset_ids (expected 1)",
                    ids.len()
                ));
                continue;
            };
            let sharers: u64 = self
                .client
                .query("SELECT count() FROM prices.assets FINAL WHERE asset_id = ?")
                .bind(asset_id)
                .fetch_one::<u64>()
                .await?;
            if sharers != 1 {
                problems.push(format!(
                    "{code} maps to asset_id {asset_id}, shared by {sharers} identities"
                ));
                continue;
            }
            resolved.push((identity, asset_id));
        }

        if !problems.is_empty() {
            return Err(IngestError::Precondition(format!(
                "refusing to write usd_rate — ambiguous asset_id mapping (task 0139): {}",
                problems.join("; ")
            )));
        }

        // ---- write: every identity is known-safe by here ----------------
        let mut stats = UsdRateStats::default();
        for (identity, asset_id) in resolved {
            let (kind, code, issuer, contract) = identity_columns(identity);

            let before: u64 = self.count_rates(kind, code, issuer, contract).await?;

            // `price_usd > 0` drops unusable readings rather than storing a zero
            // a consumer cannot tell from a real rate — the close_usd = 0
            // mistake, which this table partly exists to avoid.
            //
            // `oracle_name` is a parameter, not the literal 'reflector': the
            // enrichment tier reads it from config (ORACLE_NAME), and the rate
            // we snapshot must be the rate that priced the candles, or the
            // 0154-constraint-5 reconciliation compares two different things.
            // It also keeps the RMT winner deterministic if a second oracle is
            // ever added, instead of leaving it to insert order.
            self.client
                .query(
                    "INSERT INTO prices.usd_rate \
                       (asset_kind, asset_code, issuer_address, contract_address, \
                        timestamp, usd_rate, method, reference_asset, hops, version) \
                     SELECT ?, ?, ?, ?, o.timestamp, o.price_usd, 'oracle', '', 0, \
                            toUInt64(now()) \
                     FROM prices.oracle_prices AS o FINAL \
                     LEFT ANTI JOIN \
                     ( \
                         SELECT timestamp, usd_rate FROM prices.usd_rate FINAL \
                         WHERE asset_kind = ? AND asset_code = ? AND issuer_address = ? \
                           AND contract_address = ? AND method = 'oracle' \
                     ) AS r ON o.timestamp = r.timestamp AND o.price_usd = r.usd_rate \
                     WHERE o.asset_id = ? AND o.price_usd > 0 AND o.oracle_name = ? \
                       AND o.timestamp > toDateTime(?)",
                )
                .bind(kind)
                .bind(code)
                .bind(issuer)
                .bind(contract)
                .bind(kind)
                .bind(code)
                .bind(issuer)
                .bind(contract)
                .bind(asset_id)
                .bind(oracle_name)
                .bind(ORACLE_EPOCH_FLOOR)
                .execute()
                .await?;

            let after_rows: u64 = self.count_rates(kind, code, issuer, contract).await?;
            let newest: u32 = self
                .client
                .query(
                    "SELECT toUInt32(ifNull(max(timestamp), toDateTime(0))) \
                     FROM prices.usd_rate \
                     WHERE asset_kind = ? AND asset_code = ? AND issuer_address = ? \
                       AND contract_address = ? AND method = 'oracle'",
                )
                .bind(kind)
                .bind(code)
                .bind(issuer)
                .bind(contract)
                .fetch_one::<u32>()
                .await?;

            stats.identities += 1;
            stats.rows_inserted += after_rows.saturating_sub(before);
            stats.newest.push((code.to_string(), newest));
        }
        Ok(stats)
    }

    async fn count_rates(
        &self,
        kind: &str,
        code: &str,
        issuer: &str,
        contract: &str,
    ) -> Result<u64, IngestError> {
        Ok(self
            .client
            .query(
                "SELECT count() FROM prices.usd_rate FINAL \
                 WHERE asset_kind = ? AND asset_code = ? AND issuer_address = ? \
                   AND contract_address = ? AND method = 'oracle'",
            )
            .bind(kind)
            .bind(code)
            .bind(issuer)
            .bind(contract)
            .fetch_one::<u64>()
            .await?)
    }
}

/// Split an [`AssetIdentity`] into the four natural-identity columns
/// `usd_rate` (and the read-surface views) are keyed on. The `''` padding for
/// the inapplicable columns is the same convention `views.sql` documents, so a
/// rate row joins a series row without a translation step.
fn identity_columns(id: &AssetIdentity) -> (&str, &str, &str, &str) {
    match id {
        AssetIdentity::Native => ("native", "XLM", "", ""),
        AssetIdentity::Credit { code, issuer } => ("credit", code, issuer, ""),
        AssetIdentity::Contract(addr) => ("contract", "", "", addr),
    }
}

/// The `(code, issuer, contract)` an id is derived from (task 0139): the
/// columns a writer sends in place of an id.
fn identity_strings(id: &AssetIdentity) -> (&str, &str, &str) {
    let (_, code, issuer, contract) = identity_columns(id);
    (code, issuer, contract)
}

/// Outcome of a [`OhlcvWriter::populate_usd_rate_from_oracle`] pass.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct UsdRateStats {
    /// Identities processed. All guards passed, or the call would have errored
    /// without writing anything.
    pub identities: usize,
    /// Rows actually written. This is the number that says whether the pass did
    /// anything — `identities` counts what was *attempted* and reads the same on
    /// a run that copied thousands of rows and one that copied none.
    pub rows_inserted: u64,
    /// Newest snapshotted observation PER IDENTITY, `(asset_code, timestamp)`.
    /// Deliberately not a `max()` across identities: that would report a healthy
    /// frontier while one peg was silently stalled at zero.
    pub newest: Vec<(String, u32)>,
}

/// Reject anything but a plain table identifier, optionally `db.`-qualified.
///
/// [`OhlcvWriter::write_candles_into`] interpolates its argument straight into
/// the INSERT target, so without this it is an identifier-injection path into
/// whatever the writer's credentials can reach — and the writer's credentials
/// are production's (task 0286 WR-10). The seam exists so an integration test
/// can own a scratch database; a scratch database name is an identifier, so
/// nothing legitimate is lost by refusing everything else.
fn validate_table(table: &str) -> Result<(), IngestError> {
    fn is_identifier(part: &str) -> bool {
        let mut chars = part.chars();
        match chars.next() {
            Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
            _ => return false,
        }
        chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    }

    let ok = match table.split_once('.') {
        Some((db, name)) => is_identifier(db) && is_identifier(name),
        None => is_identifier(table),
    };
    if ok {
        Ok(())
    } else {
        // The name itself is an identifier the caller supplied, not row data,
        // so echoing it is leak-safe and is the only way to debug the refusal.
        Err(IngestError::Precondition(format!(
            "refusing to write candles into {table:?}: expected a plain table \
             identifier, optionally qualified by one database name"
        )))
    }
}

/// Build the row for one candle. Extracted from
/// [`OhlcvWriter::write_candles_into`] so the field-by-field mapping is
/// unit-testable without a ClickHouse (task 0286): the clickhouse crate routes
/// this INSERT by field NAME, so a mis-mapped or missing column is a silent
/// wrong value, never an error.
///
/// The row names the two identities, not their ids: ClickHouse derives the ids
/// from them (task 0139).
fn candle_row<'a>(candle: &'a OhlcvCandle, source: &'a str) -> OhlcvRow<'a> {
    let (base_code, base_issuer, base_contract) = identity_strings(&candle.base);
    let (quote_code, quote_issuer, quote_contract) = identity_strings(&candle.quote);
    OhlcvRow {
        timestamp: candle.minute_start,
        base_code,
        base_issuer,
        base_contract,
        quote_code,
        quote_issuer,
        quote_contract,
        source,
        open: decimal_to_i128(candle.open),
        high: decimal_to_i128(candle.high),
        low: decimal_to_i128(candle.low),
        close: decimal_to_i128(candle.close),
        volume_base: decimal_to_i128(candle.volume_base),
        volume_quote: decimal_to_i128(candle.volume_quote),
        // DEFAULT 0 — the 0026 enrichment Lambda fills this
        // (volume_quote_usd = oracle_price * volume_quote).
        volume_quote_usd: 0,
        // DEFAULT 0 — the enrichment pass fills this (task 0061,
        // close_usd = oracle_price * close), same as volume_quote_usd.
        close_usd: 0,
        vwap: decimal_to_i128(candle.vwap),
        trade_count: candle.trade_count,
        version: candle.version,
        // Named, not defaulted: a column the struct omits takes its DDL
        // DEFAULT (pf_trade_count DEFAULT trade_count), which would report a
        // dust-only minute as fully price-forming (task 0286 F6b).
        pf_trade_count: candle.pf_trade_count,
        pf_volume: decimal_to_i128(candle.pf_volume),
        pf_price_volume: decimal_to_i128(candle.pf_price_volume),
    }
}

#[derive(Debug, Serialize, clickhouse::Row)]
struct OhlcvRow<'a> {
    timestamp: u32,
    base_code: &'a str,
    base_issuer: &'a str,
    base_contract: &'a str,
    quote_code: &'a str,
    quote_issuer: &'a str,
    quote_contract: &'a str,
    source: &'a str,
    open: i128,
    high: i128,
    low: i128,
    close: i128,
    volume_base: i128,
    volume_quote: i128,
    volume_quote_usd: i128,
    close_usd: i128,
    vwap: i128,
    trade_count: u32,
    version: u64,
    pf_trade_count: u32,
    pf_volume: i128,
    pf_price_volume: i128,
}

/// No `asset_id`: the table computes it, and refuses a writer that names it.
#[derive(Debug, Serialize, clickhouse::Row)]
struct AssetRow {
    asset_code: String,
    asset_type: String,
    issuer_address: String,
    contract_address: String,
    sac_address: String,
    is_active: u8,
}

/// One asset-enrichment entry for [`OhlcvWriter::write_asset_metadata`] — the
/// single-writer counterpart to identity in `prices.assets` (task 0067).
#[derive(Debug, Clone)]
pub struct AssetMetadata {
    pub asset_id: u64,
    pub home_domain: String,
}

#[derive(Debug, Serialize, clickhouse::Row)]
struct AssetMetadataRow {
    asset_id: u64,
    home_domain: String,
}

#[derive(Debug, Deserialize, clickhouse::Row)]
struct ExistingAssetRow {
    asset_code: String,
    issuer_address: String,
    contract_address: String,
}

/// One aggregated unresolved-pool observation, ready for
/// `prices.unresolved_pools`. A caller aggregates the per-ledger
/// [`crate::soroban::UnresolvedPoolSwap`] records by contract and re-checks each
/// against the final registry to set `still_unresolved`.
#[derive(Debug, Clone)]
pub struct UnresolvedPool {
    pub contract_id: String,
    /// Which pipeline observed it: `"backfill"` or `"live"`.
    pub source: String,
    pub first_ledger: u32,
    pub last_ledger: u32,
    pub swap_count: u64,
    pub sample_topics: String,
    /// `1` = still absent from the registry at run-end (a genuine extractor gap
    /// to investigate); `0` = the pool registered later in the run, so only its
    /// early swaps were dropped (recoverable, informational).
    pub still_unresolved: u8,
}

#[derive(Debug, Serialize, clickhouse::Row)]
struct UnresolvedPoolRow {
    contract_id: String,
    source: String,
    first_ledger: u32,
    last_ledger: u32,
    swap_count: u64,
    sample_topics: String,
    still_unresolved: u8,
    version: u64,
}

/// One decoded oracle price sample, ready for `prices.oracle_prices`.
#[derive(Debug, Clone)]
pub struct OracleSample {
    pub timestamp: u32,
    /// The sampled asset; `None` for a feed with no asset (REDSTONE). The
    /// writer sends it and ClickHouse derives the row's id (task 0139).
    pub identity: Option<AssetIdentity>,
    pub oracle_name: String,
    /// price_usd scaled to 14 decimals (matches Decimal(38,14)).
    pub price_usd: i128,
    pub raw_data: String,
}

/// A sample with no asset (REDSTONE) sends a blank identity, which the table
/// stores under the sentinel id 0.
fn oracle_row(s: &OracleSample) -> OracleRow<'_> {
    let (asset_code, issuer_address, contract_address) =
        s.identity.as_ref().map_or(("", "", ""), identity_strings);
    OracleRow {
        timestamp: s.timestamp,
        asset_code,
        issuer_address,
        contract_address,
        oracle_name: &s.oracle_name,
        price_usd: s.price_usd,
        raw_data: &s.raw_data,
    }
}

#[derive(Debug, Serialize, clickhouse::Row)]
struct OracleRow<'a> {
    timestamp: u32,
    asset_code: &'a str,
    issuer_address: &'a str,
    contract_address: &'a str,
    oracle_name: &'a str,
    price_usd: i128,
    raw_data: &'a str,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clickhouse::Row;

    /// Task 0286 F5/F6b. `clickhouse` 0.13 emits
    /// `INSERT INTO t(<struct field names>) FORMAT RowBinary`, so a candle
    /// column this struct does not name is NOT an error — the server fills it
    /// from the column DEFAULT. On the pf columns that is catastrophic and
    /// invisible: `pf_trade_count DEFAULT trade_count` would report a dust-only
    /// minute as fully price-forming. The DDL side of this contract is pinned
    /// in `prices-clickhouse`; this is the writer side.
    #[test]
    fn the_row_struct_names_every_candle_column() {
        assert_eq!(
            OhlcvRow::COLUMN_NAMES.to_vec(),
            prices_clickhouse::CANDLE_WRITER_COLUMNS.to_vec()
        );
    }

    /// WR-10. `write_candles_into` interpolates a caller-supplied table name
    /// into the INSERT target, so it is an identifier-injection path into
    /// whatever the writer's credentials can reach. It exists for the
    /// round-trip test's scratch database and must accept nothing else: a bare
    /// identifier, or one `db.` prefix, both ASCII identifier characters only.
    #[test]
    fn only_a_plain_table_identifier_is_accepted_as_a_write_target() {
        for ok in [
            "price_ohlcv_1m",
            "prices.price_ohlcv_1m",
            "it_candle_write.price_ohlcv_1m",
            "_x._y9",
        ] {
            assert!(validate_table(ok).is_ok(), "{ok} should be accepted");
        }
        for bad in [
            "",
            "prices.",
            ".price_ohlcv_1m",
            "a.b.c",
            "9prices.t",
            "prices.price_ohlcv_1m; DROP TABLE prices.assets",
            "prices.price_ohlcv_1m SELECT",
            "`prices`.`t`",
            "prices.t--",
            "prices .t",
            "prices.t\u{00e9}",
        ] {
            assert!(
                validate_table(bad).is_err(),
                "{bad:?} should be rejected as a write target"
            );
        }
    }

    /// Each pf column comes from its OWN candle field. The three values here are
    /// deliberately distinct, and distinct from `trade_count` / `volume_base` /
    /// `volume_quote`, so a swapped or defaulted mapping fails instead of
    /// coincidentally matching the column DEFAULT expressions.
    #[test]
    fn the_row_builder_maps_each_pf_column_from_its_own_field() {
        let candle = OhlcvCandle {
            minute_start: 1_700_000_000,
            base: AssetIdentity::Native,
            quote: AssetIdentity::Contract("CQUOTE".to_string()),
            open: Decimal::from(3),
            high: Decimal::from(4),
            low: Decimal::from(2),
            close: Decimal::from(3),
            volume_base: Decimal::from(40),
            volume_quote: Decimal::from(120),
            vwap: Decimal::from(3),
            trade_count: 9,
            version: 100_000,
            pf_trade_count: 5,
            pf_volume: Decimal::from(30),
            pf_price_volume: Decimal::from(90),
        };
        let row = candle_row(&candle, "sdex");
        assert_eq!(row.pf_trade_count, 5, "not trade_count (9)");
        assert_eq!(
            row.pf_volume,
            decimal_to_i128(Decimal::from(30)),
            "not volume_base (40)"
        );
        assert_eq!(
            row.pf_price_volume,
            decimal_to_i128(Decimal::from(90)),
            "not volume_quote (120)"
        );
        assert_eq!(row.trade_count, 9);
        assert_eq!(row.volume_base, decimal_to_i128(Decimal::from(40)));
        // Task 0139: the identities, which ClickHouse turns into the ids.
        assert_eq!(
            (row.base_code, row.base_issuer, row.base_contract),
            ("XLM", "", "")
        );
        assert_eq!(
            (row.quote_code, row.quote_issuer, row.quote_contract),
            ("", "", "CQUOTE")
        );
    }

    /// Task 0139: an oracle row names its asset's identity, and a feed with no
    /// asset names a blank one (the table's sentinel 0).
    #[test]
    fn the_oracle_row_names_the_identity_or_a_blank_one() {
        let sample = |identity| OracleSample {
            timestamp: 1,
            identity,
            oracle_name: "reflector".to_string(),
            price_usd: 1,
            raw_data: String::new(),
        };
        let usdc = sample(Some(AssetIdentity::Credit {
            code: "USDC".to_string(),
            issuer: "GISSUER".to_string(),
        }));
        let row = oracle_row(&usdc);
        assert_eq!(
            (row.asset_code, row.issuer_address, row.contract_address),
            ("USDC", "GISSUER", "")
        );
        let redstone = sample(None);
        let row = oracle_row(&redstone);
        assert_eq!(
            (row.asset_code, row.issuer_address, row.contract_address),
            ("", "", "")
        );
    }
}
