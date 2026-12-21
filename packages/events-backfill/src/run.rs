//! Orchestration for the events-sourced AMM reprice (task 0097).
//!
//! Preload the seeded `prices.pool_registry` + `prices.assets` (same startup as
//! the live/backfill paths), then walk `[start, end]` in chunks: **stream** each
//! chunk's AMM events from `default.soroban_events`, group by ledger, feed them
//! through the shared [`process_soroban_event_rows`] seam, accumulate 1-minute
//! candles per source, and write them to `prices.price_ohlcv_1m`. Writes are
//! ReplacingMergeTree-idempotent, so a re-run over any range only replaces.
//!
//! The [`CandleAccumulator`]s live for the **whole run**, not per chunk, and are
//! drained with `flush_older_than(current_minute)` as ledgers advance. A minute
//! that straddles a chunk boundary therefore stays open until it is truly
//! complete, so it is written once (summed) rather than as two partial candles
//! the ReplacingMergeTree would collapse to an undercount.

use std::collections::HashMap;
use std::time::Instant;

use clickhouse::Client;
use serde_json::Value;
use tracing::{info, warn};

use prices_ingest_core::{
    AssetRegistry, BE_DATABASE, CandleAccumulator, DEFAULT_BACKOFF_MS, DecimalsResolver,
    DecimalsRow, LedgerSoroban, OhlcvCandle, OhlcvWriter, PRICES_DATABASE, RawSorobanEvent,
    Registries, UnresolvedPool, UnresolvedPoolSwap, decode_resolving, preload_sac_resolver,
    process_soroban_event_rows, retry_with_backoff,
};

use crate::cli::Cli;
use crate::error::EventsBackfillError;
use crate::source::{count_unregistered_amm_emitters, resolve_contract_ids, stream_chunk};

/// Run one idempotent `prices.*` write under the shared bounded backoff
/// (`[50, 200, 800] ms`, every error treated as transient — safe because the
/// writes are ReplacingMergeTree-idempotent). Without this a single transient
/// ClickHouse/network blip would abort the whole reprice, which (having no
/// resume cursor) then restarts from `--start`. Mirrors sdex-backfill's sink.
async fn retry_write<F, Fut, E>(op: F) -> Result<(), EventsBackfillError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<(), E>>,
    EventsBackfillError: From<E>,
{
    retry_with_backoff(&DEFAULT_BACKOFF_MS, |_| true, op)
        .await
        .map(|_| ())
        .map_err(EventsBackfillError::from)
}

/// Run the shared seam over one ledger's events.
///
/// A trade naming a Soroban token whose decimals are not known yet is dropped by
/// the decode, never guessed (task 0329). Those tokens are resolved over RPC,
/// persisted (not in a dry-run), and the ledger is decoded again — decoding is
/// deterministic and the first result is discarded whole. Whatever is still in
/// `missing_decimals` afterwards is volume this run did not reprice.
#[allow(clippy::too_many_arguments)]
async fn decode_ledger(
    ledger: u32,
    closed_at: i64,
    events: &[RawSorobanEvent],
    reg: &mut Registries,
    assets: &mut AssetRegistry,
    decimals: &mut DecimalsResolver,
    writer: &OhlcvWriter,
    dry_run: bool,
) -> Result<LedgerSoroban, EventsBackfillError> {
    decode_resolving(
        decimals,
        assets,
        ledger,
        |assets| {
            let mut out = LedgerSoroban::default();
            process_soroban_event_rows(ledger, closed_at, events, reg, assets, &mut out);
            out
        },
        async |rows: &[DecimalsRow]| {
            if dry_run {
                return Ok(());
            }
            retry_write(|| async { writer.write_decimals(rows).await }).await
        },
    )
    .await
}

/// Merge one decoded ledger's ticks into the **run-level** per-source
/// accumulators, then move every candle for a minute strictly older than this
/// ledger's minute out of the accumulators and into the per-source write
/// buffers. Synchronous (no I/O): buffered candles are written later, in
/// batches, at chunk end.
///
/// Because events arrive in ledger (hence minute) order and the accumulators
/// persist across chunks, only the current minute stays open — so a minute split
/// across two read chunks is summed into one candle, never written as two
/// RMT-colliding partials.
#[allow(clippy::too_many_arguments)]
fn accumulate_ledger(
    out: LedgerSoroban,
    closed_at: i64,
    accumulators: &mut HashMap<&'static str, CandleAccumulator>,
    buffers: &mut HashMap<&'static str, Vec<OhlcvCandle>>,
    ticks_by_source: &mut HashMap<&'static str, u64>,
    failed_by_source: &mut HashMap<&'static str, u64>,
    raw_unresolved: &mut Vec<UnresolvedPoolSwap>,
    sac_unproven: &mut Vec<String>,
    missing_decimals: &mut u64,
) {
    *missing_decimals += out.trades_missing_decimals as u64;
    for (source, tick) in out.amm_ticks {
        accumulators.entry(source).or_default().merge(tick);
        *ticks_by_source.entry(source).or_default() += 1;
    }
    for (source, swaps) in &out.dispatch_errors {
        *failed_by_source.entry(source).or_default() += *swaps as u64;
    }
    raw_unresolved.extend(out.unresolved);
    sac_unproven.extend(out.sac_unproven);

    // Minute-START timestamp of this ledger — the same key the accumulator buckets
    // on (`(closed_at/60)*60`), NOT the minute index; flush_older_than compares
    // against the bucket key directly.
    let current_minute = (closed_at as u32 / 60) * 60;
    let sources: Vec<&'static str> = accumulators.keys().copied().collect();
    for source in sources {
        let candles = accumulators
            .get_mut(source)
            .expect("source present")
            .flush_older_than(current_minute);
        if !candles.is_empty() {
            buffers.entry(source).or_default().extend(candles);
        }
    }
}

/// The two writes [`emit_buffer`] orders: an identity's `prices.assets` row
/// before any candle that names it. A trait so a recording sink can pin that.
pub(crate) trait EmitSink {
    async fn write_new_assets(&self, assets: &AssetRegistry) -> Result<(), EventsBackfillError>;
    async fn write_candles(
        &self,
        candles: &[OhlcvCandle],
        source: &str,
    ) -> Result<(), EventsBackfillError>;
}

impl EmitSink for OhlcvWriter {
    async fn write_new_assets(&self, assets: &AssetRegistry) -> Result<(), EventsBackfillError> {
        retry_write(|| async { OhlcvWriter::write_new_assets(self, assets).await }).await
    }
    async fn write_candles(
        &self,
        candles: &[OhlcvCandle],
        source: &str,
    ) -> Result<(), EventsBackfillError> {
        retry_write(|| async { OhlcvWriter::write_candles(self, candles, source).await }).await
    }
}

/// Write one source's buffered candles as a single batch. The identities this
/// run interned since the last asset write go FIRST, so a candle never names an
/// asset absent from `prices.assets`, and only those: re-emitting the whole
/// ~210k-row registry whenever it grew wrote a duplicate part each time (the
/// 0256 shape). They stay pending until the write returns `Ok` (task 0139).
/// Dry-run counts without writing.
async fn emit_buffer(
    sink: &impl EmitSink,
    dry_run: bool,
    candles: &[OhlcvCandle],
    source: &str,
    assets: &mut AssetRegistry,
    total_candles: &mut u64,
) -> Result<(), EventsBackfillError> {
    if candles.is_empty() {
        return Ok(());
    }
    *total_candles += candles.len() as u64;
    if dry_run {
        return Ok(());
    }
    if assets.pending_new().next().is_some() {
        sink.write_new_assets(assets).await?;
        assets.clear_pending();
    }
    sink.write_candles(candles, source).await
}

fn build_client(cli: &Cli) -> Client {
    let mut client = Client::default()
        .with_url(&cli.clickhouse_url)
        .with_user(&cli.clickhouse_user);
    if let Some(password) = &cli.clickhouse_password {
        client = client.with_password(password);
    }
    client
}

pub async fn execute(cli: &Cli) -> Result<(), EventsBackfillError> {
    if cli.start > cli.end {
        return Err(EventsBackfillError::InvalidRange {
            start: cli.start,
            end: cli.end,
        });
    }
    if cli.chunk_size == 0 {
        return Err(EventsBackfillError::InvalidChunkSize);
    }

    let writer = OhlcvWriter::new(build_client(cli));
    writer.preflight().await?;
    info!("pre-flight: ClickHouse reachable");

    // Registry-only mode (task 0291): runs before the empty-registry check
    // below, because discovering pools into an empty registry is legitimate.
    if cli.discover_pools {
        return crate::discover::execute(cli, &writer).await;
    }

    // Preload — identical to the live/backfill cold start so repriced candles
    // write only newly seen assets and resolve every seeded pool.
    let existing_assets = writer.load_assets().await?;
    let mut assets = AssetRegistry::from_existing(existing_assets);
    // Task 0242 D1: BE's is_sac set, then one proof per SAC `assets` cannot
    // resolve, both before the first chunk (this path reads no SAC events).
    // Dry-run too, so its `unproven sac swaps` matches the write's.
    // `execute_preloads_the_sac_resolver_before_the_first_chunk` pins this call.
    let sac =
        preload_sac_resolver(writer.client(), BE_DATABASE, PRICES_DATABASE, &mut assets).await?;
    info!(
        sac_contracts = sac.candidates,
        sac_proofs = sac.proofs,
        sacs_verified = sac.verified,
        sacs_rejected = sac.rejected,
        "preloaded SAC proofs (task 0242)"
    );
    if sac.rejected > 0 {
        warn!(
            sacs_rejected = sac.rejected,
            "SAC proofs that did not verify: their swaps are skipped, not minted (task 0242 D2)"
        );
    }
    writer.load_decimals(&mut assets).await?;
    let mut decimals = DecimalsResolver::backfill_from_env();
    let mut reg = reprice_registry(writer.load_pool_registry().await?)?;

    // Every AMM pool has a `venue` entry (the registry superset); its strkeys are
    // the exact contract set whose events we must read. We filter reads to these
    // so the extractor sees each pool's FULL event group (Phoenix emits 8
    // micro-events, all NULL-signature) — a signature/topic filter would break it.
    let pool_strkeys: Vec<String> = reg.venue.keys().cloned().collect();
    let id_map = resolve_contract_ids(writer.client(), &pool_strkeys).await?;
    let contract_ids: Vec<i64> = id_map.keys().copied().collect();
    if contract_ids.is_empty() {
        return Err(EventsBackfillError::NoResolvedContracts(pool_strkeys.len()));
    }
    info!(
        pools = pool_strkeys.len(),
        resolved = contract_ids.len(),
        start = cli.start,
        end = cli.end,
        chunk_size = cli.chunk_size,
        dry_run = cli.dry_run,
        "preloaded registry; starting reprice"
    );

    let run_start = Instant::now();
    let mut ticks_by_source: HashMap<&'static str, u64> = HashMap::new();
    // Swaps whose group FAILED dispatch, per source — a loss channel that had no
    // counter (see LedgerSoroban::dispatch_errors).
    let mut failed_by_source: HashMap<&'static str, u64> = HashMap::new();
    let mut total_events: u64 = 0;
    let mut total_candles: u64 = 0;
    let mut raw_unresolved: Vec<UnresolvedPoolSwap> = Vec::new();
    // One entry per swap skipped on an is_sac leg with no proof (task 0242 D2).
    let mut sac_unproven: Vec<String> = Vec::new();
    // Ledgers present in soroban_events but absent from default.ledgers (no close
    // time): their events are skipped but COUNTED, so the gap is visible instead
    // of a silent LEFT-JOIN drop.
    let mut ledgers_missing_close: u64 = 0;
    let mut events_missing_close: u64 = 0;
    // Events whose `application_order` was NEGATIVE and therefore took
    // `transaction_index = 0` (task 0286 D1's fallback). Since task 0304 the
    // column is read straight off the event row, so this is no longer "BE does
    // not cover this ledger" — it can only be a corrupt or unexpected row, and
    // any non-zero count means those fills ARE in the wrong order.
    let mut apply_order_fallbacks: u64 = 0;
    // AMM trades the run could not reprice because a token's `decimals()` did
    // not resolve (task 0329) — trades, not legs.
    let mut missing_decimals: u64 = 0;

    // Run-level state (persists across chunks): one accumulator per source and
    // one write buffer per source. `flush_older_than` keeps the current minute
    // open across chunk boundaries; the buffers are drained (written) once per
    // chunk.
    let mut accumulators: HashMap<&'static str, CandleAccumulator> = HashMap::new();
    let mut buffers: HashMap<&'static str, Vec<OhlcvCandle>> = HashMap::new();

    let mut chunk_start = cli.start;
    loop {
        let chunk_end = chunk_start.saturating_add(cli.chunk_size - 1).min(cli.end);

        // Stream the chunk's rows one at a time (bounded memory). Rows are ordered
        // (ledger, tx, event_index); accumulate a ledger's events until the ledger
        // changes, then run the seam on the completed ledger.
        let mut cursor = stream_chunk(writer.client(), &contract_ids, chunk_start, chunk_end)?;
        let mut cur_ledger: Option<u32> = None;
        let mut cur_closed_at: i64 = 0;
        let mut cur_missing = false;
        let mut cur_events: Vec<RawSorobanEvent> = Vec::new();
        let mut last_key: Option<(i64, i64, u16, u32)> = None;

        while let Some(r) = cursor.next().await? {
            total_events += 1;

            if cur_ledger != Some(r.ledger_sequence) {
                // Ledger boundary: finish the previous (complete) ledger.
                if let Some(l) = cur_ledger
                    && !cur_missing
                {
                    let out = decode_ledger(
                        l,
                        cur_closed_at,
                        &cur_events,
                        &mut reg,
                        &mut assets,
                        &mut decimals,
                        &writer,
                        cli.dry_run,
                    )
                    .await?;
                    accumulate_ledger(
                        out,
                        cur_closed_at,
                        &mut accumulators,
                        &mut buffers,
                        &mut ticks_by_source,
                        &mut failed_by_source,
                        &mut raw_unresolved,
                        &mut sac_unproven,
                        &mut missing_decimals,
                    );
                }
                cur_ledger = Some(r.ledger_sequence);
                cur_closed_at = r.closed_at;
                cur_events.clear();
                last_key = None;
                // closed_at == 0 is the LEFT-JOIN sentinel for a ledger absent from
                // default.ledgers (no real ledger closed at unix 0): skip its events
                // (can't bucket without a close time) but count them, surfacing the
                // gap the earlier INNER JOIN dropped silently.
                cur_missing = r.closed_at == 0;
                if cur_missing {
                    ledgers_missing_close += 1;
                }
            }

            if cur_missing {
                events_missing_close += 1;
                continue;
            }

            // The operation is part of the key, not just the event index: BE
            // added `operation_index` and widened `event_index` in the same
            // 2026-09-17 change (task 0304), which is what a per-OPERATION
            // event numbering looks like. If `event_index` does restart at each
            // operation, then without the operation here two REAL events of one
            // transaction collide and the second is silently dropped as a
            // duplicate. Including it is correct under either numbering, since
            // an RMT double repeats the operation too.
            let key = (
                r.contract_id,
                r.transaction_id,
                r.operation_index,
                r.event_index,
            );
            if last_key == Some(key) {
                continue; // adjacent RMT double of the same event
            }
            last_key = Some(key);
            let Some(strkey) = id_map.get(&r.contract_id) else {
                continue; // contract not in the resolved set (shouldn't happen)
            };
            // topics_xdr / data_xdr are typed-JSON strings; a parse miss can only
            // drop one event, never abort the run.
            let topics = serde_json::from_str::<Value>(&r.topics_xdr).unwrap_or(Value::Null);
            let data = serde_json::from_str::<Value>(&r.data_xdr).unwrap_or(Value::Null);
            let (transaction_index, used_fallback) = resolve_transaction_index(r.application_order);
            if used_fallback {
                // Degraded but VISIBLE, the same shape as the missing-close
                // counters above: one warning for the whole run so a chunk of
                // millions cannot flood the log, plus a counter printed in the
                // summary so "it worked" and "it silently used tx 0 everywhere"
                // are never the same output.
                if apply_order_fallbacks == 0 {
                    warn!(
                        ledger = r.ledger_sequence,
                        transaction_id = r.transaction_id,
                        application_order = r.application_order,
                        "NEGATIVE application_order on soroban_events — not a position, so \
                         this transaction's AMM events are ordered as transaction 0. These \
                         fills ARE in the wrong order and the range is NOT repaired; do not \
                         record the month as done (warned once per run, counted in the \
                         summary as `negative apply order`)"
                    );
                }
                apply_order_fallbacks += 1;
            }
            cur_events.push(RawSorobanEvent {
                contract_id: strkey.clone(),
                transaction_id: r.transaction_id.to_string(),
                transaction_index,
                ledger_sequence: r.ledger_sequence,
                event_index: r.event_index,
                topics,
                data,
            });
        }

        // Finish the chunk's last ledger (complete — chunks are ledger-aligned).
        if let Some(l) = cur_ledger
            && !cur_missing
        {
            let out = decode_ledger(
                l,
                cur_closed_at,
                &cur_events,
                &mut reg,
                &mut assets,
                &mut decimals,
                &writer,
                cli.dry_run,
            )
            .await?;
            accumulate_ledger(
                out,
                cur_closed_at,
                &mut accumulators,
                &mut buffers,
                &mut ticks_by_source,
                &mut failed_by_source,
                &mut raw_unresolved,
                &mut sac_unproven,
                &mut missing_decimals,
            );
        }

        // Drain the chunk's completed-minute candles in one batch per source. The
        // open minute stays in the accumulators for the next chunk.
        let sources: Vec<&'static str> = buffers.keys().copied().collect();
        for source in sources {
            let batch = buffers.get_mut(source).expect("source present");
            emit_buffer(
                &writer,
                cli.dry_run,
                batch,
                source,
                &mut assets,
                &mut total_candles,
            )
            .await?;
            batch.clear();
        }
        info!(chunk_start, chunk_end, "chunk streamed");

        if chunk_end >= cli.end {
            break;
        }
        chunk_start = chunk_end + 1;
    }

    // Final drain: the trailing open minute(s) flush_older_than kept back.
    {
        let sources: Vec<&'static str> = accumulators.keys().copied().collect();
        for source in sources {
            let candles = accumulators
                .get_mut(source)
                .expect("source present")
                .flush_all();
            emit_buffer(
                &writer,
                cli.dry_run,
                &candles,
                source,
                &mut assets,
                &mut total_candles,
            )
            .await?;
        }
    }

    // Dropped-swap pools: reads are filtered to venue-known contracts, so the
    // only path here is a pool seeded without its pair tokens. Aggregated in BOTH
    // modes — these swaps are read but produce NO tick, so they are the
    // difference between the raw swap count in `soroban_events` and the tick
    // counts below. A dry-run that hides them looks like a clean run while
    // silently dropping a third of the range's swaps, and the operator has no way
    // to reconcile against an expected swap count. Only the WRITE is gated.
    let unresolved = aggregate_unresolved(&raw_unresolved, &reg);
    let unresolved_genuine: Vec<_> = unresolved
        .iter()
        .filter(|u| u.still_unresolved == 1)
        .collect();
    let dropped_swaps: u64 = unresolved_genuine.iter().map(|u| u.swap_count).sum();
    if !cli.dry_run && !unresolved.is_empty() {
        retry_write(|| async { writer.write_unresolved_pools(&unresolved).await }).await?;
        warn!(
            contracts = unresolved.len(),
            genuine = unresolved_genuine.len(),
            "recorded unresolved AMM pools to prices.unresolved_pools"
        );
    }

    if !sac_unproven.is_empty() {
        let contracts: std::collections::BTreeSet<&str> =
            sac_unproven.iter().map(String::as_str).collect();
        let sample: Vec<&str> = contracts.iter().copied().take(20).collect();
        warn!(
            swaps = sac_unproven.len(),
            contracts = contracts.len(),
            ?sample,
            "swaps skipped on SACs with no proof (task 0242 D2); the month is NOT complete"
        );
    }

    if ledgers_missing_close > 0 {
        warn!(
            ledgers_missing_close,
            events_missing_close,
            "ledgers in range are absent from default.ledgers (no close time) — their AMM \
             events were skipped, NOT repriced; verify BE's ledgers table fully covers the range"
        );
    }

    // Dry-run only: advisory registry-completeness probe. Reads are filtered to
    // seeded-registry contracts, so a pool missing from prices.pool_registry is
    // invisible to the reprice (its swaps are never even fetched). This surfaces
    // AMM-shaped activity from contracts outside the registry so the operator can
    // verify coverage before committing writes (runbook §1). Scoped to dry-run to
    // keep this extra full-range scan off the write path.
    // Print BEFORE the advisory probe: the reprice totals are this run's primary
    // output and must never be hostage to an optional extra scan. (They were —
    // the probe's `?` aborted a completed 12.9M-ledger dry-run and discarded
    // every tick count with it.)
    print_summary(
        &ticks_by_source,
        &failed_by_source,
        total_events,
        total_candles,
        cli.dry_run,
        unresolved_genuine.len(),
        dropped_swaps,
        apply_order_fallbacks,
        sac_unproven.len() as u64,
        missing_decimals,
    );
    info!(
        elapsed_s = run_start.elapsed().as_secs(),
        "reprice complete"
    );

    if cli.dry_run {
        match count_unregistered_amm_emitters(
            writer.client(),
            &contract_ids,
            cli.start,
            cli.end,
            cli.chunk_size,
        )
        .await
        {
            Ok((contracts, events)) if contracts > 0 => warn!(
                contracts,
                events,
                "dry-run coverage probe: contracts OUTSIDE the seeded registry emitted \
                 swap/trade/exchange-shaped events in range — prices.pool_registry may be incomplete \
                 (heuristic; may include non-AMM emitters, and until task 0370 the 3-coin \
                 Curve pool CCCIPCJD… — verify before the write run)"
            ),
            Ok(_) => info!(
                "dry-run coverage probe: no swap/trade/exchange-shaped events from unregistered \
                 contracts in range"
            ),
            // Advisory only — never fail the run over it. The reprice totals are
            // already printed above and remain valid; only registry-completeness
            // assurance is lost.
            Err(e) => warn!(
                error = %e,
                "dry-run coverage probe FAILED — advisory only, reprice totals above are \
                 unaffected; registry completeness was NOT verified for this range"
            ),
        }
    }

    Ok(())
}

/// Aggregate per-ledger unresolved-swap records by contract and re-check each
/// against the final registry (`still_unresolved = 1` when a contract is absent
/// from `reg.venue` at run-end). Mirrors the sdex-backfill aggregation; tagged
/// `source = "events-backfill"` in `prices.unresolved_pools`.
fn aggregate_unresolved(raw: &[UnresolvedPoolSwap], reg: &Registries) -> Vec<UnresolvedPool> {
    struct Agg {
        first: u32,
        last: u32,
        count: u64,
        sample: String,
    }
    let mut by_contract: HashMap<&str, Agg> = HashMap::new();
    for u in raw {
        let e = by_contract.entry(&u.contract_id).or_insert(Agg {
            first: u.ledger_sequence,
            last: u.ledger_sequence,
            count: 0,
            sample: u.sample_topics.clone(),
        });
        e.first = e.first.min(u.ledger_sequence);
        e.last = e.last.max(u.ledger_sequence);
        e.count += u.swap_count as u64;
    }

    let mut out: Vec<UnresolvedPool> = by_contract
        .into_iter()
        .map(|(contract_id, a)| UnresolvedPool {
            contract_id: contract_id.to_string(),
            source: "events-backfill".to_string(),
            first_ledger: a.first,
            last_ledger: a.last,
            swap_count: a.count,
            sample_topics: a.sample,
            still_unresolved: u8::from(!reg.venue.contains_key(contract_id)),
        })
        .collect();
    out.sort_by(|a, b| {
        b.still_unresolved
            .cmp(&a.still_unresolved)
            .then_with(|| a.contract_id.cmp(&b.contract_id))
    });
    out
}

/// Map one streamed row's `application_order` onto the fill key's
/// `transaction_index` (task 0286 D1). Returns the index and whether the
/// FALLBACK was taken.
///
/// ⚠️ The `found` marker is gone with the join (task 0304): `application_order`
/// is now a non-nullable column on the event row, so "BE does not cover this
/// ledger" is no longer a state this can be in. What remains is the value
/// check. The column is `Int16`, and a NEGATIVE order is not a position — it
/// can only come from a corrupt or unexpected row — so it degrades to 0 and
/// reports the fallback instead of wrapping into a huge `u16`.
pub(crate) fn resolve_transaction_index(application_order: i16) -> (u16, bool) {
    if application_order < 0 {
        return (0, true);
    }
    (application_order as u16, false)
}

/// Summary label the 0286 orchestrator reads (`tools/scripts/reingest_0286.py`).
pub(crate) const UNPROVEN_SAC_LABEL: &str = "unproven sac swaps:";

#[allow(clippy::too_many_arguments)]
fn print_summary(
    ticks_by_source: &HashMap<&'static str, u64>,
    failed_by_source: &HashMap<&'static str, u64>,
    total_events: u64,
    total_candles: u64,
    dry_run: bool,
    unresolved_contracts: usize,
    dropped_swaps: u64,
    apply_order_fallbacks: u64,
    unproven_sac_swaps: u64,
    missing_decimals: u64,
) {
    println!();
    println!("=== events-backfill complete ===");
    println!("events read:               {total_events}");
    let mut sources: Vec<(&&str, &u64)> = ticks_by_source.iter().collect();
    sources.sort_by_key(|(s, _)| **s);
    for (source, ticks) in sources {
        let failed = failed_by_source.get(*source).copied().unwrap_or(0);
        println!("{source:>10} ticks:          {ticks}  (swaps failed dispatch: {failed})");
    }
    if dry_run {
        println!("price_ohlcv_1m rows:       (dry-run — not written)");
    } else {
        println!("price_ohlcv_1m rows:       {total_candles}");
    }
    // Always printed, including the 0 case: "0 dropped" is the statement that
    // lets an operator trust `ticks == swaps in soroban_events`. Silence would
    // be indistinguishable from "not measured".
    println!("unresolved pools:          {unresolved_contracts}");
    println!("swaps dropped (unresolved):{dropped_swaps}");
    let failed_total: u64 = failed_by_source.values().sum();
    println!("swaps failed dispatch:     {failed_total}");
    // Always printed, 0 included: it is the line that says the fill order in
    // this run came from BE's real apply order rather than from a fallback.
    // Named for what it now measures — a negative `application_order` on the
    // event row, not a missing join row (task 0304). Non-zero means the range
    // is not repaired.
    println!("negative apply order:      {apply_order_fallbacks}");
    // Always printed, 0 included. Non-zero means swaps were skipped on SACs with
    // no proof, and the 0286 orchestrator STOPs on it (task 0242 D2).
    println!("{UNPROVEN_SAC_LABEL:<27}{unproven_sac_swaps}");
    // Always printed, 0 included: non-zero means a token's `decimals()` did not
    // resolve and its trades are NOT in this range's candles (task 0329).
    println!("trades dropped (decimals): {missing_decimals}");
}

/// The registry the reprice reads events for: the LOADED `pool_registry` plus
/// the committed factory-less pools (task 0300 D3a).
///
/// The empty check is on the table's rows, before the merge: an unseeded
/// `pool_registry` still refuses the run rather than repricing only the static
/// pools.
fn reprice_registry(mut loaded: Registries) -> Result<Registries, EventsBackfillError> {
    if loaded.venue.is_empty() {
        return Err(EventsBackfillError::EmptyPoolRegistry);
    }
    loaded.merge_static_pools();
    Ok(loaded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use extractors_core::Venue;
    use serde_json::json;

    const POOL: &str = "CDBBBNMCWRMWEIFHUD5BXBCRTW6QM33ZEXIOBGKKQNDSH3WEF7WVBGMI";
    const T0: &str = "CAS3J7GYLGXMF6TDJBBYYSE3HQ6BBSMLNUQ34T6TZMYMW2EVH34XOWMA";
    const T1: &str = "CAUIKL3IYGMERDRUN6YSCLWVAKIFG5Q4YJHUKM4S4NJZQIA3BAS6OJPK";

    fn soroswap_swap(ledger: u32, closed_at: i64) -> RawSorobanEvent {
        // A SoroswapPair swap in the typed-JSON shape BE persists — the same
        // priceable fixture used by the prices-ingest-core seam tests.
        let _ = closed_at;
        RawSorobanEvent {
            contract_id: POOL.to_string(),
            transaction_id: format!("tx-{ledger}"),
            transaction_index: 0,
            ledger_sequence: ledger,
            event_index: 0,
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

    /// The boundary-undercount guard: two ledgers in the SAME minute processed by
    /// separate `accumulate_ledger` calls (as they would be if a chunk boundary
    /// fell between them) must sum into ONE candle, and that minute must stay in
    /// the accumulator (unwritten) until a later minute closes it. A per-chunk
    /// `flush_all` would instead emit two partial candles for the minute, which
    /// the ReplacingMergeTree collapses to one (higher version wins) — an
    /// undercount. Here `trade_count == 2` proves both swaps landed in one candle.
    #[test]
    fn minute_split_across_calls_is_summed_once_not_undercounted() {
        // Two ledgers in minute M (…000, …030), a third in minute M+1 (…060).
        const MIN_M_A: i64 = 1_700_000_000;
        const MIN_M_B: i64 = 1_700_000_030;
        const MIN_M_PLUS_1: i64 = 1_700_000_060;

        let mut reg = Registries::new();
        reg.venue.insert(POOL.to_string(), Venue::Soroswap);
        reg.soroswap
            .register(POOL.to_string(), T0.to_string(), T1.to_string());
        let mut assets = AssetRegistry::from_existing(vec![]);
        assets.set_decimals(T1.to_string(), 7);
        let mut accs: HashMap<&'static str, CandleAccumulator> = HashMap::new();
        let mut buffers: HashMap<&'static str, Vec<OhlcvCandle>> = HashMap::new();
        let mut ticks: HashMap<&'static str, u64> = HashMap::new();
        let mut unresolved = Vec::new();

        // A local fn (not a closure) so each call's mutable borrows release before
        // the intermediate assertions read `buffers`.
        #[allow(clippy::too_many_arguments)]
        fn step(
            ledger: u32,
            closed_at: i64,
            reg: &mut Registries,
            assets: &mut AssetRegistry,
            accs: &mut HashMap<&'static str, CandleAccumulator>,
            buffers: &mut HashMap<&'static str, Vec<OhlcvCandle>>,
            ticks: &mut HashMap<&'static str, u64>,
            unresolved: &mut Vec<UnresolvedPoolSwap>,
        ) {
            let mut out = LedgerSoroban::default();
            process_soroban_event_rows(
                ledger,
                closed_at,
                &[soroswap_swap(ledger, closed_at)],
                reg,
                assets,
                &mut out,
            );
            accumulate_ledger(
                out,
                closed_at,
                accs,
                buffers,
                ticks,
                &mut HashMap::new(),
                unresolved,
                &mut Vec::new(),
                &mut 0,
            );
        }

        // Ledger in minute M — nothing flushed yet (M is the current minute).
        step(
            100,
            MIN_M_A,
            &mut reg,
            &mut assets,
            &mut accs,
            &mut buffers,
            &mut ticks,
            &mut unresolved,
        );
        assert!(
            buffers.get("soroswap").is_none_or(|b| b.is_empty()),
            "minute M must stay open after the first ledger (no premature/partial write)"
        );

        // Second ledger, still minute M — merges into the same open candle.
        step(
            101,
            MIN_M_B,
            &mut reg,
            &mut assets,
            &mut accs,
            &mut buffers,
            &mut ticks,
            &mut unresolved,
        );
        assert!(
            buffers.get("soroswap").is_none_or(|b| b.is_empty()),
            "minute M must remain open across the (simulated) chunk boundary, not flushed partially"
        );

        // Ledger in minute M+1 — advances the clock, closing minute M.
        step(
            102,
            MIN_M_PLUS_1,
            &mut reg,
            &mut assets,
            &mut accs,
            &mut buffers,
            &mut ticks,
            &mut unresolved,
        );
        let flushed = buffers
            .get("soroswap")
            .expect("minute M closed and buffered");
        assert_eq!(
            flushed.len(),
            1,
            "the two same-minute ledgers must produce ONE candle, not two partials"
        );
        assert_eq!(
            flushed[0].trade_count, 2,
            "both swaps must be summed into minute M's candle (an undercount would show 1)"
        );
    }

    /// Task 0286 D1's fallback, as it stands after task 0304 removed the join.
    /// `application_order` is now a non-nullable column on the event row, so
    /// "BE does not cover this transaction" is no longer reachable and the
    /// found-marker is gone. The VALUE check is what survives, and it is the
    /// one that was always about corruption rather than coverage.
    #[test]
    fn a_negative_apply_order_falls_back_to_zero_and_is_counted() {
        assert_eq!(
            resolve_transaction_index(7),
            (7, false),
            "a real application_order is the transaction index, no fallback"
        );
        assert_eq!(
            resolve_transaction_index(0),
            (0, false),
            "transaction 0 of a ledger is a POSITION, not a fallback — the              ambiguity that made this need a marker died with the join"
        );
        assert_eq!(
            resolve_transaction_index(-1),
            (0, true),
            "a negative application_order cannot be a position; degrade, do not wrap"
        );
        assert_eq!(
            resolve_transaction_index(i16::MIN),
            (0, true),
            "the whole negative range degrades, not just -1"
        );
    }

    // ---- task 0242: a SAC leg is proven or skipped, never minted ----------

    const XCR_ISSUER: &str = "GBLJBHWVORDFI4J7CLBDRPECMYT3XO5S6GERXGC74VXOJMZPLI6ZU3S7";
    const XCR_SAC: &str = "CDJQXBQO5ICVQUPHZHW7SHOM56K2UNNPPAIXUUSA3XACEI6Q4JQLXNVI";

    fn xcr() -> prices_ingest_core::AssetIdentity {
        prices_ingest_core::AssetIdentity::Credit {
            code: "XCR".to_string(),
            issuer: XCR_ISSUER.to_string(),
        }
    }

    /// One XLM-SAC / XCR-SAC Soroswap swap through `accumulate_ledger`: the
    /// candles of its minute and the run's unproven list.
    fn xcr_swap(assets: &mut AssetRegistry) -> (Vec<OhlcvCandle>, Vec<String>) {
        let mut reg = Registries::new();
        reg.venue.insert(POOL.to_string(), Venue::Soroswap);
        reg.soroswap
            .register(POOL.to_string(), T0.to_string(), XCR_SAC.to_string());
        let mut accs = HashMap::new();
        let mut unproven = Vec::new();
        let mut out = LedgerSoroban::default();
        process_soroban_event_rows(
            100,
            1_700_000_000,
            &[soroswap_swap(100, 1_700_000_000)],
            &mut reg,
            assets,
            &mut out,
        );
        accumulate_ledger(
            out,
            1_700_000_000,
            &mut accs,
            &mut HashMap::new(),
            &mut HashMap::new(),
            &mut HashMap::new(),
            &mut Vec::new(),
            &mut unproven,
            &mut 0,
        );
        let candles = accs.values_mut().flat_map(|a| a.flush_all()).collect();
        (candles, unproven)
    }

    #[test]
    fn a_swap_on_an_unproven_sac_is_skipped_and_counted_and_a_proven_one_prices() {
        let candidates = || std::collections::HashSet::from([XCR_SAC.to_string()]);

        let mut assets = AssetRegistry::from_existing(vec![]);
        assert_eq!(assets.sac_address_of(&xcr()).as_deref(), Some(XCR_SAC));
        assets.set_sac_candidates(candidates());
        let (candles, unproven) = xcr_swap(&mut assets);
        assert!(candles.is_empty(), "no tick");
        assert_eq!(unproven, [XCR_SAC]);
        assert_eq!(assets.pending_new().count(), 0, "nothing interned");

        let mut assets = AssetRegistry::from_existing(vec![]);
        assets.set_sac_candidates(candidates());
        let proof = prices_ingest_core::SacProofRow {
            contract_id: XCR_SAC.to_string(),
            sep11: format!("XCR:{XCR_ISSUER}"),
        };
        assert_eq!(
            prices_ingest_core::apply_sac_proofs(&mut assets, &[proof]),
            (1, 0)
        );
        let (candles, unproven) = xcr_swap(&mut assets);
        assert!(unproven.is_empty());
        assert_eq!(candles.len(), 1, "one tick, one candle");
        assert_eq!(
            (&candles[0].base, &candles[0].quote),
            (&xcr(), &prices_ingest_core::AssetIdentity::Native)
        );
    }

    /// `execute` needs BE's and our tables, so no test runs it. It must arm the
    /// registry before its first chunk: without the preload every swap on a SAC
    /// whose classic is not in `assets` is skipped, and with the candidates gone
    /// too it would be minted again (task 0242 D1/D2). `sac_proof_it` runs the
    /// preload itself against real tables.
    #[test]
    fn execute_preloads_the_sac_resolver_before_the_first_chunk() {
        let src = include_str!("run.rs");
        let execute = &src[src.find("pub async fn execute(").unwrap()..];
        let preload = execute.find("preload_sac_resolver(").unwrap();
        let first_chunk = execute.find("stream_chunk(").unwrap();
        assert!(preload < first_chunk, "the preload runs before any chunk");
    }

    const COMET: &str = "CAS3FL6TLZKDGGSISDBWGGPXT3NRR4DYTZD7YOD3HMYO6LTJUVGRVEAM";
    const COMET_V1_1: &str = "CASYAKK3SHDN6S2E6IUOBVRXT3KKPVQCVQO4GNBDTVE6XZQQMW4UMIHE";

    /// Task 0300 D3a: the static pools never mask an unseeded `pool_registry`
    /// — the guard is about the table, and still fires on an empty one.
    #[test]
    fn an_empty_pool_registry_still_refuses_the_reprice() {
        assert!(matches!(
            reprice_registry(Registries::new()),
            Err(EventsBackfillError::EmptyPoolRegistry)
        ));
    }

    /// Task 0300 D3a: on a seeded table the reprice also reads the committed
    /// factory-less pools' events.
    #[test]
    fn a_seeded_reprice_also_reads_the_static_pools() {
        const AQUA: &str = "CDE57N6XTUPBKYYDGQMXX7E7SLNOLFY3JEQB4MULSMR2AKTSAENGX2HC";
        let mut loaded = Registries::new();
        loaded.venue.insert(AQUA.to_string(), Venue::Aquarius);

        let reg = reprice_registry(loaded).expect("a seeded table reprices");
        assert_eq!(reg.venue.len(), 1 + prices_ingest_core::STATIC_POOLS.len());
        assert_eq!(reg.venue.get(AQUA), Some(&Venue::Aquarius));
        assert_eq!(reg.venue.get(COMET), Some(&Venue::Comet));
        assert_eq!(reg.venue.get(COMET_V1_1), Some(&Venue::Comet));
    }

    // ---- task 0139: only new identities, and before their candles ----------

    /// Records every ordered write; fails the asset write on demand.
    #[derive(Default)]
    struct RecordingSink {
        calls: std::cell::RefCell<Vec<String>>,
        fail_assets: bool,
    }

    impl EmitSink for RecordingSink {
        async fn write_new_assets(
            &self,
            assets: &AssetRegistry,
        ) -> Result<(), EventsBackfillError> {
            if self.fail_assets {
                return Err(EventsBackfillError::InvalidChunkSize);
            }
            let n = assets.pending_new().count();
            self.calls.borrow_mut().push(format!("assets {n}"));
            Ok(())
        }
        async fn write_candles(
            &self,
            candles: &[OhlcvCandle],
            source: &str,
        ) -> Result<(), EventsBackfillError> {
            let n = candles.len();
            self.calls
                .borrow_mut()
                .push(format!("candles {source} {n}"));
            Ok(())
        }
    }

    /// One candle of a new pair, its two identities interned beside 1,000
    /// loaded ones.
    fn new_pair() -> (AssetRegistry, Vec<OhlcvCandle>) {
        let loaded = (0..1000)
            .map(|i| prices_ingest_core::AssetIdentity::Contract(format!("CLOADED{i}")))
            .collect();
        let mut assets = AssetRegistry::from_existing(loaded);
        let base = prices_ingest_core::AssetIdentity::Contract(T0.to_string());
        let quote = prices_ingest_core::AssetIdentity::Contract(T1.to_string());
        assets.intern(&base);
        assets.intern(&quote);
        let mut acc = CandleAccumulator::new();
        acc.merge(prices_ingest_core::TradeTick {
            ledger_sequence: 100,
            closed_at: 1_700_000_000,
            transaction_index: 0,
            operation_index: 0,
            claim_index: 0,
            base,
            quote,
            price: 2.into(),
            volume_base: 1.into(),
            volume_quote: 2.into(),
            price_forming: true,
        });
        (assets, acc.flush_all())
    }

    #[tokio::test]
    async fn only_new_identities_are_written_and_before_their_candles() {
        let sink = RecordingSink::default();
        let (mut assets, candles) = new_pair();
        let mut total = 0;
        for _ in 0..2 {
            emit_buffer(&sink, false, &candles, "soroswap", &mut assets, &mut total)
                .await
                .unwrap();
        }
        assert_eq!(
            *sink.calls.borrow(),
            ["assets 2", "candles soroswap 1", "candles soroswap 1"],
            "the 1,000 loaded identities are never re-emitted"
        );
        assert_eq!(assets.pending_new().count(), 0, "cleared after Ok");
        assert_eq!(total, 2);
    }

    #[tokio::test]
    async fn a_failed_asset_write_writes_no_candle_and_keeps_the_identities_pending() {
        let sink = RecordingSink {
            fail_assets: true,
            ..Default::default()
        };
        let (mut assets, candles) = new_pair();
        let emitted = emit_buffer(&sink, false, &candles, "soroswap", &mut assets, &mut 0).await;
        assert!(emitted.is_err());
        assert!(sink.calls.borrow().is_empty(), "no candle");
        assert_eq!(assets.pending_new().count(), 2, "retried by the next batch");
    }
}
