//! Single-pass Soroban extraction from the same `LedgerCloseMeta` the SDEX path
//! already parses. Produces AMM OHLCV ticks (Phoenix/Soroswap/Aquarius/
//! SushiSwap/Comet/Curve) and
//! oracle price samples (REFLECTOR/REDSTONE) — no dependency on a pre-populated
//! `soroban_events` table.
//!
//! Venue classification uses an incremental registry built from factory events
//! seen IN the indexed window (Soroswap `new_pair`, Aquarius `add_pool`, Phoenix
//! `create`/`liquidity_pool`, SushiSwap `pool_created`, Curve
//! `plain_pool_deployed`). Pools created before the window are not resolved
//! (documented coverage limitation for task 0060); Soroswap additionally needs
//! the pool→tokens map for any resolution. Oracle events need no registry.

use std::collections::HashMap;

use rust_decimal::Decimal;
use serde_json::Value;
use stellar_xdr::{LedgerCloseMeta, TransactionMeta};
use tracing::{debug, warn};

use extractors_core::{SorobanEventRow, TaggedValue, Venue, VenueRegistry};
use ledger_processor::dispatch::{PairRegistries, dispatch};
use phoenix_extractor::PhoenixPoolRegistry;
use soroswap_extractor::SoroswapPoolRegistry;
use xdr_parser::LedgerEvents;
use xdr_parser::types::ExtractedEvent;

// USDT_ISSUER is deliberately NOT imported here: task 0172 removed the `USDT`
// arm from `reflector_key_to_identity`, so this module must not resolve that
// identity in non-test code. The tests import it directly to assert the drop.
use crate::canonical::{AssetIdentity, AssetRegistry, USDC_ISSUER, canonicalise};
use crate::price::{price_forming_i128, price_survives_column_scale};
use crate::tick::TradeTick;
use crate::writer::OracleSample;

/// Per-run registries, grown incrementally from in-window factory events.
///
/// Oracle assets are NOT kept here: they are resolved through the same
/// `AssetRegistry` as trades (task 0061 §5) so a Reflector `USDC`/`XLM` row
/// carries the identical canonical identity, and so `asset_id`, as a candle's
/// quote (task 0139: ClickHouse derives both). The previous synthetic `>= 1_000_000` oracle id space made
/// the enrichment ASOF join (`o.asset_id = p.quote_asset_id`) match nothing for
/// backfilled data.
pub struct Registries {
    pub venue: VenueRegistry,
    pub phoenix: PhoenixPoolRegistry,
    pub soroswap: SoroswapPoolRegistry,
    /// SushiSwap V3 pools (task 0290). Same type as `soroswap` — both are
    /// pair-backed — but a SEPARATE instance, so a contract_id can never
    /// resolve to the other venue's tokens.
    pub sushiswap: SoroswapPoolRegistry,
    /// Curve 2-coin StableSwap pools (task 0369): coin 0 and coin 1 of each
    /// pool, in the pool's order. Pair-backed like the two above, and a
    /// separate instance for the same reason.
    pub curve: SoroswapPoolRegistry,
}

impl Default for Registries {
    fn default() -> Self {
        Self {
            venue: VenueRegistry::new(),
            phoenix: PhoenixPoolRegistry::new(),
            soroswap: SoroswapPoolRegistry::new(),
            sushiswap: SoroswapPoolRegistry::new(),
            curve: SoroswapPoolRegistry::new(),
        }
    }
}

impl Registries {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn pool_count(&self) -> usize {
        self.soroswap.pool_count()
            + self.phoenix.pool_count()
            + self.sushiswap.pool_count()
            + self.curve.pool_count()
    }

    /// The three pair-backed registries, wired to their venues by name.
    ///
    /// `soroswap`, `sushiswap` and `curve` are the same type, so this is the
    /// ONE place they can be crossed; every dispatch goes through it instead of
    /// passing them as adjacent positional arguments (task 0290 review).
    pub fn pair_registries(&self) -> PairRegistries<'_> {
        PairRegistries {
            soroswap: &self.soroswap,
            sushiswap: &self.sushiswap,
            curve: &self.curve,
        }
    }
}

/// Resolve a Reflector `update`-event asset key to a canonical `AssetIdentity`.
///
/// Reflector keys are **ticker symbols**, not contract addresses — confirmed
/// against captured samples (`lore/4-notes/samples/soroban-events/REFLECTOR.jsonl`:
/// `XLM`, `USDC`, `USDT`, `EURC`, `BTC`, `EUR`, …). We resolve only the assets we
/// price *through* with an oracle rate: `USDC` and `XLM`. Everything else returns
/// `None` and the sample is dropped rather than minted into `prices.assets`.
///
/// This is the single seam both oracle writers share — the poll loop in
/// `oracle-worker` and the `update`-event decode path below — so a symbol
/// dropped here is dropped from `prices.oracle_prices` entirely.
///
/// Three reasons a symbol is dropped, and they are not the same:
///   - **No Stellar identity** (`EUR`, `BTC`, `ETH`, `XAU`, …): pure FX/crypto
///     reference rates that aren't tradeable Stellar assets, so they could never
///     be a candle's quote and could never match the USD-close ASOF join.
///   - **Deliberately out of scope** (`EURC`, …): EURC *is* a tradeable Stellar
///     classic (Circle's Euro Coin) and *could* appear as a candle quote, but the
///     USD-close reference set is intentionally restricted to USD-pegged + XLM
///     quotes. We do not price through a EUR-denominated stable, so an
///     EURC-quoted candle is an unsupported quote (→ no `close_usd`), by design —
///     not a coverage gap. Pricing through EURC would require its own Reflector
///     reference arm here plus a EURC/USDC pivot in the peg-pivot tier.
///   - **The symbol does not identify the issuer** (`USDT`, task 0172): the feed
///     named "USDT" prices *Tether's own token*, which is genuinely at par. The
///     Stellar IOU issued by `USDT_ISSUER` is a different asset that depegged in
///     June 2022 and has traded at ~$0.13 since. Filing the ticker's reading under
///     that issuer asserted ~$1.00 for it — a ~7.4x overstatement on every
///     USDT-quoted candle the oracle tier reached. An asset code is not an
///     identity on Stellar: `prices.assets` holds ~220 distinct issuers using the
///     code `USDT` and ~220 using `USDC`. USDT is now priced by *measurement*
///     through the peg-pivot tier (its own USDC market), so it needs no oracle
///     arm here at all.
///
/// ⚠️ **Do not restore the `USDT` arm to fix an apparent coverage gap.** The
/// oracle tier runs *before* the pivot and wins where it applies, so an oracle row
/// for this identity silently re-introduces the $1 peg that task 0172 removed.
/// Restoring it requires fixing the symbol→issuer mapping first (task 0173).
pub fn reflector_key_to_identity(key: &str) -> Option<AssetIdentity> {
    match key {
        "XLM" | "native" => Some(AssetIdentity::Native),
        "USDC" => Some(AssetIdentity::Credit {
            code: "USDC".to_string(),
            issuer: USDC_ISSUER.to_string(),
        }),
        _ => None,
    }
}

/// A `swap`-shaped Soroban event decoded for a contract that is absent from the
/// venue registry, so it could not be classified to a venue/pool and its volume
/// was dropped.
///
/// On a clean forward-discovery run (the AMM window starting exactly at Soroban
/// activation) this never happens: every pool's factory-create event is decoded
/// before any of its swaps, so the pool is always registered by swap time. A
/// populated record therefore means either an extractor gap (an event class we
/// don't yet recognise) or a pool created before the window — `sample_topics`
/// carries the event shape for the post-run re-check. Non-swap events on
/// unknown contracts are correctly ignored (not every contract is an AMM pool).
#[derive(Debug, Clone)]
pub struct UnresolvedPoolSwap {
    pub contract_id: String,
    pub ledger_sequence: u32,
    /// How many `swap` events this contract dropped in this ledger.
    pub swap_count: u32,
    /// Debug rendering of the first dropped swap's topics — the diagnostic hint.
    pub sample_topics: String,
}

/// Output of processing one ledger's Soroban events.
#[derive(Default)]
pub struct LedgerSoroban {
    /// (source, tick) pairs; source ∈ {phoenix, soroswap, aquarius, sushiswap,
    /// comet}.
    pub amm_ticks: Vec<(&'static str, TradeTick)>,
    pub oracle: Vec<OracleSample>,
    /// Contracts that emitted a `swap` (or Comet's `POOL/swap`) but were not in
    /// the venue registry.
    pub unresolved: Vec<UnresolvedPoolSwap>,
    /// `(source, swap_events_in_group)` for every group whose dispatch FAILED.
    ///
    /// A dispatch error is a real loss channel with no other counter: the
    /// `unresolved` fallback below is deliberately scoped to Soroswap
    /// pair-resolution misses, so a failing Phoenix/Aquarius group produces no
    /// tick, no `unresolved` row, and no metric — only a `warn!` nobody counts.
    /// That is how 5,175 discarded Phoenix swaps hid behind a summary reading
    /// `swaps dropped: 0` until the log warnings were grepped by hand.
    ///
    /// Only groups that actually contained pool-level `swap` events are
    /// recorded, so routine non-swap traffic (liquidity events, which dispatch
    /// also rejects) does not inflate it.
    pub dispatch_errors: Vec<(&'static str, u32)>,
    /// `(source, trades)` for every contract the registry does not hold whose
    /// events have the shape of a pool we index — trades the registry makes us
    /// drop (task 0291). See [`unregistered_pool_venue`].
    ///
    /// Separate from `unresolved`, which counts any pool-level `swap` and is the
    /// backfills' fatal guard: that set also holds routers and venues we do not
    /// index at all, so it can never be expected to read zero on the live path.
    /// This one can — a non-zero value means a pool we could price is missing
    /// from `prices.pool_registry`.
    pub unregistered_pool_events: Vec<(&'static str, u32)>,
    /// The contracts behind `unregistered_pool_events`, one entry per contract
    /// per transaction. The caller logs them: this decoder runs again for every
    /// re-read ledger and in callers that never read the count, so it only
    /// logs at debug level.
    pub unregistered_pool_contracts: Vec<String>,
    /// One entry per trade skipped because a leg is a contract BE flags
    /// `is_sac` that no SAC proof resolved, holding that leg's address (task
    /// 0242 D2). Minting it as a `Contract` identity would split its asset.
    pub sac_unproven: Vec<String>,
    /// The Soroban token behind every AMM trade dropped because its
    /// `decimals()` is not known yet (task 0329): one entry per unknown leg of
    /// each dropped trade. A caller that can reach RPC resolves these and
    /// decodes the ledger again.
    pub missing_decimals: Vec<String>,
    /// How many AMM trades were dropped for that reason — trades, not legs.
    /// Whatever is still counted after the caller's second decode is lost
    /// volume.
    pub trades_missing_decimals: u32,
}

fn collect_tx_metas(lcm: &LedgerCloseMeta) -> Vec<&TransactionMeta> {
    match lcm {
        LedgerCloseMeta::V0(v) => v
            .tx_processing
            .iter()
            .map(|p| &p.tx_apply_processing)
            .collect(),
        LedgerCloseMeta::V1(v) => v
            .tx_processing
            .iter()
            .map(|p| &p.tx_apply_processing)
            .collect(),
        LedgerCloseMeta::V2(v) => v
            .tx_processing
            .iter()
            .map(|p| &p.tx_apply_processing)
            .collect(),
    }
}

fn ledger_header(lcm: &LedgerCloseMeta) -> (u32, i64) {
    match lcm {
        LedgerCloseMeta::V0(v) => (
            v.ledger_header.header.ledger_seq,
            v.ledger_header.header.scp_value.close_time.0 as i64,
        ),
        LedgerCloseMeta::V1(v) => (
            v.ledger_header.header.ledger_seq,
            v.ledger_header.header.scp_value.close_time.0 as i64,
        ),
        LedgerCloseMeta::V2(v) => (
            v.ledger_header.header.ledger_seq,
            v.ledger_header.header.scp_value.close_time.0 as i64,
        ),
    }
}

/// Convert an xdr-parser typed-JSON SCVal into an `extractors_core::TaggedValue`.
fn json_to_tagged(v: &Value) -> TaggedValue {
    let Some(obj) = v.as_object() else {
        return TaggedValue::Null;
    };
    let ty = obj.get("type").and_then(|t| t.as_str()).unwrap_or("");
    let val = obj.get("value");
    match ty {
        "sym" => TaggedValue::Symbol(val.and_then(|v| v.as_str()).unwrap_or_default().to_string()),
        "string" | "str" => {
            TaggedValue::String(val.and_then(|v| v.as_str()).unwrap_or_default().to_string())
        }
        "address" => {
            TaggedValue::Address(val.and_then(|v| v.as_str()).unwrap_or_default().to_string())
        }
        "i128" | "u128" | "i64" | "u64" | "i32" | "u32" | "i256" | "u256" => {
            TaggedValue::I128(json_int(val))
        }
        "map" => {
            let entries = val.and_then(|v| v.as_array()).cloned().unwrap_or_default();
            let pairs = entries
                .iter()
                .filter_map(|e| {
                    let o = e.as_object()?;
                    Some((
                        json_to_tagged(o.get("key")?),
                        json_to_tagged(o.get("value")?),
                    ))
                })
                .collect();
            TaggedValue::Map(pairs)
        }
        "vec" => {
            let items = val.and_then(|v| v.as_array()).cloned().unwrap_or_default();
            TaggedValue::Vec(items.iter().map(json_to_tagged).collect())
        }
        _ => TaggedValue::Null,
    }
}

/// Parse an SCVal numeric `value` (string or JSON number) into i128. Oversized
/// values (u256 hex, etc.) fall back to 0 — they are not used for AMM amounts.
fn json_int(val: Option<&Value>) -> i128 {
    match val {
        Some(Value::String(s)) => s.parse::<i128>().unwrap_or(0),
        Some(Value::Number(n)) => n.as_i64().map(i128::from).unwrap_or(0),
        _ => 0,
    }
}

/// The string/symbol value of the topic at `idx`, if any.
fn topic_symbol(topics: &Value, idx: usize) -> Option<&str> {
    topics
        .as_array()?
        .get(idx)?
        .as_object()?
        .get("value")?
        .as_str()
}

/// First topic's symbol value, if any (the event "signature"). Note: some
/// factories (Soroswap) put a name String in topic[0] and the real action
/// symbol in topic[1] — see `learn_factory`.
fn signature(topics: &Value) -> Option<&str> {
    topic_symbol(topics, 0)
}

/// The SEP-11 asset a SAC names in its own `transfer`/`mint`/`burn`/`clawback`
/// event: the last topic, when it is a string (task 0242). Only a claim until
/// [`AssetRegistry::learn_sac`] checks it against the emitter.
fn sac_proof(topics: &Value) -> Option<&str> {
    if !matches!(
        signature(topics),
        Some("transfer" | "mint" | "burn" | "clawback")
    ) {
        return None;
    }
    let last = topics.as_array()?.last()?.as_object()?;
    match last.get("type")?.as_str()? {
        "string" | "str" => last.get("value")?.as_str(),
        _ => None,
    }
}

/// Feed every SAC proof among one transaction's events to the registry, before
/// its trades are classified, so event order inside the transaction does not
/// matter (task 0242 D1).
fn learn_sacs<'a>(
    events: impl IntoIterator<Item = (&'a str, &'a Value)>,
    assets: &mut AssetRegistry,
) {
    for (contract_id, topics) in events {
        if let Some(sep11) = sac_proof(topics) {
            assets.learn_sac(contract_id, sep11);
        }
    }
}

/// Process all Soroban events in one ledger.
pub fn process_ledger(
    lcm: &LedgerCloseMeta,
    reg: &mut Registries,
    assets: &mut AssetRegistry,
) -> LedgerSoroban {
    let (ledger_seq, closed_at) = ledger_header(lcm);
    let tx_metas = collect_tx_metas(lcm);
    let ledger_events = LedgerEvents::new(ledger_seq, closed_at, &tx_metas);
    let mut out = LedgerSoroban::default();

    for tx_index in 0..tx_metas.len() {
        let tx_id = format!("{ledger_seq}:{tx_index}");
        // Consensus events only; the diagnostic mirrors come back in
        // `.diagnostic`, unread. An event's position here is its per-tx
        // `event_index`: tx-level events first, then per-op.
        let events = ledger_events.extract(tx_index, &tx_id).events;

        // Grouped AMM event rows by emitting contract, order preserved.
        let mut amm_groups: HashMap<String, Vec<SorobanEventRow>> = HashMap::new();

        for (event_index, ev) in events.iter().enumerate() {
            let Some(contract_id) = ev.body.contract_id.clone() else {
                continue;
            };
            let sig = signature(&ev.body.topics);

            match sig {
                Some("REFLECTOR") => decode_reflector(ev, assets, &mut out),
                Some("REDSTONE") => decode_redstone(ev, &mut out),
                _ => {
                    // Factory events grow the registry; pool events are queued.
                    learn_factory(&contract_id, &ev.body.topics, &ev.body.data, reg);
                    let row = SorobanEventRow {
                        contract_id: contract_id.clone(),
                        transaction_id: tx_id.clone(),
                        ledger_sequence: ledger_seq as u64,
                        event_index: event_index as u32,
                        topics: topics_to_tagged(&ev.body.topics),
                        data: json_to_tagged(&ev.body.data),
                    };
                    amm_groups.entry(contract_id).or_default().push(row);
                }
            }
        }

        learn_sacs(
            events
                .iter()
                .filter_map(|ev| Some((ev.body.contract_id.as_deref()?, &ev.body.topics))),
            assets,
        );
        classify_amm_groups(
            amm_groups,
            tx_index as u16,
            reg,
            assets,
            ledger_seq,
            closed_at,
            &mut out,
        );
    }

    out
}

/// A Soroban contract event sourced from an external store (BE's ClickHouse
/// `default.soroban_events`) rather than decoded from `LedgerCloseMeta`.
///
/// `topics` / `data` are the **xdr-parser typed-JSON SCVal trees** — the exact
/// shape BE persists in the `topics_xdr` / `data_xdr` columns (misnamed: they
/// are JSON, not XDR). This is the same `serde_json::Value` shape
/// [`process_ledger`] feeds through `json_to_tagged` / `topics_to_tagged`, so
/// repricing from these rows is byte-identical to the live decode path.
///
/// `contract_id` is the resolved `C…` strkey (BE stores an Int64 surrogate;
/// the caller resolves it via `soroban_contracts`). `transaction_id` is only a
/// grouping key — any stable per-transaction identifier works.
#[derive(Debug, Clone)]
pub struct RawSorobanEvent {
    pub contract_id: String,
    pub transaction_id: String,
    /// Position of this event's transaction in the ledger's apply order (task
    /// 0286 D1). The live path takes it from `process_ledger`'s enumeration;
    /// the events-backfill path reads BE's `soroban_events.application_order`
    /// straight off the event row — there is no join and so no "not found"
    /// state (task 0304). The column is `Int16`, and a NEGATIVE value is not a
    /// position, so that one case falls back to 0, counted and warned: a run
    /// reporting any of those has ordered those fills wrong.
    pub transaction_index: u16,
    pub ledger_sequence: u32,
    pub event_index: u32,
    pub topics: Value,
    pub data: Value,
}

/// Reprice AMM candles from externally-sourced Soroban events for **one ledger**
/// — the CH-to-CH backfill seam (task 0097).
///
/// This mirrors the AMM path of [`process_ledger`] exactly: it runs the same
/// private `learn_factory` → group-by-contract → `classify_amm_groups` →
/// `dispatch` → `amm_trade_to_tick` chain, so a re-priced candle is identical to
/// what the live processor would have written from the original ledger (same
/// `asset_id`s, SAC collapse, canonical orientation, decimals, and RMT
/// `version`). Keeping this in-module means the reuse costs zero duplicated
/// extraction logic and no privates are leaked.
///
/// Scope: **AMM only.** Oracle events (`REFLECTOR` / `REDSTONE`) are skipped —
/// oracle repricing is out of scope for 0097 and their `OhlcvWriter` oracle
/// path is unchanged. Appends AMM ticks and unresolved-pool records to `out`.
///
/// `events` MUST all belong to `ledger_seq` and be pre-ordered by
/// `(transaction_index, transaction_id, event_index)` — the run layer's
/// `ORDER BY` guarantees this (task 0286 put the transaction's apply order
/// ahead of its id), so a transaction's events stay CONTIGUOUS and factory
/// events register a pool before that pool's swaps within the window.
///
/// Second precondition, introduced with that ordering: every event of one
/// transaction carries the SAME `transaction_index`. It holds because the
/// producer reads the apply order per transaction, but if a mixed
/// resolved/fallback pair ever reached one `transaction_id` the whole group
/// would silently take the first row's value — so it is asserted in debug.
pub fn process_soroban_event_rows(
    ledger_seq: u32,
    closed_at: i64,
    events: &[RawSorobanEvent],
    reg: &mut Registries,
    assets: &mut AssetRegistry,
    out: &mut LedgerSoroban,
) {
    // Contiguous group by transaction_id (input is pre-ordered), preserving the
    // per-tx event order that `learn_factory` and `classify_amm_groups` rely on.
    let mut tx_start = 0usize;
    while tx_start < events.len() {
        let tx_id = &events[tx_start].transaction_id;
        let mut tx_end = tx_start + 1;
        while tx_end < events.len() && &events[tx_end].transaction_id == tx_id {
            tx_end += 1;
        }

        let mut amm_groups: HashMap<String, Vec<SorobanEventRow>> = HashMap::new();
        for ev in &events[tx_start..tx_end] {
            // Oracle signatures are out of scope for this seam; skip them so they
            // are never mistaken for AMM pool events.
            match signature(&ev.topics) {
                Some("REFLECTOR") | Some("REDSTONE") => continue,
                _ => {}
            }
            // Factory events grow the registry; pool events are queued.
            learn_factory(&ev.contract_id, &ev.topics, &ev.data, reg);
            let row = SorobanEventRow {
                contract_id: ev.contract_id.clone(),
                transaction_id: ev.transaction_id.clone(),
                ledger_sequence: ev.ledger_sequence as u64,
                event_index: ev.event_index,
                topics: topics_to_tagged(&ev.topics),
                data: json_to_tagged(&ev.data),
            };
            amm_groups
                .entry(ev.contract_id.clone())
                .or_default()
                .push(row);
        }

        // Every event of a transaction carries the same apply order; the group
        // is contiguous by construction, so the first row's value is the
        // group's. Asserted rather than assumed: a mixed group would silently
        // order half a transaction's fills wrong (task 0286 WR-09).
        let transaction_index = events[tx_start].transaction_index;
        debug_assert!(
            events[tx_start..tx_end]
                .iter()
                .all(|e| e.transaction_index == transaction_index),
            "events of transaction {tx_id} disagree on transaction_index"
        );
        // No `learn_sacs` here, unlike `process_ledger`: events-backfill streams
        // pool events only, so a SAC's own transfer/mint/burn/clawback never
        // reaches this seam. Its proofs come from `preload_sac_resolver` at run
        // start, before the first chunk (`execute`'s test pins the order).
        classify_amm_groups(
            amm_groups,
            transaction_index,
            reg,
            assets,
            ledger_seq,
            closed_at,
            out,
        );
        tx_start = tx_end;
    }
}

/// Classify each contract's queued AMM event rows against the current registry.
///
/// This is the resolvability seam **task 0078** protects. A pool present in
/// `reg.venue` is dispatched to price ticks (appended to `out.amm_ticks`); a
/// pool that is *absent* but emitted a `swap` is recorded in `out.unresolved`
/// so its dropped volume is visible to the post-run re-check (guard from task
/// 0053 decision #3). With the live processor now preloading `pool_registry`
/// (0078), a pre-existing pool is seeded before its first live swap and lands in
/// `amm_ticks` instead of `unresolved` — the empty-registry regression this fix
/// closes. Kept a standalone fn so that seeded-vs-unseeded behaviour is
/// unit-testable without a full XDR `LedgerCloseMeta` AMM fixture (none exist).
fn classify_amm_groups(
    amm_groups: HashMap<String, Vec<SorobanEventRow>>,
    transaction_index: u16,
    reg: &Registries,
    assets: &mut AssetRegistry,
    ledger_seq: u32,
    closed_at: i64,
    out: &mut LedgerSoroban,
) {
    for (contract_id, rows) in amm_groups {
        // Pool-level `swap` events for this contract — the volume-bearing events
        // whose loss must never be silent. Computed once and reused by both the
        // unknown-venue branch and the venue-known-but-unpriced fallback below.
        //
        // Exception (task 0087): the Aquarius *router* emits a `swap` *summary*
        // (address `Vec` at topic[1]) wrapping the pool-level `trade`. It is
        // deliberately ignored for pricing — matching it would double-count the
        // pool `trade` — and must NOT be flagged as a gap, or it fatal-trips the
        // unresolved-pools guard. A genuine pool `swap` carries no address `Vec`
        // at topic[1] and is still counted here.
        //
        // Comet (task 0300): its swap's topic[0] is "POOL", not "swap", so it
        // has its own arm — without it a Comet decode failure would be
        // invisible. `is_pool_swap` is the predicate its extractor decodes by.
        //
        // Curve (task 0369): its trade is an `exchange`, with the same need.
        // Only a 2-coin pool's counts: the one 3-coin pool is out of scope and
        // must not trip the unresolved-pools guard.
        let swaps: Vec<&SorobanEventRow> = rows
            .iter()
            .filter(|r| {
                r.topics.first().and_then(|t| t.as_str()) == Some("swap")
                    || comet_extractor::is_pool_swap(r)
                    || curve_extractor::is_two_coin_exchange(r)
            })
            .filter(|r| !is_aquarius_router_swap(r))
            .collect();

        let venue = match reg.venue.get(&contract_id) {
            Some(v) => v.clone(),
            None => {
                // Unknown contract that looks like a pool we index: its trades
                // are dropped only because the registry lacks it (task 0291).
                // Counted apart from `unresolved` — see
                // `LedgerSoroban::unregistered_pool_events`.
                let mut by_venue: Vec<(&'static str, u32)> = Vec::new();
                for venue in rows.iter().filter_map(unregistered_pool_venue) {
                    let source = venue.as_source();
                    match by_venue.iter_mut().find(|(s, _)| *s == source) {
                        Some((_, n)) => *n += 1,
                        None => by_venue.push((source, 1)),
                    }
                }
                if !by_venue.is_empty() {
                    debug!(
                        contract_id,
                        ?by_venue,
                        "pool events from a contract missing from pool_registry"
                    );
                    out.unregistered_pool_events.extend(by_venue);
                    out.unregistered_pool_contracts.push(contract_id.clone());
                }
                // Unknown contract. Most are not AMM pools and are correctly
                // ignored — but if this one emitted a pool-level `swap`, its
                // volume is being dropped. Record it for the post-run re-check
                // instead of silently skipping (guard from task 0053 decision #3).
                if let Some(rec) = unresolved_from_swaps(contract_id, &swaps, ledger_seq) {
                    out.unresolved.push(rec);
                }
                continue;
            }
        };

        let source = venue.as_source();
        match dispatch(&rows, &reg.venue, &reg.phoenix, reg.pair_registries()) {
            Ok(trades) => {
                for t in trades {
                    // Before `canonicalise`, so a skipped trade interns nothing.
                    if let Some(sac) = [&t.token_in, &t.token_out]
                        .into_iter()
                        .find(|c| assets.is_unproven_sac(c))
                    {
                        out.sac_unproven.push(sac.clone());
                        continue;
                    }
                    let unknown_legs = out.missing_decimals.len();
                    if let Some(tick) = amm_trade_to_tick(
                        &t,
                        transaction_index,
                        closed_at,
                        assets,
                        &mut out.missing_decimals,
                    ) {
                        out.amm_ticks.push((source, tick));
                    } else if out.missing_decimals.len() > unknown_legs {
                        out.trades_missing_decimals += 1;
                    }
                }
            }
            Err(e) => {
                // Count it, don't just log it — see `LedgerSoroban::dispatch_errors`.
                // Gated on `!swaps.is_empty()` so only groups carrying real
                // pool-level `swap` events count as lost volume.
                if !swaps.is_empty() {
                    out.dispatch_errors.push((source, swaps.len() as u32));
                }
                warn!(contract_id, error = %e, "amm dispatch error");
            }
        }

        // The one silent-drop task 0096 closes: a Soroswap pool that is
        // venue-known but ABSENT from `reg.soroswap` (its pair tokens were not
        // seeded before this run). A Soroswap `swap` omits the token pair, so
        // `dispatch` cannot price it and returns `Ok(vec![])`; because the pool
        // IS venue-known it never reached the unknown-venue branch, so its swap
        // volume vanished with neither a candle NOR an `unresolved_pools` row.
        // Record it once so the dropped volume is visible. Seeding the registry
        // makes it resolvable, so `run.rs`'s re-check keeps `still_unresolved`
        // 0 — recorded, recoverable, not a fatal genuine-gap.
        //
        // Scoped narrowly to this pair-resolution miss (checked directly against
        // `reg.soroswap`, NOT inferred from a zero tick count): a *resolvable*
        // pool that merely produced no tick — a zero-amount swap, an unmappable
        // asset, or a Phoenix dispatch error — is NOT a dropped-pool gap and is
        // deliberately not recorded here. Inferring the gap from "no tick" would
        // flood `unresolved_pools` with false positives on healthy pools and
        // grow the run's in-memory `unresolved` unboundedly.
        let pair_unresolved = match venue {
            Venue::Soroswap => !reg.soroswap.contains(&contract_id),
            // SushiSwap is pair-backed too (task 0290), so the same miss is
            // possible and must be just as loud.
            Venue::Sushiswap => !reg.sushiswap.contains(&contract_id),
            // And Curve's 2-coin pools (task 0369).
            Venue::Curve => !reg.curve.contains(&contract_id),
            Venue::Aquarius | Venue::Phoenix | Venue::Comet => false,
        };
        if pair_unresolved && let Some(rec) = unresolved_from_swaps(contract_id, &swaps, ledger_seq)
        {
            out.unresolved.push(rec);
        }
    }
}

/// Build an [`UnresolvedPoolSwap`] from a contract's pool-level `swap` events, or
/// `None` if it emitted none. Shared by the unknown-venue branch and the
/// venue-known-but-unpriced fallback in [`classify_amm_groups`] so both record
/// the dropped volume identically (task 0096).
fn unresolved_from_swaps(
    contract_id: String,
    swaps: &[&SorobanEventRow],
    ledger_seq: u32,
) -> Option<UnresolvedPoolSwap> {
    let first = swaps.first()?;
    Some(UnresolvedPoolSwap {
        contract_id,
        ledger_sequence: ledger_seq,
        swap_count: swaps.len() as u32,
        sample_topics: format!("{:?}", first.topics),
    })
}

/// The venue whose POOL emits an event of this shape — one match per trade — or
/// `None`. Used only for contracts absent from the registry, to count the
/// trades a registry gap drops (task 0291). Mirrors what each extractor reads:
///
/// - Aquarius pool `trade`: `[Symbol("trade"), Address(sold), Address(bought), Address(trader)]`
///   (all three pool kinds, `concentrated` included — task 0291 checked a
///   concentrated pool's `trade` against `AquariusPoolExtractor`);
/// - Soroswap pair `swap`: `[String("SoroswapPair"), Symbol("swap")]`;
/// - Phoenix XYK swap: a group of `[String("swap"), String(<field>)]` rows, of
///   which exactly one carries `sell_token`, so that row stands for the swap.
///
/// - SushiSwap V3 pool `swap`: `[Symbol("swap")]` **with `amount0`/`amount1` in
///   the data** (task 0290).
///
/// - Comet pool swap: `[Symbol("POOL"), Symbol("swap")]` (task 0300). Its
///   other `POOL/*` topics (`deposit`, `join_pool`, `exit_pool`, `withdraw`)
///   are liquidity and never counted; the newer Comet wasm's
///   `[swap_event, POOL, swap]` is out of scope and not counted either.
///
/// - Curve 2-coin pool `exchange`: `[Symbol("exchange"), Address(buyer),
///   U32(in), U32(out)]` with two `post_state.active_balances` (task 0369).
///   A 3-coin pool's exchange is out of scope and not counted.
///
/// The router `swap` summaries match none of these, so on a complete registry
/// this counts nothing.
///
/// ⚠️ The SushiSwap arm CANNOT key on the topic alone: its two routers
/// (`CDMIM23W…`, `CAUF4DFY…`) emit the identical `[Symbol("swap")]` topic and
/// differ only in the data — `{ amount_in, amount_out }` against the pool's
/// `{ amount0, amount1, liquidity, sqrt_price_x96, tick }`. Matching the topic
/// alone would count every router swap as a missing pool, which is the
/// double-counting shape task 0285 warned about.
fn unregistered_pool_venue(row: &SorobanEventRow) -> Option<Venue> {
    let t0 = row.topics.first().and_then(|t| t.as_str())?;
    let is_address = |i: usize| row.topics.get(i).and_then(|t| t.as_address()).is_some();
    match t0 {
        // Four topics, the trader included (task 0345): a 3-topic `trade` is a
        // launchpad's (`trade`, token, trader) or an order book's (`trade`,
        // selling, buying), never an Aquarius pool's.
        "trade" if is_address(1) && is_address(2) && is_address(3) => Some(Venue::Aquarius),
        "SoroswapPair" if topic_str(row, 1) == Some("swap") => Some(Venue::Soroswap),
        "swap" if topic_str(row, 1) == Some("sell_token") => Some(Venue::Phoenix),
        // Ordered after Phoenix's `swap`: both start at the same topic, and
        // Phoenix's is decided by topic[1] before the data is consulted.
        "swap" if has_data_key(row, "amount0") && has_data_key(row, "amount1") => {
            Some(Venue::Sushiswap)
        }
        "POOL" if comet_extractor::is_pool_swap(row) => Some(Venue::Comet),
        "exchange" if curve_extractor::is_two_coin_exchange(row) => Some(Venue::Curve),
        _ => None,
    }
}

/// Whether the event's data map carries `key`. Used to tell a CLMM pool `swap`
/// from a router `swap` that shares its topic shape.
fn has_data_key(row: &SorobanEventRow, key: &str) -> bool {
    match &row.data {
        TaggedValue::Map(m) => m.iter().any(|(k, _)| k.as_str() == Some(key)),
        _ => false,
    }
}

/// The Symbol/String value of topic `i`. `TaggedValue::as_str` also answers for
/// an Address, which must not pass for an action or field name.
fn topic_str(row: &SorobanEventRow, i: usize) -> Option<&str> {
    match row.topics.get(i)? {
        TaggedValue::Symbol(s) | TaggedValue::String(s) => Some(s),
        _ => None,
    }
}

/// Recognise the Aquarius-router `swap` *summary* event by its topic shape.
///
///   topics = [ Symbol("swap"),
///              Vec([ Address(tokenA), Address(tokenB) ]),
///              Address(<swapper>) ]
///
/// The address `Vec` at topic[1] is the router signature: pool-level `swap`
/// events (the genuine-gap case the guard must still catch) never carry it.
/// See the router sample in `lore/4-notes/samples/soroban-events/swap.jsonl`
/// and the emitter note in `aquarius-extractor/src/lib.rs` (task 0087).
fn is_aquarius_router_swap(row: &SorobanEventRow) -> bool {
    row.topics.first().and_then(|t| t.as_str()) == Some("swap")
        && matches!(row.topics.get(1), Some(TaggedValue::Vec(_)))
}

fn topics_to_tagged(topics: &Value) -> Vec<TaggedValue> {
    topics
        .as_array()
        .map(|a| a.iter().map(json_to_tagged).collect())
        .unwrap_or_default()
}

/// Grow `reg` from one factory event, without pricing anything — the discovery
/// half of [`process_soroban_event_rows`] on its own (task 0291). `topics` /
/// `data` are the same typed-JSON SCVal trees [`RawSorobanEvent`] carries. A
/// non-factory event is ignored, so a caller may feed any event through it.
///
/// This is how `events-backfill --discover-pools` fills `prices.pool_registry`
/// with the exact classification the live processor would have learned.
pub fn learn_factory_event(emitter: &str, topics: &Value, data: &Value, reg: &mut Registries) {
    learn_factory(emitter, topics, data, reg);
}

/// Recognise factory events and register the created pool. Detected by event
/// signature (only factories emit these), independent of emitter address.
///
/// The action symbol is not always in topic[0]: Aquarius (`add_pool`) and
/// Phoenix (`create`) emit it there, but Soroswap's factory event is
/// `[String("SoroswapFactory"), Symbol("new_pair")]`, so its action lives in
/// topic[1]. We therefore check both positions.
///
/// `emitter` is the event's contract. Only the Curve arm reads it (task 0369):
/// the other arms are still matched by shape alone.
fn learn_factory(emitter: &str, topics: &Value, data: &Value, reg: &mut Registries) {
    let sig0 = signature(topics);
    let sig1 = topic_symbol(topics, 1);

    // Aquarius router: Symbol("add_pool"), data (pool_address, pool_type)
    if sig0 == Some("add_pool") {
        if let Some(pool) = first_address(data) {
            reg.venue.insert(pool, Venue::Aquarius);
        }
        return;
    }

    // Phoenix factory: [Symbol("create"), Symbol("liquidity_pool")], data Address(pool)
    if sig0 == Some("create") {
        if sig1 == Some("liquidity_pool")
            && let Some(pool) = address_value(data)
        {
            reg.venue.insert(pool.clone(), Venue::Phoenix);
            reg.phoenix.register(pool, phoenix_extractor::POOL_TYPE_XYK);
        }
        return;
    }

    // Soroswap factory: [String("SoroswapFactory"), Symbol("new_pair")],
    // data { token_0, token_1, pair, ... }. The action symbol is in topic[1].
    if sig1 == Some("new_pair") {
        if let TaggedValue::Map(m) = json_to_tagged(data) {
            let get = |k: &str| {
                m.iter()
                    .find(|(key, _)| key.as_str() == Some(k))
                    .and_then(|(_, v)| v.as_address().map(String::from))
            };
            if let (Some(pair), Some(t0), Some(t1)) = (get("pair"), get("token_0"), get("token_1"))
            {
                reg.soroswap.register(pair.clone(), t0, t1);
                reg.venue.insert(pair, Venue::Soroswap);
            }
        }
        return;
    }

    // SushiSwap V3 factory: [Symbol("pool_created")], data
    // { fee, pool_address, sender, tick_spacing, token0, token1 } (task 0290).
    //
    // Matched by SHAPE, like every arm here — no factory address is hardcoded —
    // which is what makes all four deployed factory generations (three on wasm
    // FC9B0DF0, the live one on 9F94C577) register through this one arm. All
    // three addresses are required, so a differently-shaped `pool_created` from
    // some other protocol cannot register a pool with empty tokens.
    if sig0 == Some("pool_created")
        && let TaggedValue::Map(m) = json_to_tagged(data)
    {
        let get = |k: &str| {
            m.iter()
                .find(|(key, _)| key.as_str() == Some(k))
                .and_then(|(_, v)| v.as_address().map(String::from))
        };
        if let (Some(pool), Some(t0), Some(t1)) =
            (get("pool_address"), get("token0"), get("token1"))
        {
            reg.sushiswap.register(pool.clone(), t0, t1);
            reg.venue.insert(pool, Venue::Sushiswap);
        }
        return;
    }

    // Curve StableSwap factory: [Symbol("plain_pool_deployed"), Address(pool),
    // U32(pool_index), Bytes(wasm_hash)], data { coin_count, coins, … } (task
    // 0369). Unlike the arms above, only from Curve's factory, and never over a
    // pool already registered: any contract can emit this name and shape, and
    // would otherwise register a pool of its own at any price, or relabel or
    // re-pair a real one (review of #469). 2-coin pools only: a pool of any
    // other coin count learns nothing and stays unindexed (task 0370).
    if sig0 == Some("plain_pool_deployed")
        && emitter == curve_extractor::MAINNET_FACTORY
        && let Some((pool, pair)) = curve_extractor::two_coin_pool_from_deploy(
            &topics_to_tagged(topics),
            &json_to_tagged(data),
        )
        && !reg.venue.contains_key(&pool)
    {
        reg.curve.register(pool.clone(), pair.token0, pair.token1);
        reg.venue.insert(pool, Venue::Curve);
    }
}

fn address_value(v: &Value) -> Option<String> {
    let o = v.as_object()?;
    if o.get("type")?.as_str()? == "address" {
        return o.get("value")?.as_str().map(String::from);
    }
    None
}

fn first_address(v: &Value) -> Option<String> {
    match json_to_tagged(v) {
        TaggedValue::Vec(items) => items.iter().find_map(|t| t.as_address().map(String::from)),
        TaggedValue::Address(a) => Some(a),
        _ => None,
    }
}

/// Resolve an AMM token (contract address) to a canonical `AssetIdentity`: the
/// underlying classic asset if the address is a known SAC (§12.4), else the
/// `Contract` identity for a pure Soroban token. Only tokens BE does not flag
/// `is_sac` reach the fallback: an unproven SAC is skipped earlier (task 0242).
fn resolve_amm_token(contract_addr: &str, assets: &AssetRegistry) -> AssetIdentity {
    assets
        .resolve_sac(contract_addr)
        .unwrap_or_else(|| AssetIdentity::Contract(contract_addr.to_string()))
}

/// Convert a venue `TradeRow` into a `TradeTick` for the candle accumulator.
///
/// `None` also when a leg's decimals are unknown; that leg's contract is then
/// pushed onto `missing_decimals`.
fn amm_trade_to_tick(
    trade: &extractors_core::TradeRow,
    transaction_index: u16,
    closed_at: i64,
    assets: &mut AssetRegistry,
    missing_decimals: &mut Vec<String>,
) -> Option<TradeTick> {
    // Collapse a SAC token onto its underlying classic identity (§12.4) so
    // AMM-via-SAC and SDEX-classic share one asset_id; a pure Soroban token keeps
    // its contract-address identity.
    let sold = resolve_amm_token(&trade.token_in, assets);
    let bought = resolve_amm_token(&trade.token_out, assets);

    // Task 0300 D1: a swap of a token for itself carries no price, on ANY
    // venue. Compared on the RESOLVED identities (`AssetIdentity: Eq`, and a
    // SAC address is deterministic per asset, so a SAC and its classic form
    // compare equal). It sits BEFORE `canonicalise`, which interns both
    // identities into the registry that is persisted to `prices.assets`. It is
    // not a dispatch error: a `None` tick is consumed in dispatch's `Ok` arm.
    if sold == bought {
        return None;
    }

    // Task 0329: each leg is scaled by its own token's decimals. A pure Soroban
    // token whose `decimals()` is not known yet gets no tick at all — never the
    // fixed 7 this replaced, which put SolvBTC (8) at a tenth of its price and
    // every 18-decimal token 10^11 too low. Checked before `canonicalise`, so a
    // dropped trade interns nothing.
    let (Some(decimals_in), Some(decimals_out)) =
        (assets.decimals_of(&sold), assets.decimals_of(&bought))
    else {
        for leg in [&sold, &bought] {
            if let AssetIdentity::Contract(addr) = leg
                && assets.decimals_of(leg).is_none()
            {
                missing_decimals.push(addr.clone());
            }
        }
        return None;
    };

    let pair = canonicalise(&sold, &bought, assets);

    // Classified on the RAW i128 amounts, in each token's own decimals, BEFORE
    // the scaling below (task 0286, ADR 0287 §1): scaling turns them into a
    // Decimal, and after that the integer unit the rounding bound reasons about
    // is gone — every fill would look equally precise.
    let bound_holds = price_forming_i128(trade.amount_in, trade.amount_out);

    let amount_in = Decimal::try_from_i128_with_scale(trade.amount_in, decimals_in).ok()?;
    let amount_out = Decimal::try_from_i128_with_scale(trade.amount_out, decimals_out).ok()?;
    if amount_in.is_zero() || amount_out.is_zero() {
        return None;
    }

    // Checked: with per-token scales the quotient carries a factor of up to
    // 10^28 (a 28-decimal leg against a 0-decimal one), past `Decimal::MAX`,
    // and the plain `/` panics on overflow. A price no `Decimal` can hold is
    // not one the candle columns could store either, so the trade is dropped.
    let (price, volume_base, volume_quote) = if pair.inverted {
        (amount_in.checked_div(amount_out)?, amount_out, amount_in)
    } else {
        (amount_out.checked_div(amount_in)?, amount_in, amount_out)
    };

    // The bound clears a fill whose two legs are both enormous and says nothing
    // about where their quotient lands. A quotient under the candle's
    // `Decimal(38, 14)` resolution stores as 0, and a fill that cannot print a
    // price does not form one (task 0286, VERIFY-0286-local discrepancy 4) —
    // the same rule the classic path applies in `tick.rs`.
    let price_forming = bound_holds && price_survives_column_scale(price);

    Some(TradeTick {
        ledger_sequence: trade.ledger_sequence as u32,
        closed_at,
        transaction_index,
        operation_index: (trade.first_event_index & 0xFFFF) as u16,
        claim_index: 0,
        base: pair.base,
        quote: pair.quote,
        price,
        volume_base,
        volume_quote,
        price_forming,
    })
}

/// Decode a REFLECTOR `update` event: data.update_data is a vec of
/// [asset_key, price_i128@1e14] pairs; topic[2] is the u64 ms timestamp.
fn decode_reflector(ev: &ExtractedEvent, assets: &mut AssetRegistry, out: &mut LedgerSoroban) {
    let ts_ms = ev
        .body
        .topics
        .as_array()
        .and_then(|t| t.get(2))
        .and_then(|t| t.as_object())
        .and_then(|o| o.get("value"))
        .and_then(|v| v.as_u64())
        .unwrap_or((ev.created_at.max(0) as u64) * 1000);
    let timestamp = (ts_ms / 1000) as u32;

    let TaggedValue::Map(m) = json_to_tagged(&ev.body.data) else {
        return;
    };
    let Some((_, update_data)) = m.iter().find(|(k, _)| k.as_str() == Some("update_data")) else {
        return;
    };
    let TaggedValue::Vec(entries) = update_data else {
        return;
    };
    for entry in entries {
        if let TaggedValue::Vec(kv) = entry
            && kv.len() >= 2
        {
            let key = kv[0].as_str().map(String::from);
            let price = kv[1].as_i128();
            if let (Some(key), Some(price)) = (key, price) {
                // Resolve to the canonical identity (task 0061 §5). Only the
                // USD-pegged stables + XLM resolve; every other symbol is
                // dropped — either it has no Stellar identity (EUR, BTC, …) or
                // it's a tradeable asset we deliberately don't price through
                // (EURC). See `reflector_key_to_identity` for the distinction.
                let Some(identity) = reflector_key_to_identity(&key) else {
                    continue;
                };
                assets.intern(&identity);
                out.oracle.push(OracleSample {
                    timestamp,
                    identity: Some(identity),
                    oracle_name: "reflector".to_string(),
                    price_usd: price, // already 1e14-scaled
                    raw_data: format!("{{\"asset\":\"{key}\"}}"),
                });
            }
        }
    }
}

/// REDSTONE carries a base64 XDR `bytes` payload (updated_feeds map). Full XDR
/// decode is deferred; we capture one row per event with the raw payload so the
/// `oracle_prices` byte footprint is measured (price left 0).
///
/// REDSTONE does not decode a per-asset symbol, so there is no tradeable asset to
/// resolve. We deliberately do NOT intern the emitting oracle contract into the
/// `AssetRegistry`: an oracle feed is not an asset, and interning it would persist
/// it to `prices.assets` and leak it into the contract-keyed read surface
/// (`identity_by_contract`, `current_price_usd`), where a consumer resolving a
/// pool-leg contract address could match an oracle feed as if it were a token.
/// Instead the row carries no identity, which `oracle_prices` stores under the
/// sentinel id 0 (task 0139) — no asset's id, so it maps to no `prices.assets`
/// row. That id is functionally dead anyway (price_usd = 0, oracle_name =
/// 'redstone'; never read by the `reflector` ASOF join), and the raw payload is
/// preserved for the byte-footprint measurement.
fn decode_redstone(ev: &ExtractedEvent, out: &mut LedgerSoroban) {
    let raw = ev
        .body
        .data
        .as_object()
        .and_then(|o| o.get("value"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    out.oracle
        .push(redstone_sample(ev.created_at.max(0) as u32, raw));
}

/// The REDSTONE row: no identity, no price, the raw payload.
fn redstone_sample(timestamp: u32, raw_data: String) -> OracleSample {
    OracleSample {
        timestamp,
        identity: None,
        oracle_name: "redstone".to_string(),
        price_usd: 0,
        raw_data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canonical::USDT_ISSUER;
    use serde_json::json;

    #[test]
    fn json_to_tagged_handles_map_and_i128() {
        let v = json!({"type":"map","value":[
            {"key":{"type":"sym","value":"amount0"},"value":{"type":"i128","value":"123"}}
        ]});
        let t = json_to_tagged(&v);
        match t {
            TaggedValue::Map(m) => {
                assert_eq!(m[0].0.as_str(), Some("amount0"));
                assert_eq!(m[0].1.as_i128(), Some(123));
            }
            _ => panic!("expected map"),
        }
    }

    #[test]
    fn sac_proof_reads_a_string_last_topic_of_a_sac_signature() {
        // Task 0242: transfer/mint/burn/clawback carry the SEP-11 asset last.
        let topics = |sig: &str, last: Value| {
            json!([
                {"type":"sym","value":sig},
                {"type":"address","value":"GFROM"},
                last
            ])
        };
        let s = |v: &str| json!({"type":"string","value":v});
        let cases: [(&str, Value, Option<&str>); 8] = [
            ("transfer", s("XCR:G"), Some("XCR:G")),
            ("mint", s("native"), Some("native")),
            ("burn", s("XCR:G"), Some("XCR:G")),
            (
                "clawback",
                json!({"type":"str","value":"XCR:G"}),
                Some("XCR:G"),
            ),
            ("swap", s("XCR:G"), None),
            ("approve", s("XCR:G"), None),
            ("transfer", json!({"type":"address","value":"GTO"}), None),
            ("transfer", json!({"type":"sym","value":"XCR"}), None),
        ];
        for (sig, last, want) in cases {
            assert_eq!(sac_proof(&topics(sig, last.clone())), want, "{sig} {last}");
        }
        assert_eq!(sac_proof(&json!([])), None, "empty topics");
    }

    #[test]
    fn signature_reads_topic0_symbol() {
        let topics = json!([{"type":"sym","value":"REFLECTOR"},{"type":"sym","value":"update"}]);
        assert_eq!(signature(&topics), Some("REFLECTOR"));
    }

    #[test]
    fn soroswap_factory_action_symbol_is_in_topic1() {
        // Regression: the Soroswap factory event carries a name String in
        // topic[0] and the real action symbol ("new_pair") in topic[1].
        // learn_factory must key off topic[1] for Soroswap — keying off
        // topic[0] (signature) silently never registers any Soroswap pool, so
        // all Soroswap swaps drop.
        let topics = json!([
            {"type":"string","value":"SoroswapFactory"},
            {"type":"sym","value":"new_pair"}
        ]);
        assert_eq!(signature(&topics), Some("SoroswapFactory"));
        assert_eq!(topic_symbol(&topics, 1), Some("new_pair"));
    }

    /// Task 0290. The SushiSwap V3 factory's `pool_created` carries the token
    /// pair in the EVENT, so a pool is learned exactly like a Soroswap
    /// `new_pair` — no contract-storage read.
    ///
    /// Payload is a real production event from the live factory
    /// `CD3KRKGD…GLYF` at ledger 64,116,662. Because `learn_factory` matches on
    /// SHAPE and never on a factory address, this one arm also covers the three
    /// earlier factory generations (wasm `FC9B0DF0`) whose pools still trade.
    #[test]
    fn sushiswap_factory_pool_created_learns_the_pair() {
        let topics = json!([{"type":"sym","value":"pool_created"}]);
        let data = json!({"type":"map","value":[
            {"key":{"type":"sym","value":"fee"},"value":{"type":"u32","value":500}},
            {"key":{"type":"sym","value":"pool_address"},
             "value":{"type":"address","value":"CBVHBZSZOS6KRDJ4D44FU2YLIENOVSSLM3UGKW6XQMVIFUAMWIWCVH2U"}},
            {"key":{"type":"sym","value":"sender"},
             "value":{"type":"address","value":"CD3KRKGDRVWPXVB3VXLUMQKMX6XZ6Q2H334IVZD4XXNAMKSRVQL5GLYF"}},
            {"key":{"type":"sym","value":"tick_spacing"},"value":{"type":"i32","value":10}},
            {"key":{"type":"sym","value":"token0"},
             "value":{"type":"address","value":"CBSJZEIO5C7KC2SF3MKSNXXJSW5G3VTNBX4ATMKUI3B2MR4JKM4R26YF"}},
            {"key":{"type":"sym","value":"token1"},
             "value":{"type":"address","value":"CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75"}}
        ]});

        let mut reg = Registries::new();
        learn_factory("", &topics, &data, &mut reg);

        let pool = "CBVHBZSZOS6KRDJ4D44FU2YLIENOVSSLM3UGKW6XQMVIFUAMWIWCVH2U";
        assert_eq!(reg.venue.get(pool), Some(&Venue::Sushiswap));
        let pair = reg.sushiswap.lookup(pool).expect("pair registered");
        assert_eq!(
            pair.token0,
            "CBSJZEIO5C7KC2SF3MKSNXXJSW5G3VTNBX4ATMKUI3B2MR4JKM4R26YF"
        );
        assert_eq!(
            pair.token1,
            "CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75"
        );
        // It must not leak into the Soroswap registry — separate instances.
        assert!(!reg.soroswap.contains(pool));
    }

    /// A `pool_created` missing an address registers nothing, rather than a
    /// pool with empty tokens that would later price against asset "".
    #[test]
    fn sushiswap_pool_created_without_tokens_registers_nothing() {
        let topics = json!([{"type":"sym","value":"pool_created"}]);
        let data = json!({"type":"map","value":[
            {"key":{"type":"sym","value":"pool_address"},
             "value":{"type":"address","value":"CBVHBZSZOS6KRDJ4D44FU2YLIENOVSSLM3UGKW6XQMVIFUAMWIWCVH2U"}},
            {"key":{"type":"sym","value":"token0"},
             "value":{"type":"address","value":"CBSJZEIO5C7KC2SF3MKSNXXJSW5G3VTNBX4ATMKUI3B2MR4JKM4R26YF"}}
        ]});

        let mut reg = Registries::new();
        learn_factory("", &topics, &data, &mut reg);

        assert_eq!(reg.pool_count(), 0);
        assert!(reg.venue.is_empty());
    }

    #[test]
    fn reflector_resolves_quote_symbols_to_canonical_identities() {
        assert_eq!(
            reflector_key_to_identity("XLM"),
            Some(AssetIdentity::Native)
        );
        assert_eq!(
            reflector_key_to_identity("USDC"),
            Some(AssetIdentity::Credit {
                code: "USDC".to_string(),
                issuer: USDC_ISSUER.to_string(),
            })
        );
    }

    /// Task 0172. Separate from the FX/crypto drop test below because the reason
    /// is different: USDT *is* a tradeable Stellar asset with a candle history —
    /// it is dropped because the Reflector feed named "USDT" prices Tether's own
    /// token (at par), not the Stellar IOU from `USDT_ISSUER` (~$0.13 since it
    /// depegged in June 2022).
    ///
    /// This test is the guard on the whole fix. The oracle tier runs before the
    /// peg-pivot tier and wins where it applies, so a `Some(...)` here puts an
    /// oracle row on this identity and re-pegs every USDT-quoted candle to $1.00 —
    /// silently, and in the tier that 0172 did not touch.
    #[test]
    fn reflector_drops_usdt_because_the_ticker_is_not_this_issuer() {
        assert_eq!(
            reflector_key_to_identity("USDT"),
            None,
            "USDT must not resolve to an oracle identity: the ticker feed is \
             Tether's token at par, but {USDT_ISSUER} is a depegged Stellar IOU \
             trading at ~$0.13. It is priced by measurement through the pivot."
        );
    }

    /// Task 0196 — the companion to `peg_identities_is_exactly_canonical_usdc`
    /// in `oracle-worker`, for the other half of the oracle surface.
    ///
    /// The per-symbol tests above each check one key. This checks the **set**:
    /// across every key the captured Reflector samples contain, exactly three
    /// resolve, and they are all the same two assets. A new `Some` arm changes
    /// this list and fails here, which is the point — an identity must not join
    /// the oracle surface without someone writing down why the feed's ticker
    /// names that issuer.
    #[test]
    fn reflector_resolves_exactly_xlm_and_usdc_and_nothing_else() {
        // Every key observed in lore/4-notes/samples/soroban-events/REFLECTOR.jsonl.
        const OBSERVED_KEYS: &[&str] = &[
            "XLM", "native", "USDC", "USDT", "EURC", "BTC", "ETH", "EUR", "GBP", "XAU",
        ];
        let resolved: Vec<&str> = OBSERVED_KEYS
            .iter()
            .copied()
            .filter(|k| reflector_key_to_identity(k).is_some())
            .collect();
        assert_eq!(
            resolved,
            vec!["XLM", "native", "USDC"],
            "exactly XLM (two spellings) and USDC may resolve. Anything else \
             reaches prices.oracle_prices keyed to a Stellar issuer, which is a \
             claim that the feed prices THAT issuer — see task 0196 for what \
             that cost when it was wrong for USDT."
        );
    }

    #[test]
    fn reflector_drops_non_stellar_reference_symbols() {
        // FX/crypto references (real keys in the captured samples) have no
        // Stellar tradeable identity — they must not be minted into the asset
        // registry / prices.assets.
        for k in ["EUR", "GBP", "BTC", "ETH", "EURC", "XAU"] {
            assert_eq!(reflector_key_to_identity(k), None, "key {k} should drop");
        }
    }

    #[test]
    fn reflector_usdc_matches_trade_quote_identity() {
        // The load-bearing guarantee (task 0061 §5): a Reflector USDC oracle row
        // and a candle whose quote is USDC carry the SAME identity, so ClickHouse
        // gives them the same asset_id (task 0139) and the enrichment ASOF join
        // `o.asset_id = p.quote_asset_id` matches.
        let usdc = AssetIdentity::Credit {
            code: "USDC".to_string(),
            issuer: USDC_ISSUER.to_string(),
        };
        assert_eq!(reflector_key_to_identity("USDC"), Some(usdc.clone()));
        let mut assets = AssetRegistry::from_existing(vec![]);
        // Trade path interns USDC as a quote; the oracle path finds it known.
        assert!(assets.intern(&usdc));
        assert!(!assets.intern(&reflector_key_to_identity("USDC").unwrap()));
        assert_eq!(assets.assets().count(), 1);
    }

    #[test]
    fn a_redstone_sample_names_no_asset() {
        // An oracle feed is not an asset (task 0061 review #2): its row must map
        // to NO `prices.assets` row, so it cannot leak into the contract read
        // surface (`identity_by_contract` / `current_price_usd`). It carries no
        // identity, which `oracle_prices` stores under the sentinel id 0, never
        // an asset's id (task 0139). `decode_redstone` takes no registry, so it
        // cannot intern the emitting contract either.
        let sample = redstone_sample(1_700_000_000, "AAAA".to_string());
        assert_eq!(sample.identity, None);
        assert_eq!(
            (sample.oracle_name.as_str(), sample.price_usd),
            ("redstone", 0)
        );
    }

    #[test]
    fn seeded_pool_swap_prices_where_unseeded_falls_to_unresolved() {
        // Task 0078 resolvability guarantee at the classify seam: an AMM swap for
        // a pre-existing pool must PRICE when the pool_registry is seeded (as the
        // live processor's cold-start preload now provides) and only fall to
        // `unresolved` when the registry is empty (the regression this fix
        // closes). Uses the shared Phoenix xyk swap fixture — no XDR ledger
        // fixture with AMM activity exists to drive the full `process_ledger`.
        use phoenix_extractor::test_fixtures::{
            XLM_USDC_POOL, common_xyk_wasm_hash, make_phoenix_xyk_events,
        };

        const SEQ: u32 = 62_460_522;
        const CLOSED_AT: i64 = 1_700_000_000;
        let group = || {
            let mut g: HashMap<String, Vec<SorobanEventRow>> = HashMap::new();
            g.insert(
                XLM_USDC_POOL.to_string(),
                make_phoenix_xyk_events(XLM_USDC_POOL, 0),
            );
            g
        };

        // Unseeded registry → swap volume is dropped to `unresolved` (the bug).
        let empty = Registries::new();
        let mut assets = AssetRegistry::from_existing(vec![]);
        let mut out = LedgerSoroban::default();
        classify_amm_groups(group(), 0, &empty, &mut assets, SEQ, CLOSED_AT, &mut out);
        assert!(out.amm_ticks.is_empty(), "unseeded pool must not price");
        assert_eq!(
            out.unresolved.len(),
            1,
            "unseeded swap recorded as unresolved"
        );
        assert_eq!(out.unresolved[0].contract_id, XLM_USDC_POOL);

        // Seeded registry (preloaded pool_registry) → the same swap prices.
        let mut seeded = Registries::new();
        seeded
            .venue
            .insert(XLM_USDC_POOL.to_string(), Venue::Phoenix);
        seeded
            .phoenix
            .register_with_wasm(XLM_USDC_POOL.to_string(), 0, common_xyk_wasm_hash());
        let mut assets = AssetRegistry::from_existing(vec![]);
        let mut out = LedgerSoroban::default();
        classify_amm_groups(group(), 0, &seeded, &mut assets, SEQ, CLOSED_AT, &mut out);
        assert!(
            out.unresolved.is_empty(),
            "seeded pool must not fall to unresolved"
        );
        assert_eq!(out.amm_ticks.len(), 1, "seeded swap prices to a tick");
        assert_eq!(
            out.amm_ticks[0].0, "phoenix",
            "tick tagged with the phoenix source"
        );
    }

    fn event(contract: &str, topics: Vec<TaggedValue>, index: u32) -> SorobanEventRow {
        SorobanEventRow {
            contract_id: contract.to_string(),
            transaction_id: "tx".to_string(),
            ledger_sequence: 64_000_000,
            event_index: index,
            topics,
            data: TaggedValue::Vec(vec![]),
        }
    }

    fn addr(s: &str) -> TaggedValue {
        TaggedValue::Address(s.to_string())
    }

    #[test]
    fn unregistered_pool_events_are_counted_per_venue_one_per_trade() {
        // Task 0291: pool-shaped events from contracts the registry does not
        // hold. Each venue's shape is counted once per TRADE — a Phoenix swap is
        // a group of field rows, of which only `sell_token` counts.
        use phoenix_extractor::test_fixtures::{XLM_USDC_POOL, make_phoenix_xyk_events};

        const AQUA: &str = "CDQ4OYM3RPLEWNZFVAJQGEYLSDMPHEZYMHVOQBKI767UWV5XV5ISAJE2";
        const PAIR: &str = "CAZ4Z273BBAAFL5NYNQJKEMZDQBRCPKAS4GOXDUFXPSE56M4ONBJUOVD";
        let trade = |i| {
            event(
                AQUA,
                vec![
                    TaggedValue::Symbol("trade".into()),
                    addr("CTOKENA"),
                    addr("CTOKENB"),
                    addr("GTRADER"),
                ],
                i,
            )
        };
        let pair_swap = event(
            PAIR,
            vec![
                TaggedValue::String("SoroswapPair".into()),
                TaggedValue::Symbol("swap".into()),
            ],
            0,
        );

        // Task 0300: a Comet pool swap, beside a liquidity event of the same
        // pool that must not count.
        const COMET: &str = "CAS3FL6TLZKDGGSISDBWGGPXT3NRR4DYTZD7YOD3HMYO6LTJUVGRVEAM";
        let comet_swap = event(
            COMET,
            vec![
                TaggedValue::Symbol("POOL".into()),
                TaggedValue::Symbol("swap".into()),
            ],
            0,
        );
        let comet_deposit = event(
            COMET,
            vec![
                TaggedValue::Symbol("POOL".into()),
                TaggedValue::Symbol("deposit".into()),
            ],
            1,
        );

        let mut groups: HashMap<String, Vec<SorobanEventRow>> = HashMap::new();
        groups.insert(AQUA.to_string(), vec![trade(0), trade(1)]);
        groups.insert(PAIR.to_string(), vec![pair_swap]);
        groups.insert(COMET.to_string(), vec![comet_swap, comet_deposit]);
        groups.insert(
            XLM_USDC_POOL.to_string(),
            make_phoenix_xyk_events(XLM_USDC_POOL, 0),
        );

        let mut assets = AssetRegistry::from_existing(vec![]);
        let mut out = LedgerSoroban::default();
        classify_amm_groups(groups, 0, &Registries::new(), &mut assets, 1, 1, &mut out);

        let mut counted = out.unregistered_pool_events.clone();
        counted.sort();
        assert_eq!(
            counted,
            vec![
                ("aquarius", 2),
                ("comet", 1),
                ("phoenix", 1),
                ("soroswap", 1)
            ]
        );
        let mut contracts = out.unregistered_pool_contracts.clone();
        contracts.sort();
        let mut expected = vec![AQUA, COMET, PAIR, XLM_USDC_POOL];
        expected.sort();
        assert_eq!(contracts, expected);
        assert!(out.amm_ticks.is_empty());
    }

    #[test]
    fn routers_and_unindexed_venues_are_not_counted_as_unregistered_pools() {
        // Shapes that are NOT a pool we index. Counting them would keep the
        // task-0291 alarm permanently red.
        let aquarius_router = event(
            "CROUTER",
            vec![
                TaggedValue::Symbol("swap".into()),
                TaggedValue::Vec(vec![addr("CTOKENA"), addr("CTOKENB")]),
                addr("GTRADER"),
            ],
            0,
        );
        let soroswap_router = event(
            "CSOROSWAPROUTER",
            vec![
                TaggedValue::String("SoroswapRouter".into()),
                TaggedValue::Symbol("swap".into()),
            ],
            0,
        );
        // ⚠️ A SushiSwap V3 ROUTER (task 0290): the SAME bare `swap` topic its
        // pools use, told apart only by the data — routers carry
        // `amount_in`/`amount_out`, pools carry `amount0`/`amount1`. Counting
        // this would double-count every routed swap alongside the pool swap it
        // wraps, which is the hazard task 0285 flagged.
        let sushiswap_router = SorobanEventRow {
            data: TaggedValue::Map(vec![
                (
                    TaggedValue::Symbol("amount_in".into()),
                    TaggedValue::I128(2_539_492_571),
                ),
                (
                    TaggedValue::Symbol("amount_out".into()),
                    TaggedValue::I128(13_410_007_617),
                ),
            ]),
            ..event(
                "CAUF4DFYSX52L2KJ4J7OFW3WDQMEUDVXNB7PG5VIC4VVOA3BCLWXDO2E",
                vec![TaggedValue::Symbol("swap".into())],
                0,
            )
        };
        // A bare `swap` carrying no amounts at all resolves to nothing either.
        let clmm = event("CCLMM", vec![TaggedValue::Symbol("swap".into())], 0);
        // A `trade` whose topics are not token addresses.
        let other_trade = event(
            "COTHER",
            vec![
                TaggedValue::Symbol("trade".into()),
                TaggedValue::Symbol("buy".into()),
            ],
            0,
        );
        // A Phoenix-looking row that names an address, not a field.
        let odd_swap = event(
            "CODD",
            vec![TaggedValue::String("swap".into()), addr("CSELL_TOKEN")],
            0,
        );

        // Task 0300: a Comet pool's liquidity event, and the newer Comet
        // wasm's three-symbol swap (out of scope — it must not alarm).
        let comet_deposit = event(
            "CCOMET",
            vec![
                TaggedValue::Symbol("POOL".into()),
                TaggedValue::Symbol("deposit".into()),
            ],
            0,
        );
        let newer_comet_swap = event(
            "CCOMETNEW",
            vec![
                TaggedValue::Symbol("swap_event".into()),
                TaggedValue::Symbol("POOL".into()),
                TaggedValue::Symbol("swap".into()),
            ],
            0,
        );

        // Task 0345: 3-topic `trade` rows from contracts that are not Aquarius
        // pools. A launchpad's is (`trade`, token, trader), from `CDJJA3CJ…`;
        // the CDEXKHTL order book's is (`trade`, selling, buying).
        let launchpad_trade = event(
            "CDJJA3CJRZHMKKW4XRRRIT7GVIL4C4AMS4E2OJ7ZHUL5IUYBAOX7H4XZ",
            vec![
                TaggedValue::Symbol("trade".into()),
                addr("CTOKEN"),
                addr("GTRADER"),
            ],
            0,
        );
        let order_book_trade = event(
            "CDEXKHTLZ24O7OIKNCUMA6I4KFINHOQQAHZ3RNYUH3THVKAFDLOGAXIS",
            vec![
                TaggedValue::Symbol("trade".into()),
                addr("CSELLING"),
                addr("CBUYING"),
            ],
            0,
        );

        for row in [
            aquarius_router,
            soroswap_router,
            sushiswap_router,
            clmm,
            other_trade,
            launchpad_trade,
            order_book_trade,
            odd_swap,
            comet_deposit,
            newer_comet_swap,
        ] {
            assert_eq!(unregistered_pool_venue(&row), None, "{:?}", row.topics);
        }
    }

    /// The counterpart of the row above: the SushiSwap V3 POOL shape, which
    /// shares the router's `[Symbol("swap")]` topic and is distinguished only
    /// by `amount0`/`amount1`, must be counted (task 0290).
    ///
    /// Payload is a real production event — pool
    /// `CCR2CH4GQVCZHG7CHFVMNANCK45CU5DVKXZIIITDZQAU3CEJZ7RQH2MQ` (XLM/USDC) at
    /// ledger 64,488,316.
    #[test]
    fn a_sushiswap_pool_swap_is_counted_but_its_router_twin_is_not() {
        let pool_swap = SorobanEventRow {
            data: TaggedValue::Map(vec![
                (
                    TaggedValue::Symbol("amount0".into()),
                    TaggedValue::I128(-10_002_738_052),
                ),
                (
                    TaggedValue::Symbol("amount1".into()),
                    TaggedValue::I128(1_886_660_000),
                ),
                (
                    TaggedValue::Symbol("liquidity".into()),
                    TaggedValue::I128(22_083_689_118_901),
                ),
            ]),
            ..event(
                "CCR2CH4GQVCZHG7CHFVMNANCK45CU5DVKXZIIITDZQAU3CEJZ7RQH2MQ",
                vec![TaggedValue::Symbol("swap".into())],
                0,
            )
        };
        assert_eq!(
            unregistered_pool_venue(&pool_swap),
            Some(Venue::Sushiswap),
            "a pool swap carrying amount0/amount1 must be counted"
        );

        // Same topic, router data — must stay uncounted.
        let router_swap = SorobanEventRow {
            data: TaggedValue::Map(vec![
                (
                    TaggedValue::Symbol("amount_in".into()),
                    TaggedValue::I128(2_539_492_571),
                ),
                (
                    TaggedValue::Symbol("amount_out".into()),
                    TaggedValue::I128(13_410_007_617),
                ),
            ]),
            ..event(
                "CDMIM23WOUL5CZBKX3GOA3V5R5AMVIMTCP52KCDQORWELAPLJ27WZCHL",
                vec![TaggedValue::Symbol("swap".into())],
                0,
            )
        };
        assert_eq!(
            unregistered_pool_venue(&router_swap),
            None,
            "the router shares the topic and must NOT be counted"
        );
    }

    #[test]
    fn a_registered_pool_is_not_counted_as_unregistered() {
        use phoenix_extractor::test_fixtures::{
            XLM_USDC_POOL, common_xyk_wasm_hash, make_phoenix_xyk_events,
        };
        let mut reg = Registries::new();
        reg.venue.insert(XLM_USDC_POOL.to_string(), Venue::Phoenix);
        reg.phoenix
            .register_with_wasm(XLM_USDC_POOL.to_string(), 0, common_xyk_wasm_hash());
        let mut groups: HashMap<String, Vec<SorobanEventRow>> = HashMap::new();
        groups.insert(
            XLM_USDC_POOL.to_string(),
            make_phoenix_xyk_events(XLM_USDC_POOL, 0),
        );
        let mut assets = AssetRegistry::from_existing(vec![]);
        let mut out = LedgerSoroban::default();
        classify_amm_groups(groups, 0, &reg, &mut assets, 1, 1, &mut out);
        assert!(out.unregistered_pool_events.is_empty());
        assert_eq!(out.amm_ticks.len(), 1);
    }

    #[test]
    fn venue_known_but_unresolvable_soroswap_pool_is_recorded_not_silent() {
        // Task 0096: a Soroswap pool present in `reg.venue` but ABSENT from
        // `reg.soroswap` (its pair tokens were not seeded before this run) makes
        // `dispatch` return `Ok(vec![])` — no trade, no error. Because the pool
        // IS venue-known it never reaches the unknown-contract branch, so before
        // this fix it produced NEITHER a candle NOR an `unresolved_pools` row:
        // the swap volume vanished silently. It must now be recorded so the gap
        // is visible. This is exactly the prod Soroswap gap (registry seeded
        // 2026-07-14, after the Soroban backfill run).
        const SEQ: u32 = 50_600_000;
        const CLOSED_AT: i64 = 1_700_000_000;
        const SOROSWAP_POOL: &str = "CCR2CH4GQVCZHG7CHFVMNANCK45CU5DVKXZIIITDZQAU3CEJZ7RQH2MQ";

        let pool_swap = SorobanEventRow {
            contract_id: SOROSWAP_POOL.to_string(),
            transaction_id: "tx-soroswap".to_string(),
            ledger_sequence: SEQ as u64,
            event_index: 4,
            // Single `swap` topic (no address Vec) — a genuine pool swap, not the
            // Aquarius router summary. Data shape is irrelevant here: `dispatch`
            // returns Ok(vec![]) at the `reg.soroswap` miss, before any decode.
            topics: vec![TaggedValue::Symbol("swap".to_string())],
            data: TaggedValue::Vec(vec![]),
        };

        let mut groups: HashMap<String, Vec<SorobanEventRow>> = HashMap::new();
        groups.insert(SOROSWAP_POOL.to_string(), vec![pool_swap]);

        // Venue-known as Soroswap, but the pair is NOT in `reg.soroswap`.
        let mut reg = Registries::new();
        reg.venue.insert(SOROSWAP_POOL.to_string(), Venue::Soroswap);

        let mut assets = AssetRegistry::from_existing(vec![]);
        let mut out = LedgerSoroban::default();
        classify_amm_groups(groups, 0, &reg, &mut assets, SEQ, CLOSED_AT, &mut out);

        assert!(
            out.amm_ticks.is_empty(),
            "an unresolvable soroswap pool must not price"
        );
        assert_eq!(
            out.unresolved.len(),
            1,
            "a venue-known but unresolvable soroswap swap must be recorded, not dropped"
        );
        assert_eq!(out.unresolved[0].contract_id, SOROSWAP_POOL);
        assert_eq!(out.unresolved[0].swap_count, 1);
    }

    #[test]
    fn soroswap_pair_swap_prices_through_classify() {
        // End-to-end at the classify seam — the layer where the prod "0 soroswap
        // candles" originated (task 0096). A real SoroswapPair-shaped swap
        // (`topics=[String("SoroswapPair"), Symbol("swap")]`, action in topic[1])
        // for a venue-known + `reg.soroswap`-seeded pool must now dispatch through
        // the fixed extractor and produce an `amm_tick` tagged `soroswap`.
        const SEQ: u32 = 50_704_650;
        const CLOSED_AT: i64 = 1_700_000_000;
        const POOL: &str = "CDBBBNMCWRMWEIFHUD5BXBCRTW6QM33ZEXIOBGKKQNDSH3WEF7WVBGMI";
        const T0: &str = "CAS3J7GYLGXMF6TDJBBYYSE3HQ6BBSMLNUQ34T6TZMYMW2EVH34XOWMA";
        const T1: &str = "CAUIKL3IYGMERDRUN6YSCLWVAKIFG5Q4YJHUKM4S4NJZQIA3BAS6OJPK";

        let swap = SorobanEventRow {
            contract_id: POOL.to_string(),
            transaction_id: "tx".to_string(),
            ledger_sequence: SEQ as u64,
            event_index: 5,
            topics: vec![
                TaggedValue::String("SoroswapPair".to_string()),
                TaggedValue::Symbol("swap".to_string()),
            ],
            data: TaggedValue::Map(vec![
                (
                    TaggedValue::Symbol("amount_0_in".into()),
                    TaggedValue::I128(1_000_000),
                ),
                (
                    TaggedValue::Symbol("amount_0_out".into()),
                    TaggedValue::I128(0),
                ),
                (
                    TaggedValue::Symbol("amount_1_in".into()),
                    TaggedValue::I128(0),
                ),
                (
                    TaggedValue::Symbol("amount_1_out".into()),
                    TaggedValue::I128(914_145),
                ),
            ]),
        };

        let mut groups: HashMap<String, Vec<SorobanEventRow>> = HashMap::new();
        groups.insert(POOL.to_string(), vec![swap]);

        let mut reg = Registries::new();
        reg.venue.insert(POOL.to_string(), Venue::Soroswap);
        reg.soroswap
            .register(POOL.to_string(), T0.to_string(), T1.to_string());

        let mut assets = AssetRegistry::from_existing(vec![]);
        assets.set_decimals(T1.to_string(), 7);
        let mut out = LedgerSoroban::default();
        classify_amm_groups(groups, 0, &reg, &mut assets, SEQ, CLOSED_AT, &mut out);

        assert_eq!(
            out.amm_ticks.len(),
            1,
            "a SoroswapPair-shaped swap must now price (was 0 before the fix)"
        );
        assert_eq!(out.amm_ticks[0].0, "soroswap", "tick tagged soroswap");
        assert!(
            out.unresolved.is_empty(),
            "a priced pool is not recorded as unresolved"
        );
    }

    #[test]
    fn resolvable_soroswap_pool_with_no_priced_tick_is_not_recorded() {
        // Task 0096 (review follow-up): the silent-drop fix must fire ONLY for a
        // pair-resolution miss, never for any zero-tick outcome. A Soroswap pool
        // that IS in `reg.soroswap` but emits a zero-amount swap resolves fine —
        // `amm_trade_to_tick` returns None (zero volume). It must NOT be recorded
        // as an unresolved gap: that would be a false positive on a healthy pool
        // and grow the run's in-memory `unresolved` list unboundedly.
        const SEQ: u32 = 50_600_000;
        const CLOSED_AT: i64 = 1_700_000_000;
        const POOL: &str = "CCR2CH4GQVCZHG7CHFVMNANCK45CU5DVKXZIIITDZQAU3CEJZ7RQH2MQ";
        const TOKEN0: &str = "CAS3J7GYLGXMF6TDJBBYYSE3HQ6BBSMLNUQ34T6TZMYMW2EVH34XOWMA";
        const TOKEN1: &str = "CAUIKL3IYGMERDRUN6YSCLWVAKIFG5Q4YJHUKM4S4NJZQIA3BAS6OJPK";

        // A uniswap-v2-shaped swap with all-zero amounts → decodes to a trade
        // with amount_in == amount_out == 0 → `amm_trade_to_tick` returns None.
        let zero_swap = SorobanEventRow {
            contract_id: POOL.to_string(),
            transaction_id: "tx-zero".to_string(),
            ledger_sequence: SEQ as u64,
            event_index: 4,
            topics: vec![TaggedValue::Symbol("swap".to_string())],
            data: TaggedValue::Map(vec![
                (
                    TaggedValue::Symbol("amount_0_in".to_string()),
                    TaggedValue::I128(0),
                ),
                (
                    TaggedValue::Symbol("amount_1_in".to_string()),
                    TaggedValue::I128(0),
                ),
                (
                    TaggedValue::Symbol("amount_0_out".to_string()),
                    TaggedValue::I128(0),
                ),
                (
                    TaggedValue::Symbol("amount_1_out".to_string()),
                    TaggedValue::I128(0),
                ),
            ]),
        };

        let mut groups: HashMap<String, Vec<SorobanEventRow>> = HashMap::new();
        groups.insert(POOL.to_string(), vec![zero_swap]);

        // Venue-known AND resolvable — the pair IS present in `reg.soroswap`.
        let mut reg = Registries::new();
        reg.venue.insert(POOL.to_string(), Venue::Soroswap);
        reg.soroswap
            .register(POOL.to_string(), TOKEN0.to_string(), TOKEN1.to_string());

        let mut assets = AssetRegistry::from_existing(vec![]);
        let mut out = LedgerSoroban::default();
        classify_amm_groups(groups, 0, &reg, &mut assets, SEQ, CLOSED_AT, &mut out);

        assert!(
            out.amm_ticks.is_empty(),
            "a zero-amount swap produces no tick"
        );
        assert!(
            out.unresolved.is_empty(),
            "a resolvable pool with a zero-amount swap must NOT be recorded as unresolved"
        );
    }

    #[test]
    fn router_swap_is_not_flagged_but_genuine_pool_swap_still_is() {
        // Task 0087: the Aquarius router's `swap` summary (address `Vec` at
        // topic[1]) is a deliberately-ignored wrapper over the pool `trade`. It
        // reaches the unknown-contract branch (routers are never registered) but
        // must NOT be recorded as an unresolved-pool gap — else it fatal-trips
        // the guard on a clean backfill. A genuine unknown-pool `swap` (no Vec
        // topic) must still be flagged, keeping the safety net intact. Neither
        // may produce a candle (the router event must not double-count).
        const SEQ: u32 = 50_639_018;
        const CLOSED_AT: i64 = 1_700_000_000;
        const ROUTER: &str = "CBQDHNBFBZYE4MKPWBSJOPIYLW4SFSXAXUTSXJN76GNKYVYPCKWC6QUK";
        const UNKNOWN_POOL: &str = "CCR2CH4GQVCZHG7CHFVMNANCK45CU5DVKXZIIITDZQAU3CEJZ7RQH2MQ";
        const TOKEN_A: &str = "CAS3J7GYLGXMF6TDJBBYYSE3HQ6BBSMLNUQ34T6TZMYMW2EVH34XOWMA";
        const TOKEN_B: &str = "CAUIKL3IYGMERDRUN6YSCLWVAKIFG5Q4YJHUKM4S4NJZQIA3BAS6OJPK";

        let router_swap = SorobanEventRow {
            contract_id: ROUTER.to_string(),
            transaction_id: "tx-router".to_string(),
            ledger_sequence: SEQ as u64,
            event_index: 3,
            // [ Symbol("swap"), Vec([Address, Address]), Address(swapper) ]
            topics: vec![
                TaggedValue::Symbol("swap".to_string()),
                TaggedValue::Vec(vec![
                    TaggedValue::Address(TOKEN_A.to_string()),
                    TaggedValue::Address(TOKEN_B.to_string()),
                ]),
                TaggedValue::Address(
                    "GBCC4DK4KJQTQ6CZVNOZTZYDHMFKZMRSXLE2JN3NWBBGEAUKZHUTDDXA".to_string(),
                ),
            ],
            data: TaggedValue::Vec(vec![]),
        };
        // Genuine unknown-pool swap: single `swap` topic, no address Vec.
        let pool_swap = SorobanEventRow {
            contract_id: UNKNOWN_POOL.to_string(),
            transaction_id: "tx-pool".to_string(),
            ledger_sequence: SEQ as u64,
            event_index: 4,
            topics: vec![TaggedValue::Symbol("swap".to_string())],
            data: TaggedValue::Vec(vec![]),
        };

        let mut groups: HashMap<String, Vec<SorobanEventRow>> = HashMap::new();
        groups.insert(ROUTER.to_string(), vec![router_swap]);
        groups.insert(UNKNOWN_POOL.to_string(), vec![pool_swap]);

        let reg = Registries::new(); // neither contract registered
        let mut assets = AssetRegistry::from_existing(vec![]);
        let mut out = LedgerSoroban::default();
        classify_amm_groups(groups, 0, &reg, &mut assets, SEQ, CLOSED_AT, &mut out);

        // Router swap must NOT double-count and must NOT be flagged.
        assert!(out.amm_ticks.is_empty(), "router swap must not price");
        assert_eq!(
            out.unresolved.len(),
            1,
            "only the genuine unknown-pool swap is flagged"
        );
        assert_eq!(
            out.unresolved[0].contract_id, UNKNOWN_POOL,
            "the flagged gap is the real unknown pool, not the router"
        );
    }

    #[test]
    fn phoenix_factory_action_symbols_resolve_by_position() {
        // Phoenix: [Symbol("create"), Symbol("liquidity_pool")].
        let topics = json!([
            {"type":"sym","value":"create"},
            {"type":"sym","value":"liquidity_pool"}
        ]);
        assert_eq!(signature(&topics), Some("create"));
        assert_eq!(topic_symbol(&topics, 1), Some("liquidity_pool"));
    }

    #[test]
    fn seam_reprices_soroswap_swap_from_typed_json_end_to_end() {
        // Task 0097: the CH-to-CH repricer seam must produce a candle tick that is
        // byte-identical to the live decode path. This drives a SoroswapPair-shaped
        // swap in the **typed-JSON** shape BE persists in `soroban_events`
        // (`topics_xdr`/`data_xdr`) straight through `process_soroban_event_rows`,
        // proving the JSON → `TaggedValue` → `classify_amm_groups` → `dispatch` →
        // `amm_trade_to_tick` chain is wired with zero reimplementation. Mirrors
        // `soroswap_pair_swap_prices_through_classify` but from raw event rows.
        const SEQ: u32 = 50_704_650;
        const CLOSED_AT: i64 = 1_700_000_000;
        const POOL: &str = "CDBBBNMCWRMWEIFHUD5BXBCRTW6QM33ZEXIOBGKKQNDSH3WEF7WVBGMI";
        const T0: &str = "CAS3J7GYLGXMF6TDJBBYYSE3HQ6BBSMLNUQ34T6TZMYMW2EVH34XOWMA";
        const T1: &str = "CAUIKL3IYGMERDRUN6YSCLWVAKIFG5Q4YJHUKM4S4NJZQIA3BAS6OJPK";

        let swap = RawSorobanEvent {
            contract_id: POOL.to_string(),
            transaction_id: "tx".to_string(),
            transaction_index: 0,
            ledger_sequence: SEQ,
            event_index: 5,
            topics: json!([
                {"type":"string","value":"SoroswapPair"},
                {"type":"sym","value":"swap"}
            ]),
            data: json!({"type":"map","value":[
                {"key":{"type":"sym","value":"amount_0_in"},"value":{"type":"i128","value":"1000000"}},
                {"key":{"type":"sym","value":"amount_0_out"},"value":{"type":"i128","value":"0"}},
                {"key":{"type":"sym","value":"amount_1_in"},"value":{"type":"i128","value":"0"}},
                {"key":{"type":"sym","value":"amount_1_out"},"value":{"type":"i128","value":"914145"}}
            ]}),
        };

        // Venue-known + pair seeded (same preload the live/backfill startup does).
        let mut reg = Registries::new();
        reg.venue.insert(POOL.to_string(), Venue::Soroswap);
        reg.soroswap
            .register(POOL.to_string(), T0.to_string(), T1.to_string());

        let mut assets = AssetRegistry::from_existing(vec![]);
        assets.set_decimals(T1.to_string(), 7);
        let mut out = LedgerSoroban::default();
        process_soroban_event_rows(SEQ, CLOSED_AT, &[swap], &mut reg, &mut assets, &mut out);

        assert_eq!(
            out.amm_ticks.len(),
            1,
            "the seam must price a SoroswapPair swap from typed-JSON rows"
        );
        assert_eq!(out.amm_ticks[0].0, "soroswap", "tick tagged soroswap");
        assert!(out.unresolved.is_empty(), "a priced pool is not unresolved");
    }

    /// Task 0290, acceptance criterion "its routers stay unindexed". A routed
    /// SushiSwap trade emits TWO `[Symbol("swap")]` events in one transaction:
    /// the pool's, and the router's summary of the same trade. Only the pool's
    /// may become a tick, or every routed trade is counted twice.
    ///
    /// Real production transaction, ledger 64,481,111: pool `CCR2CH4G…H2MQ`
    /// (XLM/USDC) at event 4, router `CDMIM23W…ZCHL` at event 5 carrying the
    /// same amounts as `amount_in`/`amount_out`.
    #[test]
    fn a_routed_sushiswap_trade_prices_once_from_the_pool_not_the_router() {
        const SEQ: u32 = 64_481_111;
        const CLOSED_AT: i64 = 1_700_000_000;
        const POOL: &str = "CCR2CH4GQVCZHG7CHFVMNANCK45CU5DVKXZIIITDZQAU3CEJZ7RQH2MQ";
        const ROUTER: &str = "CDMIM23WOUL5CZBKX3GOA3V5R5AMVIMTCP52KCDQORWELAPLJ27WZCHL";
        const XLM: &str = "CAS3J7GYLGXMF6TDJBBYYSE3HQ6BBSMLNUQ34T6TZMYMW2EVH34XOWMA";
        const USDC: &str = "CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75";

        let event = |contract_id: &str, event_index: u32, data: Value| RawSorobanEvent {
            contract_id: contract_id.to_string(),
            transaction_id: "4737599797939127393".to_string(),
            transaction_index: 0,
            ledger_sequence: SEQ,
            event_index,
            topics: json!([{"type":"sym","value":"swap"}]),
            data,
        };
        let pool_swap = event(
            POOL,
            4,
            json!({"type":"map","value":[
                {"key":{"type":"sym","value":"amount0"},"value":{"type":"i128","value":"10951822930"}},
                {"key":{"type":"sym","value":"amount1"},"value":{"type":"i128","value":"-2000561352"}},
                {"key":{"type":"sym","value":"liquidity"},"value":{"type":"u128","value":"22083689118901"}},
                {"key":{"type":"sym","value":"recipient"},"value":{"type":"address","value":"GCBYPF2OVPSZ7NJSXIOINCBMOSMY7I6KOWHPZV36OH4OH5R2A63DKUKY"}},
                {"key":{"type":"sym","value":"sender"},"value":{"type":"address","value":"GCBYPF2OVPSZ7NJSXIOINCBMOSMY7I6KOWHPZV36OH4OH5R2A63DKUKY"}},
                {"key":{"type":"sym","value":"sqrt_price_x96"},"value":{"type":"u256","value":"00000000000000000000000000000000000000006d911cd1319d4706470e4080"}},
                {"key":{"type":"sym","value":"tick"},"value":{"type":"i32","value":-16974}}
            ]}),
        );
        let router_swap = event(
            ROUTER,
            5,
            json!({"type":"map","value":[
                {"key":{"type":"sym","value":"amount_in"},"value":{"type":"i128","value":"10951822930"}},
                {"key":{"type":"sym","value":"amount_out"},"value":{"type":"i128","value":"2000561352"}},
                {"key":{"type":"sym","value":"recipient"},"value":{"type":"address","value":"GCBYPF2OVPSZ7NJSXIOINCBMOSMY7I6KOWHPZV36OH4OH5R2A63DKUKY"}}
            ]}),
        );

        let registry = || {
            let mut reg = Registries::new();
            reg.venue.insert(POOL.to_string(), Venue::Sushiswap);
            reg.sushiswap
                .register(POOL.to_string(), XLM.to_string(), USDC.to_string());
            reg
        };

        // As in production: the pool is registered, the router is not.
        let mut reg = registry();
        let mut assets = AssetRegistry::from_existing(vec![]);
        let mut out = LedgerSoroban::default();
        process_soroban_event_rows(
            SEQ,
            CLOSED_AT,
            &[pool_swap.clone(), router_swap.clone()],
            &mut reg,
            &mut assets,
            &mut out,
        );
        assert_eq!(out.amm_ticks.len(), 1, "one routed trade, one tick");
        assert_eq!(out.amm_ticks[0].0, "sushiswap");
        assert!(
            !reg.venue.contains_key(ROUTER),
            "nothing in a routed trade may register the router"
        );
        assert_eq!(
            out.unregistered_pool_events,
            Vec::<(&str, u32)>::new(),
            "the router's swap is not a missing pool"
        );

        // Second line of defence: even a router wrongly registered as a
        // SushiSwap pool prices nothing, because its summary has no
        // amount0/amount1 to decode.
        let mut reg = registry();
        reg.venue.insert(ROUTER.to_string(), Venue::Sushiswap);
        reg.sushiswap
            .register(ROUTER.to_string(), XLM.to_string(), USDC.to_string());
        let mut out = LedgerSoroban::default();
        process_soroban_event_rows(
            SEQ,
            CLOSED_AT,
            &[pool_swap, router_swap],
            &mut reg,
            &mut assets,
            &mut out,
        );
        assert_eq!(
            out.amm_ticks.len(),
            1,
            "a registered router must still add no tick"
        );
    }

    #[test]
    fn seam_learns_factory_and_skips_oracle_across_transactions() {
        // The seam's own responsibilities beyond classify: (1) group by
        // transaction_id, (2) run `learn_factory` so a `new_pair` factory event in
        // the window registers the pool, and (3) skip oracle (`REFLECTOR`) events
        // rather than treat them as AMM pool events. Two events in two different
        // txs — an oracle update and a Soroswap factory create — must leave the
        // pair registered and produce neither a tick nor an unresolved record.
        const SEQ: u32 = 50_688_800;
        const CLOSED_AT: i64 = 1_700_000_000;
        const PAIR: &str = "CDBBBNMCWRMWEIFHUD5BXBCRTW6QM33ZEXIOBGKKQNDSH3WEF7WVBGMI";
        const T0: &str = "CAS3J7GYLGXMF6TDJBBYYSE3HQ6BBSMLNUQ34T6TZMYMW2EVH34XOWMA";
        const T1: &str = "CAUIKL3IYGMERDRUN6YSCLWVAKIFG5Q4YJHUKM4S4NJZQIA3BAS6OJPK";

        let oracle = RawSorobanEvent {
            contract_id: "CBKGPWGKSKZF52CFHMTRR23TBWTPMRDIYZ4O2P5VS65BMHYH4DXMCJZC".to_string(),
            transaction_id: "tx-oracle".to_string(),
            transaction_index: 0,
            ledger_sequence: SEQ,
            event_index: 0,
            topics: json!([
                {"type":"sym","value":"REFLECTOR"},
                {"type":"sym","value":"update"}
            ]),
            data: json!({"type":"map","value":[]}),
        };
        let factory = RawSorobanEvent {
            contract_id: "CBQDHNBFBZYE4MKPWBSJOPIYLW4SFSXAXUTSXJN76GNKYVYPCKWC6QUK".to_string(),
            transaction_id: "tx-factory".to_string(),
            transaction_index: 0,
            ledger_sequence: SEQ,
            event_index: 1,
            topics: json!([
                {"type":"string","value":"SoroswapFactory"},
                {"type":"sym","value":"new_pair"}
            ]),
            data: json!({"type":"map","value":[
                {"key":{"type":"sym","value":"token_0"},"value":{"type":"address","value":T0}},
                {"key":{"type":"sym","value":"token_1"},"value":{"type":"address","value":T1}},
                {"key":{"type":"sym","value":"pair"},"value":{"type":"address","value":PAIR}}
            ]}),
        };

        let mut reg = Registries::new();
        let mut assets = AssetRegistry::from_existing(vec![]);
        let mut out = LedgerSoroban::default();
        process_soroban_event_rows(
            SEQ,
            CLOSED_AT,
            &[oracle, factory],
            &mut reg,
            &mut assets,
            &mut out,
        );

        assert!(
            reg.soroswap.contains(PAIR),
            "the seam must learn the Soroswap pair from the factory event"
        );
        assert!(
            matches!(reg.venue.get(PAIR), Some(Venue::Soroswap)),
            "the pair must be venue-tagged Soroswap"
        );
        assert!(
            out.amm_ticks.is_empty() && out.unresolved.is_empty(),
            "an oracle + factory batch produces no AMM tick and no unresolved gap"
        );
    }

    /// Task 0286, VERIFY-0286-local discrepancy 4 — an AMM swap of two huge
    /// legs clears the rounding bound and can still quote a price under the
    /// candle's `Decimal(38, 14)` resolution, which stores as 0. The AMM path
    /// applies the same rule as the classic one: no printable price, no price
    /// forming — and the volumes are kept, because the swap happened.
    #[test]
    fn an_amm_price_under_the_column_resolution_forms_no_price() {
        const POOL: &str = "CDBBBNMCWRMWEIFHUD5BXBCRTW6QM33ZEXIOBGKKQNDSH3WEF7WVBGMI";
        const T0: &str = "CAS3J7GYLGXMF6TDJBBYYSE3HQ6BBSMLNUQ34T6TZMYMW2EVH34XOWMA";
        const T1: &str = "CAUIKL3IYGMERDRUN6YSCLWVAKIFG5Q4YJHUKM4S4NJZQIA3BAS6OJPK";
        // 1 622 units in for 3.34e17 out — the pair canonicalises inverted, so
        // this is the 2026-04-02 row's shape at AMM scale: a quotient of
        // ~4.86e-15 in the candle's own orientation.
        const AMOUNT_IN: i128 = 1_622;
        const AMOUNT_OUT: i128 = 333_878_401_106_300_000;

        assert!(
            price_forming_i128(AMOUNT_IN, AMOUNT_OUT),
            "the bound passes both legs — the fixture proves nothing otherwise"
        );

        let mut assets = AssetRegistry::from_existing(vec![]);
        // Pinned at 7 so the fixture keeps the scale it was written for.
        assets.set_decimals(T1.to_string(), 7);
        let tick = amm_trade_to_tick(
            &extractors_core::TradeRow {
                venue: Venue::Soroswap,
                contract_id: POOL.to_string(),
                transaction_id: "tx".to_string(),
                ledger_sequence: 100,
                first_event_index: 0,
                token_in: T0.to_string(),
                token_out: T1.to_string(),
                amount_in: AMOUNT_IN,
                amount_out: AMOUNT_OUT,
                fee: None,
                trader: None,
            },
            0,
            1_700_000_000,
            &mut assets,
            &mut Vec::new(),
        )
        .expect("the swap still produces a tick");
        // T0 is XLM's SAC: the tick carries the collapsed identity (D6).
        assert_eq!(
            (&tick.base, &tick.quote),
            (
                &AssetIdentity::Contract(T1.to_string()),
                &AssetIdentity::Native
            )
        );

        assert!(
            !crate::price::price_survives_column_scale(tick.price),
            "the fixture's quotient really is below 1e-14"
        );
        assert!(
            !tick.price_forming,
            "a price that stores as 0 cannot price a candle"
        );
        assert!(
            tick.volume_base > Decimal::ZERO && tick.volume_quote > Decimal::ZERO,
            "the swap keeps its volumes"
        );
    }

    /// Review WR-03: the AMM arm draws the same line as the classic one. A
    /// quotient AT `1e-12` forms a price; one just below it does not. Both
    /// fixtures clear the rounding bound on the raw amounts by orders of
    /// magnitude, so the floor is what decides.
    #[test]
    fn the_amm_arm_draws_the_line_at_the_precision_floor() {
        const POOL: &str = "CDBBBNMCWRMWEIFHUD5BXBCRTW6QM33ZEXIOBGKKQNDSH3WEF7WVBGMI";
        const T0: &str = "CAS3J7GYLGXMF6TDJBBYYSE3HQ6BBSMLNUQ34T6TZMYMW2EVH34XOWMA";
        const T1: &str = "CAUIKL3IYGMERDRUN6YSCLWVAKIFG5Q4YJHUKM4S4NJZQIA3BAS6OJPK";
        // This pair canonicalises INVERTED, so the candle's price is
        // amount_in / amount_out (see the fixture above).
        const AMOUNT_OUT: i128 = 2_000_000_000_000_000;

        fn trade(amount_in: i128, amount_out: i128) -> extractors_core::TradeRow {
            extractors_core::TradeRow {
                venue: Venue::Soroswap,
                contract_id: POOL.to_string(),
                transaction_id: "tx".to_string(),
                ledger_sequence: 100,
                first_event_index: 0,
                token_in: T0.to_string(),
                token_out: T1.to_string(),
                amount_in,
                amount_out,
                fee: None,
                trader: None,
            }
        }

        let mut assets = AssetRegistry::from_existing(vec![]);
        // Pinned at 7 so the fixture keeps the scale it was written for.
        assets.set_decimals(T1.to_string(), 7);

        assert!(price_forming_i128(2_000, AMOUNT_OUT));
        let at_floor = amm_trade_to_tick(
            &trade(2_000, AMOUNT_OUT),
            0,
            1_700_000_000,
            &mut assets,
            &mut Vec::new(),
        )
        .expect("the swap prices");
        assert_eq!(at_floor.price, Decimal::new(1, 12), "the fixture is 1e-12");
        assert!(at_floor.price_forming, "the floor itself is a price");

        assert!(price_forming_i128(1_980, AMOUNT_OUT));
        let under = amm_trade_to_tick(
            &trade(1_980, AMOUNT_OUT),
            0,
            1_700_000_000,
            &mut assets,
            &mut Vec::new(),
        )
        .expect("the swap still produces a tick");
        assert_eq!(under.price, Decimal::new(99, 14), "the fixture is 9.9e-13");
        assert!(
            !under.price_forming,
            "under the floor a stored price is quantisation noise, not a swap price"
        );
        assert!(
            under.volume_base > Decimal::ZERO && under.volume_quote > Decimal::ZERO,
            "the swap keeps its volumes"
        );
    }

    /// Task 0286 / ADR 0287 §1 — an AMM fill is classified on the RAW i128
    /// amounts the swap event carries, in each token's own decimals, BEFORE
    /// scaling turns them into `Decimal`s. Once scaled they are
    /// fractions and every fill looks equally precise, so the bound has to be
    /// evaluated on the way in or not at all.
    #[test]
    fn amm_ticks_are_classified_on_the_raw_amounts_before_scaling() {
        const POOL: &str = "CDBBBNMCWRMWEIFHUD5BXBCRTW6QM33ZEXIOBGKKQNDSH3WEF7WVBGMI";
        const T0: &str = "CAS3J7GYLGXMF6TDJBBYYSE3HQ6BBSMLNUQ34T6TZMYMW2EVH34XOWMA";
        const T1: &str = "CAUIKL3IYGMERDRUN6YSCLWVAKIFG5Q4YJHUKM4S4NJZQIA3BAS6OJPK";
        const CLOSED_AT: i64 = 1_700_000_000;

        fn trade(amount_in: i128, amount_out: i128) -> extractors_core::TradeRow {
            extractors_core::TradeRow {
                venue: Venue::Soroswap,
                contract_id: POOL.to_string(),
                transaction_id: "tx".to_string(),
                ledger_sequence: 100,
                // 0x1_0005: the low sixteen bits are the operation index the
                // tick keeps; the high bits are masked off.
                first_event_index: 0x1_0005,
                token_in: T0.to_string(),
                token_out: T1.to_string(),
                amount_in,
                amount_out,
                fee: None,
                trader: None,
            }
        }

        let mut assets = AssetRegistry::from_existing(vec![]);
        // Pinned at 7 so the fixture keeps the scale it was written for.
        assets.set_decimals(T1.to_string(), 7);

        let ordinary = amm_trade_to_tick(
            &trade(1_000_000, 914_145),
            4,
            CLOSED_AT,
            &mut assets,
            &mut Vec::new(),
        )
        .expect("an ordinary swap prices");
        assert!(
            ordinary.price_forming,
            "a million units against ~914k clears the bound by orders of magnitude"
        );

        let dust = amm_trade_to_tick(&trade(34, 5), 4, CLOSED_AT, &mut assets, &mut Vec::new())
            .expect("a dust swap still produces a tick");
        assert!(
            !dust.price_forming,
            "34 units against 5 prints the exact fraction 5/34 and must not price"
        );
        assert_eq!(
            dust.volume_base + dust.volume_quote,
            Decimal::try_from_i128_with_scale(39, 7).unwrap(),
            "the dust fill keeps its volumes: it is a real trade"
        );

        // The apply order is a PARAMETER — `TradeRow` has no such field, and
        // adding one would change a type shared with the extractor crates.
        assert_eq!(dust.transaction_index, 4);
        assert_eq!(
            dust.operation_index, 5,
            "operation_index stays the masked first_event_index"
        );
        assert_eq!(dust.claim_index, 0);
        assert_eq!(dust.lex_key(), (100, 4, 5, 0));
    }

    // ---- task 0286 WR-09: the apply order the seam reads off a group --------

    const SEAM_POOL: &str = "CDBBBNMCWRMWEIFHUD5BXBCRTW6QM33ZEXIOBGKKQNDSH3WEF7WVBGMI";
    const SEAM_T0: &str = "CAS3J7GYLGXMF6TDJBBYYSE3HQ6BBSMLNUQ34T6TZMYMW2EVH34XOWMA";
    const SEAM_T1: &str = "CAUIKL3IYGMERDRUN6YSCLWVAKIFG5Q4YJHUKM4S4NJZQIA3BAS6OJPK";
    const SEAM_SEQ: u32 = 50_688_800;
    const SEAM_CLOSED_AT: i64 = 1_700_000_000;

    /// A SoroswapPair swap in the typed-JSON shape BE persists.
    fn seam_swap(tx_id: &str, transaction_index: u16, event_index: u32) -> RawSorobanEvent {
        RawSorobanEvent {
            contract_id: SEAM_POOL.to_string(),
            transaction_id: tx_id.to_string(),
            transaction_index,
            ledger_sequence: SEAM_SEQ,
            event_index,
            topics: json!([
                {"type":"string","value":"SoroswapPair"},
                {"type":"sym","value":"swap"}
            ]),
            data: json!({"type":"map","value":[
                {"key":{"type":"sym","value":"amount_0_in"},"value":{"type":"i128","value":"1000000"}},
                {"key":{"type":"sym","value":"amount_0_out"},"value":{"type":"i128","value":"0"}},
                {"key":{"type":"sym","value":"amount_1_in"},"value":{"type":"i128","value":"0"}},
                {"key":{"type":"sym","value":"amount_1_out"},"value":{"type":"i128","value":"914145"}}
            ]}),
        }
    }

    fn seam_registries() -> Registries {
        let mut reg = Registries::new();
        reg.venue.insert(SEAM_POOL.to_string(), Venue::Soroswap);
        reg.soroswap.register(
            SEAM_POOL.to_string(),
            SEAM_T0.to_string(),
            SEAM_T1.to_string(),
        );
        reg
    }

    /// SEAM_T0 is XLM's SAC; SEAM_T1 is a pure Soroban token, pinned at 7.
    fn seam_assets() -> AssetRegistry {
        let mut assets = AssetRegistry::from_existing(vec![]);
        assets.set_decimals(SEAM_T1.to_string(), 7);
        assets
    }

    /// The events-backfill seam carries BE's apply order onto the tick, so a
    /// repriced candle orders its fills exactly like the live path does.
    #[test]
    fn the_seam_carries_the_groups_apply_order_onto_its_ticks() {
        let mut reg = seam_registries();
        let mut assets = seam_assets();
        let mut out = LedgerSoroban::default();
        process_soroban_event_rows(
            SEAM_SEQ,
            SEAM_CLOSED_AT,
            &[seam_swap("tx-a", 7, 0)],
            &mut reg,
            &mut assets,
            &mut out,
        );
        assert_eq!(out.amm_ticks.len(), 1);
        assert_eq!(
            out.amm_ticks[0].1.transaction_index, 7,
            "the tick takes the group's apply order, not 0"
        );
    }

    /// Task 0286 WR-09. The seam reads ONE `transaction_index` off the first
    /// event of each contiguous group, so a group whose rows disagree would
    /// silently order half a transaction's fills wrong. Debug builds refuse.
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "disagree on transaction_index")]
    fn a_group_disagreeing_on_its_apply_order_is_refused_in_debug() {
        let mut reg = seam_registries();
        let mut assets = seam_assets();
        let mut out = LedgerSoroban::default();
        process_soroban_event_rows(
            SEAM_SEQ,
            SEAM_CLOSED_AT,
            // One transaction id, two apply orders — a mixed resolved/fallback
            // pair is the only way this reaches production.
            &[seam_swap("tx-a", 7, 0), seam_swap("tx-a", 0, 1)],
            &mut reg,
            &mut assets,
            &mut out,
        );
    }

    /// Task 0300 D1, venue-neutral: a swap of a token for itself carries no
    /// price on ANY venue. It yields no tick, and the token is not interned
    /// into the asset registry (which is persisted to `prices.assets`).
    #[test]
    fn a_self_swap_prices_nothing_and_interns_nothing_for_any_venue() {
        // A pure Soroban token, NOT a SAC — it would be a new identity.
        const TOKEN: &str = "CAUIKL3IYGMERDRUN6YSCLWVAKIFG5Q4YJHUKM4S4NJZQIA3BAS6OJPK";
        let trade = extractors_core::TradeRow {
            venue: Venue::Aquarius,
            contract_id: "CDE57N6XTUPBKYYDGQMXX7E7SLNOLFY3JEQB4MULSMR2AKTSAENGX2HC".to_string(),
            transaction_id: "tx".to_string(),
            ledger_sequence: 100,
            first_event_index: 0,
            token_in: TOKEN.to_string(),
            token_out: TOKEN.to_string(),
            amount_in: 930_000_000,
            amount_out: 423_899_086_439,
            fee: None,
            trader: None,
        };

        let mut assets = AssetRegistry::from_existing(vec![]);
        let before = assets.assets().count();
        assert!(
            amm_trade_to_tick(&trade, 0, 1_700_000_000, &mut assets, &mut Vec::new()).is_none()
        );
        assert_eq!(assets.assets().count(), before, "nothing interned");
    }

    // ---- task 0329: each leg in its own token's decimals --------------------

    /// SolvBTC, the token SBE reported at a tenth of its price.
    const SOLVBTC: &str = "CBIJBDNZNF4X35BJ4FFZWCDBSCKOP5NB4PLG4SNENRMLAPYG4P5FM6VN";

    fn usdc() -> AssetIdentity {
        AssetIdentity::Credit {
            code: "USDC".to_string(),
            issuer: USDC_ISSUER.to_string(),
        }
    }

    /// One whole `token` sold for `usdc_raw` stroops of USDC, through its SAC.
    fn sell_for_usdc(
        assets: &AssetRegistry,
        token: &str,
        token_raw: i128,
        usdc_raw: i128,
    ) -> extractors_core::TradeRow {
        extractors_core::TradeRow {
            venue: Venue::Aquarius,
            contract_id: "CDE57N6XTUPBKYYDGQMXX7E7SLNOLFY3JEQB4MULSMR2AKTSAENGX2HC".to_string(),
            transaction_id: "tx".to_string(),
            ledger_sequence: 100,
            first_event_index: 0,
            token_in: token.to_string(),
            token_out: assets.sac_address_of(&usdc()).expect("USDC has a SAC"),
            amount_in: token_raw,
            amount_out: usdc_raw,
            fee: None,
            trader: None,
        }
    }

    /// The defect SBE reported: amounts were scaled at a fixed 7, so a token
    /// with d decimals priced at 10^(7 − d) of market. Each case sells exactly
    /// one whole token for a USDC (7-decimal) amount and must read back that
    /// amount as the price and one token as the base volume.
    #[test]
    fn each_leg_is_scaled_by_its_own_tokens_decimals() {
        for (decimals, usdc_per_token) in [(8u32, 86_055i128), (18, 1), (6, 2), (7, 41)] {
            let mut assets = AssetRegistry::from_existing(vec![]);
            assets.set_decimals(SOLVBTC.to_string(), decimals);
            let one_token = 10i128.pow(decimals);
            let trade = sell_for_usdc(&assets, SOLVBTC, one_token, usdc_per_token * 10_000_000);

            let tick = amm_trade_to_tick(&trade, 0, 1_700_000_000, &mut assets, &mut Vec::new())
                .unwrap_or_else(|| panic!("{decimals}-decimal leg prices"));

            assert_eq!(
                (&tick.base, &tick.quote),
                (&AssetIdentity::Contract(SOLVBTC.to_string()), &usdc()),
                "the token is the base, USDC the quote"
            );
            assert_eq!(
                tick.price,
                Decimal::from(usdc_per_token),
                "{decimals} decimals"
            );
            assert_eq!(tick.volume_base, Decimal::ONE, "{decimals} decimals");
            assert_eq!(
                tick.volume_quote,
                Decimal::from(usdc_per_token),
                "{decimals} decimals"
            );
        }
    }

    /// The mirror of the case above: USDC sold for the token, so the pair is
    /// inverted (`amount_in / amount_out`, base volume from `amount_out`). A
    /// swapped `decimals_in` / `decimals_out` would hide in this branch.
    #[test]
    fn the_inverted_branch_scales_each_leg_by_its_own_decimals() {
        for (decimals, usdc_per_token) in [(8u32, 86_055i128), (18, 1), (6, 2)] {
            let mut assets = AssetRegistry::from_existing(vec![]);
            assets.set_decimals(SOLVBTC.to_string(), decimals);
            let sell = sell_for_usdc(&assets, SOLVBTC, 0, 0);
            let buy = extractors_core::TradeRow {
                token_in: sell.token_out.clone(),
                token_out: SOLVBTC.to_string(),
                amount_in: usdc_per_token * 10_000_000,
                amount_out: 10i128.pow(decimals),
                ..sell
            };

            let tick = amm_trade_to_tick(&buy, 0, 1_700_000_000, &mut assets, &mut Vec::new())
                .unwrap_or_else(|| panic!("{decimals}-decimal leg prices"));

            assert_eq!(tick.base, AssetIdentity::Contract(SOLVBTC.to_string()));
            assert_eq!(
                tick.price,
                Decimal::from(usdc_per_token),
                "{decimals} decimals"
            );
            assert_eq!(tick.volume_base, Decimal::ONE, "{decimals} decimals");
            assert_eq!(
                tick.volume_quote,
                Decimal::from(usdc_per_token),
                "{decimals} decimals"
            );
        }
    }

    /// Review of PR #395: per-token scales can push the quotient past
    /// `Decimal::MAX`. One raw unit of a 28-decimal token for 9.07e7 stroops is
    /// ~9.07e28 XLM per token; the plain `/` panicked there and halted ingest
    /// on that ledger for good. It must drop the trade instead.
    #[test]
    fn a_price_past_decimal_max_drops_the_trade_instead_of_panicking() {
        const DUST28: &str = "CC2RBGYNCFBCVENIDL5BFBWPH4OUZM2UA3OD2K2N54GLMWCC4KWPVAGO";
        const WHOLE0: &str = "CB7OOP3VSAWBZOOTOG2YEFANVU45GVWYUUM5HI32DKLHVKUDOFVQ37XP";
        let mut assets = AssetRegistry::from_existing(vec![]);
        assets.set_decimals(DUST28.to_string(), 28);
        assets.set_decimals(WHOLE0.to_string(), 0);
        let xlm_sac = assets
            .sac_address_of(&AssetIdentity::Native)
            .expect("XLM has a SAC");
        let swap = |token_in: &str, token_out: &str, amount_out: i128| extractors_core::TradeRow {
            venue: Venue::Soroswap,
            contract_id: "CDBBBNMCWRMWEIFHUD5BXBCRTW6QM33ZEXIOBGKKQNDSH3WEF7WVBGMI".to_string(),
            transaction_id: "tx".to_string(),
            ledger_sequence: 100,
            first_event_index: 0,
            token_in: token_in.to_string(),
            token_out: token_out.to_string(),
            amount_in: 1,
            amount_out,
            fee: None,
            trader: None,
        };

        // (28, 7): one raw unit in, ~9.07 XLM out.
        let t = swap(DUST28, &xlm_sac, 90_700_000);
        assert!(amm_trade_to_tick(&t, 0, 1_700_000_000, &mut assets, &mut Vec::new()).is_none());
        // (28, 0), both directions. Which leg lands in the denominator is the
        // pair's canonical order, so only the call returning is asserted.
        for (token_in, token_out) in [(DUST28, WHOLE0), (WHOLE0, DUST28)] {
            let t = swap(token_in, token_out, 9);
            let _ = amm_trade_to_tick(&t, 0, 1_700_000_000, &mut assets, &mut Vec::new());
        }
    }

    // ---- decode_resolving: the step every caller runs around a decode -------

    /// Answers every request with `answer` and records what it was asked.
    struct FakeResolver {
        answer: Vec<crate::DecimalsRow>,
        asked: Vec<(Vec<String>, u32)>,
    }

    impl crate::decimals::ResolveDecimals for FakeResolver {
        async fn resolve(&mut self, missing: &[String], ledger: u32) -> Vec<crate::DecimalsRow> {
            self.asked.push((missing.to_vec(), ledger));
            self.answer.clone()
        }
    }

    fn decode_seam(reg: &mut Registries, assets: &mut AssetRegistry) -> LedgerSoroban {
        let mut out = LedgerSoroban::default();
        process_soroban_event_rows(
            SEAM_SEQ,
            SEAM_CLOSED_AT,
            &[seam_swap("tx-a", 0, 0)],
            reg,
            assets,
            &mut out,
        );
        out
    }

    #[tokio::test]
    async fn a_resolved_token_is_persisted_then_recorded_then_priced() {
        let mut reg = seam_registries();
        let mut assets = AssetRegistry::from_existing(vec![]);
        let row = crate::DecimalsRow {
            contract_address: SEAM_T1.to_string(),
            decimals: 8,
        };
        let mut fake = FakeResolver {
            answer: vec![row.clone()],
            asked: Vec::new(),
        };
        let mut persisted = Vec::new();

        let out = crate::decimals::decode_resolving(
            &mut fake,
            &mut assets,
            SEAM_SEQ,
            |assets| decode_seam(&mut reg, assets),
            async |rows: &[crate::DecimalsRow]| {
                persisted.extend_from_slice(rows);
                Ok::<(), ()>(())
            },
        )
        .await
        .unwrap();

        assert_eq!(fake.asked, vec![(vec![SEAM_T1.to_string()], SEAM_SEQ)]);
        assert_eq!(persisted, vec![row]);
        assert_eq!(
            assets.decimals_of(&AssetIdentity::Contract(SEAM_T1.to_string())),
            Some(8)
        );
        assert_eq!(out.amm_ticks.len(), 1, "the second decode prices the swap");
        assert_eq!(out.trades_missing_decimals, 0);
    }

    #[tokio::test]
    async fn an_unresolved_token_is_counted_and_nothing_is_persisted() {
        let mut reg = seam_registries();
        let mut assets = AssetRegistry::from_existing(vec![]);
        let mut fake = FakeResolver {
            answer: Vec::new(),
            asked: Vec::new(),
        };
        let mut persisted: Vec<crate::DecimalsRow> = Vec::new();

        let out = crate::decimals::decode_resolving(
            &mut fake,
            &mut assets,
            SEAM_SEQ,
            |assets| decode_seam(&mut reg, assets),
            async |rows: &[crate::DecimalsRow]| {
                persisted.extend_from_slice(rows);
                Ok::<(), ()>(())
            },
        )
        .await
        .unwrap();

        assert_eq!(fake.asked.len(), 1);
        assert!(persisted.is_empty());
        assert!(out.amm_ticks.is_empty());
        assert_eq!(out.trades_missing_decimals, 1, "the lost trade is counted");
    }

    #[tokio::test]
    async fn a_failed_persist_records_nothing() {
        let mut reg = seam_registries();
        let mut assets = AssetRegistry::from_existing(vec![]);
        let mut fake = FakeResolver {
            answer: vec![crate::DecimalsRow {
                contract_address: SEAM_T1.to_string(),
                decimals: 8,
            }],
            asked: Vec::new(),
        };

        let got = crate::decimals::decode_resolving(
            &mut fake,
            &mut assets,
            SEAM_SEQ,
            |assets| decode_seam(&mut reg, assets),
            async |_: &[crate::DecimalsRow]| Err("insert failed"),
        )
        .await;

        assert_eq!(got.err(), Some("insert failed"));
        assert_eq!(
            assets.decimals_of(&AssetIdentity::Contract(SEAM_T1.to_string())),
            None,
            "recorded only after a durable write, so the next run asks again"
        );
    }

    /// A pure Soroban token whose decimals are unknown is never guessed at 7:
    /// the trade yields no tick, interns nothing, and every unknown leg is
    /// reported so the caller can resolve it.
    #[test]
    fn a_leg_with_unknown_decimals_prices_nothing_and_is_reported() {
        let mut assets = AssetRegistry::from_existing(vec![]);
        let before = assets.assets().count();
        let mut missing = Vec::new();
        let trade = sell_for_usdc(&assets, SOLVBTC, 100_000_000, 860_550_000_000);

        assert!(amm_trade_to_tick(&trade, 0, 1_700_000_000, &mut assets, &mut missing).is_none());
        assert_eq!(missing, vec![SOLVBTC.to_string()], "only the unknown leg");
        assert_eq!(assets.assets().count(), before, "nothing interned");

        // Two unknown legs: both reported, so one resolve pass covers the trade.
        let other = "CC2RBGYNCFBCVENIDL5BFBWPH4OUZM2UA3OD2K2N54GLMWCC4KWPVAGO";
        let both = extractors_core::TradeRow {
            token_out: other.to_string(),
            ..trade
        };
        missing.clear();
        assert!(amm_trade_to_tick(&both, 0, 1_700_000_000, &mut assets, &mut missing).is_none());
        assert_eq!(missing, vec![SOLVBTC.to_string(), other.to_string()]);
    }

    /// The contract the callers rely on: a ledger decoded before a token's
    /// decimals are known reports the token and prices nothing; decoded again
    /// once they are set, it prices.
    #[test]
    fn a_ledger_decoded_again_after_its_decimals_resolve_prices() {
        let mut reg = seam_registries();
        let mut assets = AssetRegistry::from_existing(vec![]);
        let mut out = LedgerSoroban::default();
        let events = [seam_swap("tx-a", 0, 0)];

        process_soroban_event_rows(
            SEAM_SEQ,
            SEAM_CLOSED_AT,
            &events,
            &mut reg,
            &mut assets,
            &mut out,
        );
        assert!(out.amm_ticks.is_empty());
        assert_eq!(out.missing_decimals, vec![SEAM_T1.to_string()]);
        assert_eq!(out.trades_missing_decimals, 1);
        assert!(out.unresolved.is_empty(), "a known pool is not unresolved");

        assets.set_decimals(SEAM_T1.to_string(), 7);
        let mut out = LedgerSoroban::default();
        process_soroban_event_rows(
            SEAM_SEQ,
            SEAM_CLOSED_AT,
            &events,
            &mut reg,
            &mut assets,
            &mut out,
        );
        assert_eq!(out.amm_ticks.len(), 1);
        assert!(out.missing_decimals.is_empty());
        assert_eq!(out.trades_missing_decimals, 0);
    }
}

/// Task 0300: the Comet venue, pinned on real production payloads.
#[cfg(test)]
mod comet_tests;

/// Task 0369: the Curve venue (2-coin pools), pinned on real production payloads.
#[cfg(test)]
mod curve_tests;
