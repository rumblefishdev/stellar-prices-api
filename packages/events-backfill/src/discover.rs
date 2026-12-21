//! `--discover-pools`: fill `prices.pool_registry` from the AMM factory events in
//! a ledger range, instead of repricing (task 0291).
//!
//! The reprice reads only the events of contracts already in the registry, so it
//! can never find a pool the registry is missing. This mode reads the factory
//! events themselves — Aquarius `add_pool`, Phoenix `create`, Soroswap
//! `new_pair`, SushiSwap V3 `pool_created` (task 0290) — and runs them through the same `learn_factory` the live
//! processor uses, so a row written here is the row live would have learned.
//! Only rows not already in the table are written; a re-run writes nothing.
//!
//! Besides factory events, it writes the committed factory-less pools
//! (`STATIC_POOLS`, task 0300) the table does not hold, whatever the ledger
//! range: they have no factory event to find.
//!
//! Needed once because the registry stopped growing when the history backfill
//! ended (2026-07-06), and the live processor did not persist what it learned
//! until task 0291. Also the check to run before a reprice that `DROP`s a
//! partition: a dry run reporting 0 new pools means the registry covers the
//! range.

use std::collections::{BTreeMap, HashMap};

use clickhouse::query::RowCursor;
use clickhouse::{Client, Row};
use prices_ingest_core::{OhlcvWriter, PoolRegistryRow, Registries, learn_factory_event};
use serde::Deserialize;
use serde_json::Value;
use tracing::{info, warn};

use crate::cli::Cli;
use crate::error::EventsBackfillError;
use crate::source::resolve_contract_ids;

/// One factory-event candidate. Only the payload matters to `learn_factory`,
/// which classifies by event shape, not by emitter.
#[derive(Debug, Row, Deserialize)]
pub struct FactoryEventRow {
    pub ledger_sequence: u32,
    /// BE's Int64 surrogate of the emitter (`soroban_contracts.id`). Only the
    /// Curve arm checks it, against [`curve_extractor::MAINNET_FACTORY`].
    pub contract_id: i64,
    pub topics_xdr: String,
    pub data_xdr: String,
}

/// The factory-event read for `[start, end]`, as text.
///
/// Filters are a superset of what `learn_factory` accepts. BE fills `signature`
/// only when topic[0] is a Symbol, and two of the four factories use Strings:
/// - Aquarius `add_pool`: Symbol topics, so `signature = 'add_pool'`;
/// - SushiSwap V3 `pool_created`: Symbol topics, so `signature = 'pool_created'`
///   (checked on production 2026-09-18). Every factory generation emits it, and
///   with no emitter filter one read learns the pools of all four;
/// - Curve StableSwap `plain_pool_deployed`: Symbol topics, so
///   `signature = 'plain_pool_deployed'`. Production holds five such rows on
///   2026-12-21: Curve's factory's four (from ledger 65,080,640) and one from
///   another contract (`CBFROBSJ…`, ledger 63,580,807, a 3-coin pool with no
///   `coin_count`). `learn_factory` keeps only 2-coin pools from Curve's
///   factory (task 0369), so the read selects the emitter too;
/// - Phoenix `create`/`liquidity_pool`: **String** topics, so `signature` is NULL
///   — a `signature`-only filter finds none of the 20 Phoenix pools;
/// - Soroswap `SoroswapFactory`/`new_pair`: String topics, the action in topic[1].
///
/// The NULL branch therefore matches topic values, as `learn_factory` does
/// (it reads the value whatever its type). No emitter filter — `learn_factory`
/// has none either. Measured on production 2026-09-17: 2-4 s per 320k-ledger
/// chunk.
///
/// No `FINAL`: an RMT double is the same event twice, and learning a pool twice
/// is a no-op.
pub(crate) fn factory_events_sql(start: u32, end: u32) -> String {
    format!(
        "SELECT \
            toUInt32(ledger_sequence) AS ledger_sequence, \
            contract_id, \
            topics_xdr, \
            data_xdr \
         FROM default.soroban_events \
         WHERE ledger_sequence BETWEEN {start} AND {end} \
           AND (signature IN ('add_pool', 'create', 'pool_created', 'plain_pool_deployed') \
                OR (signature IS NULL \
                    AND (JSONExtractString(topics_xdr, 1, 'value') IN ('add_pool', 'create') \
                         OR JSONExtractString(topics_xdr, 2, 'value') = 'new_pair'))) \
         ORDER BY ledger_sequence, transaction_index, event_index"
    )
}

fn stream_factory_events(
    client: &Client,
    start: u32,
    end: u32,
) -> Result<RowCursor<FactoryEventRow>, EventsBackfillError> {
    Ok(client
        .query(&factory_events_sql(start, end))
        .fetch::<FactoryEventRow>()?)
}

/// Feed one candidate through `learn_factory`. A payload that does not parse
/// is ignored, as in the reprice: it can only cost that one event.
///
/// `emitters` maps BE's surrogate ids back to strkeys for the factories whose
/// arm checks its emitter (Curve's); any other emitter is passed as `""`.
pub(crate) fn learn_from_row(
    row: &FactoryEventRow,
    emitters: &HashMap<i64, String>,
    reg: &mut Registries,
) {
    let topics = serde_json::from_str::<Value>(&row.topics_xdr).unwrap_or(Value::Null);
    let data = serde_json::from_str::<Value>(&row.data_xdr).unwrap_or(Value::Null);
    let emitter = emitters.get(&row.contract_id).map_or("", String::as_str);
    learn_factory_event(emitter, &topics, &data, reg);
}

fn snapshot(reg: &Registries) -> HashMap<String, PoolRegistryRow> {
    reg.to_pool_rows()
        .into_iter()
        .map(|row| (row.contract_id.clone(), row))
        .collect()
}

/// The registry to learn into, and the snapshot of what the table holds.
///
/// The snapshot is taken from the LOADED rows first, and the committed
/// factory-less pools (`STATIC_POOLS`, task 0300 D3b) are merged after it — so
/// a static pool the table lacks shows up in `pool_rows_unpersisted` and is
/// written exactly once, and one the table holds is not written again.
fn preload(mut loaded: Registries) -> (Registries, HashMap<String, PoolRegistryRow>) {
    let persisted = snapshot(&loaded);
    loaded.merge_static_pools();
    (loaded, persisted)
}

pub async fn execute(cli: &Cli, writer: &OhlcvWriter) -> Result<(), EventsBackfillError> {
    let (mut reg, persisted) = preload(writer.load_pool_registry().await?);
    info!(
        pools = persisted.len(),
        start = cli.start,
        end = cli.end,
        dry_run = cli.dry_run,
        "discover-pools: preloaded registry; reading factory events"
    );

    // The factories whose arm checks the emitter, by BE's surrogate id.
    let emitters = resolve_contract_ids(
        writer.client(),
        &[curve_extractor::MAINNET_FACTORY.to_string()],
    )
    .await?;
    if emitters.is_empty() {
        warn!(
            factory = curve_extractor::MAINNET_FACTORY,
            "discover-pools: Curve factory not in soroban_contracts; no Curve pool can be learned"
        );
    }

    let mut candidates: u64 = 0;
    let mut chunk_start = cli.start;
    loop {
        let chunk_end = chunk_start.saturating_add(cli.chunk_size - 1).min(cli.end);
        let mut cursor = stream_factory_events(writer.client(), chunk_start, chunk_end)?;
        while let Some(row) = cursor.next().await? {
            candidates += 1;
            learn_from_row(&row, &emitters, &mut reg);
        }
        if chunk_end >= cli.end {
            break;
        }
        chunk_start = chunk_end + 1;
    }

    let new_rows = reg.pool_rows_unpersisted(&persisted);
    let mut per_venue: BTreeMap<&str, u64> = BTreeMap::new();
    for row in &new_rows {
        *per_venue.entry(row.venue.as_str()).or_insert(0) += 1;
        let change = if persisted.contains_key(&row.contract_id) {
            "changed"
        } else {
            "new"
        };
        info!(
            contract_id = row.contract_id,
            venue = row.venue,
            token0 = row.token0,
            token1 = row.token1,
            change,
            "discover-pools: pool not in prices.pool_registry"
        );
    }
    info!(
        candidates,
        to_write = new_rows.len(),
        ?per_venue,
        "discover-pools: factory events read"
    );

    if cli.dry_run {
        info!("discover-pools: DRY RUN — nothing written");
        return Ok(());
    }
    writer.write_pool_rows(&new_rows).await?;
    info!(written = new_rows.len(), "discover-pools: done");
    Ok(())
}

#[cfg(test)]
mod tests {
    use extractors_core::Venue;

    use super::*;

    /// BE surrogate standing for Curve's factory in these tests.
    const CURVE_FACTORY_ID: i64 = 7;

    fn emitters() -> HashMap<i64, String> {
        HashMap::from([(
            CURVE_FACTORY_ID,
            curve_extractor::MAINNET_FACTORY.to_string(),
        )])
    }

    fn row(topics: &str, data: &str) -> FactoryEventRow {
        row_from(CURVE_FACTORY_ID, topics, data)
    }

    fn row_from(contract_id: i64, topics: &str, data: &str) -> FactoryEventRow {
        FactoryEventRow {
            ledger_sequence: 1,
            contract_id,
            topics_xdr: topics.to_string(),
            data_xdr: data.to_string(),
        }
    }

    // Real `default.soroban_events` payloads, production 2026-09-17.
    const NEW_PAIR_TOPICS: &str =
        r#"[{"type":"string","value":"SoroswapFactory"},{"type":"sym","value":"new_pair"}]"#;
    const NEW_PAIR_DATA: &str = r#"{"type":"map","value":[{"key":{"type":"sym","value":"new_pairs_length"},"value":{"type":"u32","value":202}},{"key":{"type":"sym","value":"pair"},"value":{"type":"address","value":"CAZ4Z273BBAAFL5NYNQJKEMZDQBRCPKAS4GOXDUFXPSE56M4ONBJUOVD"}},{"key":{"type":"sym","value":"token_0"},"value":{"type":"address","value":"CBLLEW7HD2RWATVSMLAGWM4G3WCHSHDJ25ALP4DI6LULV5TU35N2CIZA"}},{"key":{"type":"sym","value":"token_1"},"value":{"type":"address","value":"CBY4MSZXK5L4HDMJHDXQLNLOA5MM5BIGCHQYMRG7ZAFY34UNU4UXPEJJ"}}]}"#;
    const ADD_POOL_TOPICS: &str = r#"[{"type":"sym","value":"add_pool"},{"type":"vec","value":[{"type":"address","value":"CAUIKL3IYGMERDRUN6YSCLWVAKIFG5Q4YJHUKM4S4NJZQIA3BAS6OJPK"},{"type":"address","value":"CD25MNVTZDL4Y3XBCPCJXGXATV5WUHHOWMYFF4YBEGU5FCPGMYTVG5JY"}]}]"#;
    const ADD_POOL_DATA: &str = r#"{"type":"vec","value":[{"type":"address","value":"CDQ4OYM3RPLEWNZFVAJQGEYLSDMPHEZYMHVOQBKI767UWV5XV5ISAJE2"},{"type":"sym","value":"concentrated"},{"type":"bytes","value":"JPnJkcRKzzP/9fRAMcQDhdI13CEtc3noJLo9scNTcfM="},{"type":"vec","value":[{"type":"u32","value":10},{"type":"i32","value":20}]}]}"#;
    // Phoenix's topics are Strings, not Symbols — which is why BE's `signature`
    // is NULL for it (ledger 51,572,026).
    const CREATE_TOPICS: &str =
        r#"[{"type":"string","value":"create"},{"type":"string","value":"liquidity_pool"}]"#;
    const CREATE_DATA: &str =
        r#"{"type":"address","value":"CBHCRSVX3ZZ7EGTSYMKPEFGZNWRVCSESQR3UABET4MIW52N4EVU6BIZX"}"#;

    // SushiSwap V3's live factory `CD3KRKGD…GLYF`, ledger 64,116,662.
    const POOL_CREATED_TOPICS: &str = r#"[{"type":"sym","value":"pool_created"}]"#;
    const POOL_CREATED_DATA: &str = r#"{"type":"map","value":[{"key":{"type":"sym","value":"fee"},"value":{"type":"u32","value":500}},{"key":{"type":"sym","value":"pool_address"},"value":{"type":"address","value":"CBVHBZSZOS6KRDJ4D44FU2YLIENOVSSLM3UGKW6XQMVIFUAMWIWCVH2U"}},{"key":{"type":"sym","value":"sender"},"value":{"type":"address","value":"CD3KRKGDRVWPXVB3VXLUMQKMX6XZ6Q2H334IVZD4XXNAMKSRVQL5GLYF"}},{"key":{"type":"sym","value":"tick_spacing"},"value":{"type":"i32","value":10}},{"key":{"type":"sym","value":"token0"},"value":{"type":"address","value":"CBSJZEIO5C7KC2SF3MKSNXXJSW5G3VTNBX4ATMKUI3B2MR4JKM4R26YF"}},{"key":{"type":"sym","value":"token1"},"value":{"type":"address","value":"CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75"}}]}"#;

    #[test]
    fn learns_all_four_factory_shapes_from_real_payloads() {
        let mut reg = Registries::new();
        learn_from_row(&row(NEW_PAIR_TOPICS, NEW_PAIR_DATA), &emitters(), &mut reg);
        learn_from_row(&row(ADD_POOL_TOPICS, ADD_POOL_DATA), &emitters(), &mut reg);
        learn_from_row(&row(CREATE_TOPICS, CREATE_DATA), &emitters(), &mut reg);
        learn_from_row(
            &row(POOL_CREATED_TOPICS, POOL_CREATED_DATA),
            &emitters(),
            &mut reg,
        );

        let pair = "CAZ4Z273BBAAFL5NYNQJKEMZDQBRCPKAS4GOXDUFXPSE56M4ONBJUOVD";
        assert_eq!(reg.venue.get(pair), Some(&Venue::Soroswap));
        let p = reg.soroswap.lookup(pair).expect("pair tokens learned");
        assert_eq!(
            p.token0,
            "CBLLEW7HD2RWATVSMLAGWM4G3WCHSHDJ25ALP4DI6LULV5TU35N2CIZA"
        );
        assert_eq!(
            p.token1,
            "CBY4MSZXK5L4HDMJHDXQLNLOA5MM5BIGCHQYMRG7ZAFY34UNU4UXPEJJ"
        );
        assert_eq!(
            reg.venue
                .get("CDQ4OYM3RPLEWNZFVAJQGEYLSDMPHEZYMHVOQBKI767UWV5XV5ISAJE2"),
            Some(&Venue::Aquarius)
        );
        assert_eq!(
            reg.venue
                .get("CBHCRSVX3ZZ7EGTSYMKPEFGZNWRVCSESQR3UABET4MIW52N4EVU6BIZX"),
            Some(&Venue::Phoenix)
        );
        let pool = "CBVHBZSZOS6KRDJ4D44FU2YLIENOVSSLM3UGKW6XQMVIFUAMWIWCVH2U";
        assert_eq!(reg.venue.get(pool), Some(&Venue::Sushiswap));
        let p = reg.sushiswap.lookup(pool).expect("pool tokens learned");
        assert_eq!(
            p.token0,
            "CBSJZEIO5C7KC2SF3MKSNXXJSW5G3VTNBX4ATMKUI3B2MR4JKM4R26YF"
        );
        assert_eq!(
            p.token1,
            "CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75"
        );
    }

    /// Another protocol also emits `pool_created` (emitter `CBMBKXI7…Q227`,
    /// wasm `ED0D122C`, ledger 63,173,214): fixed-denomination pools with no
    /// token pair. The read selects it, so the learner must refuse it — a
    /// pool registered with empty tokens would price against asset "".
    #[test]
    fn a_pool_created_without_a_token_pair_learns_nothing() {
        let topics = r#"[{"type":"sym","value":"pool_created"},{"type":"address","value":"CAS3J7GYLGXMF6TDJBBYYSE3HQ6BBSMLNUQ34T6TZMYMW2EVH34XOWMA"}]"#;
        let data = r#"{"type":"map","value":[{"key":{"type":"sym","value":"denomination"},"value":{"type":"i128","value":"1000000"}},{"key":{"type":"sym","value":"generation"},"value":{"type":"u32","value":0}},{"key":{"type":"sym","value":"pool"},"value":{"type":"address","value":"CC2SYHPYVRQ24IS6BQVA5WUYWDR3GK46W5ADY2UASC2D4IH6J5AXSEQ5"}}]}"#;
        let mut reg = Registries::new();
        learn_from_row(&row(topics, data), &emitters(), &mut reg);
        assert!(reg.venue.is_empty());
    }

    #[test]
    fn a_new_sushiswap_pool_is_written_as_sushiswap() {
        let mut reg = Registries::new();
        let persisted = snapshot(&reg);
        learn_from_row(
            &row(POOL_CREATED_TOPICS, POOL_CREATED_DATA),
            &emitters(),
            &mut reg,
        );

        let rows = reg.pool_rows_unpersisted(&persisted);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].contract_id,
            "CBVHBZSZOS6KRDJ4D44FU2YLIENOVSSLM3UGKW6XQMVIFUAMWIWCVH2U"
        );
        assert_eq!(rows[0].venue, "sushiswap");
    }

    #[test]
    fn only_pools_missing_from_the_table_are_written() {
        // The Aquarius pool is already registered; the Soroswap pair is not.
        let mut reg = Registries::new();
        learn_from_row(&row(ADD_POOL_TOPICS, ADD_POOL_DATA), &emitters(), &mut reg);
        let persisted = snapshot(&reg);

        learn_from_row(&row(ADD_POOL_TOPICS, ADD_POOL_DATA), &emitters(), &mut reg);
        learn_from_row(&row(NEW_PAIR_TOPICS, NEW_PAIR_DATA), &emitters(), &mut reg);

        let rows = reg.pool_rows_unpersisted(&persisted);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].contract_id,
            "CAZ4Z273BBAAFL5NYNQJKEMZDQBRCPKAS4GOXDUFXPSE56M4ONBJUOVD"
        );
        assert_eq!(rows[0].venue, "soroswap");
    }

    const COMET: &str = "CAS3FL6TLZKDGGSISDBWGGPXT3NRR4DYTZD7YOD3HMYO6LTJUVGRVEAM";
    const COMET_V1_1: &str = "CASYAKK3SHDN6S2E6IUOBVRXT3KKPVQCVQO4GNBDTVE6XZQQMW4UMIHE";
    const BLNT_USDC: &str = "CDQMIKIHKA5UY3FQJ2UDTLNX3GOPD3GPNZWSPTOBVOHEUMQJQXOPC7Y3";
    const BLNT_XLM: &str = "CA5HX3D47PQZWC2E7VWXCKH4534P2NOJEOIXAWU47MI4QV2FQUYY3FLC";
    const BLND_USDC_SMALL: &str = "CCNDNFA7LEVUJRYWTSWVAA2ESZAKFO6MYOPI6E5AZT3V2UBP2MNV7QFZ";
    const COPYCAT_BLNT_XLM: &str = "CBFKHCZDHYOWGO6QQJ4MCDYGSNSVC7IZ5SSMLV5LWV5CJUJMT5AGLKI6";
    const COPYCAT_BLNT_USDC: &str = "CBGQHIZUV7SSZQ3MCMN7NETTDU3Z5MCQOGHJJTRD7UTQ7ZVXUGP7AKJJ";

    fn comet_row(id: &str) -> PoolRegistryRow {
        PoolRegistryRow {
            contract_id: id.to_string(),
            venue: "comet".to_string(),
            token0: String::new(),
            token1: String::new(),
            pool_type: 0,
            wasm_hash: String::new(),
        }
    }

    /// Task 0300 D3b: over an EMPTY table the factory-less Comet pools are the
    /// rows to write — whatever the range, since they have no factory event.
    #[test]
    fn a_static_pool_missing_from_the_table_is_written_once() {
        let (reg, persisted) = preload(Registries::new());
        assert_eq!(
            reg.pool_rows_unpersisted(&persisted),
            vec![
                comet_row(BLNT_XLM),
                comet_row(COMET),
                comet_row(COMET_V1_1),
                comet_row(COPYCAT_BLNT_XLM),
                comet_row(COPYCAT_BLNT_USDC),
                comet_row(BLND_USDC_SMALL),
                comet_row(BLNT_USDC),
            ]
        );
    }

    /// ...a table holding the five pools of tasks 0300/0334/0337 (production's
    /// state before 0345) writes only the two of task 0345, and a table holding
    /// all seven writes nothing.
    #[test]
    fn a_static_pool_already_in_the_table_is_not_rewritten() {
        let mut loaded = Registries::new();
        loaded.load_pool_rows(&[
            comet_row(COMET),
            comet_row(COMET_V1_1),
            comet_row(BLNT_USDC),
            comet_row(BLNT_XLM),
            comet_row(BLND_USDC_SMALL),
        ]);
        let (reg, persisted) = preload(loaded);
        assert_eq!(
            reg.pool_rows_unpersisted(&persisted),
            vec![comet_row(COPYCAT_BLNT_XLM), comet_row(COPYCAT_BLNT_USDC)]
        );

        let mut loaded = Registries::new();
        loaded.load_pool_rows(&[
            comet_row(COMET),
            comet_row(COMET_V1_1),
            comet_row(BLNT_USDC),
            comet_row(BLNT_XLM),
            comet_row(BLND_USDC_SMALL),
            comet_row(COPYCAT_BLNT_XLM),
            comet_row(COPYCAT_BLNT_USDC),
        ]);
        let (reg, persisted) = preload(loaded);
        assert!(reg.pool_rows_unpersisted(&persisted).is_empty());
    }

    /// Factory-learned pools and the static pool are written side by side.
    #[test]
    fn a_new_factory_pool_and_a_missing_static_pool_are_both_written() {
        let mut loaded = Registries::new();
        learn_from_row(
            &row(ADD_POOL_TOPICS, ADD_POOL_DATA),
            &emitters(),
            &mut loaded,
        );
        let (mut reg, persisted) = preload(loaded);
        learn_from_row(&row(NEW_PAIR_TOPICS, NEW_PAIR_DATA), &emitters(), &mut reg);

        let rows = reg.pool_rows_unpersisted(&persisted);
        let written: Vec<(&str, &str)> = rows
            .iter()
            .map(|r| (r.contract_id.as_str(), r.venue.as_str()))
            .collect();
        assert_eq!(
            written,
            vec![
                (BLNT_XLM, "comet"),
                (COMET, "comet"),
                (COMET_V1_1, "comet"),
                (
                    "CAZ4Z273BBAAFL5NYNQJKEMZDQBRCPKAS4GOXDUFXPSE56M4ONBJUOVD",
                    "soroswap"
                ),
                (COPYCAT_BLNT_XLM, "comet"),
                (COPYCAT_BLNT_USDC, "comet"),
                (BLND_USDC_SMALL, "comet"),
                (BLNT_USDC, "comet"),
            ]
        );
    }

    #[test]
    fn non_factory_and_unparseable_rows_learn_nothing() {
        let mut reg = Registries::new();
        // A Phoenix-style `create` that is not a liquidity pool (stake, etc.).
        learn_from_row(
            &row(
                r#"[{"type":"string","value":"create"},{"type":"string","value":"stake"}]"#,
                CREATE_DATA,
            ),
            &emitters(),
            &mut reg,
        );
        learn_from_row(&row("not json", "{"), &emitters(), &mut reg);
        assert!(reg.venue.is_empty());
    }

    // Curve's factory `CC2DWZ5R…`, `plain_pool_deployed` for the USDT0/USDC
    // pool (ledger 65,444,293, tx 141, event 1) and the 3-coin pool (ledger
    // 65,080,640), production rows of 2026-12-21 (task 0369).
    const CURVE_DEPLOY_TOPICS: &str = r#"[{"type":"sym","value":"plain_pool_deployed"},{"type":"address","value":"CDBO7EYIJEORR5OFQ6S7CD53GLJXSQIKKABDIXDPGYRCINOXDHK35NJQ"},{"type":"u32","value":1},{"type":"bytes","value":"oUt2BohNSkkxRWAMFTgFLvf706tQkwLAvlTb6wbJaYQ="}]"#;
    const CURVE_DEPLOY_DATA: &str = r#"{"type":"map","value":[{"key":{"type":"sym","value":"admin_fee"},"value":{"type":"i128","value":"5000000000"}},{"key":{"type":"sym","value":"coin_count"},"value":{"type":"u32","value":2}},{"key":{"type":"sym","value":"coin_decimals"},"value":{"type":"vec","value":[{"type":"u32","value":7},{"type":"u32","value":7}]}},{"key":{"type":"sym","value":"coins"},"value":{"type":"vec","value":[{"type":"address","value":"CBSJZEIO5C7KC2SF3MKSNXXJSW5G3VTNBX4ATMKUI3B2MR4JKM4R26YF"},{"type":"address","value":"CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75"}]}},{"key":{"type":"sym","value":"deployed_at"},"value":{"type":"u64","value":1794507507}},{"key":{"type":"sym","value":"deployer"},"value":{"type":"address","value":"GAZAA5GXBEFPTKSEZJJASWVLB7NA4D2NZL2RYCZOLWE4VEOQGJOI52VQ"}},{"key":{"type":"sym","value":"fee"},"value":{"type":"i128","value":"1000000"}},{"key":{"type":"sym","value":"implementation_index"},"value":{"type":"u32","value":0}},{"key":{"type":"sym","value":"min_locked_liquidity"},"value":{"type":"i128","value":"1000000"}},{"key":{"type":"sym","value":"name"},"value":{"type":"string","value":"USDT0 / USDC"}},{"key":{"type":"sym","value":"offpeg_fee_multiplier"},"value":{"type":"i128","value":"100000000000"}},{"key":{"type":"sym","value":"pool_index_within_coin_count"},"value":{"type":"u32","value":0}},{"key":{"type":"sym","value":"scaled_amplification"},"value":{"type":"i128","value":"100000"}},{"key":{"type":"sym","value":"symbol"},"value":{"type":"string","value":"USDT0USDC"}}]}"#;
    const CURVE_DEPLOY_3_TOPICS: &str = r#"[{"type":"sym","value":"plain_pool_deployed"},{"type":"address","value":"CCCIPCJDDIGV7HAVUNAWHOLD3LGJ7N6OLS5RMGQXJFT2QBDNHMF2DKNI"},{"type":"u32","value":0},{"type":"bytes","value":"TLvsjjYE2p+xEVlJynN/XCZkGptYCXS9N8CYDnGStjE="}]"#;
    const CURVE_DEPLOY_3_DATA: &str = r#"{"type":"map","value":[{"key":{"type":"sym","value":"admin_fee"},"value":{"type":"i128","value":"5000000000"}},{"key":{"type":"sym","value":"coin_count"},"value":{"type":"u32","value":3}},{"key":{"type":"sym","value":"coin_decimals"},"value":{"type":"vec","value":[{"type":"u32","value":7},{"type":"u32","value":7},{"type":"u32","value":7}]}},{"key":{"type":"sym","value":"coins"},"value":{"type":"vec","value":[{"type":"address","value":"CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75"},{"type":"address","value":"CBSJZEIO5C7KC2SF3MKSNXXJSW5G3VTNBX4ATMKUI3B2MR4JKM4R26YF"},{"type":"address","value":"CCCRWH6Q3FNP3I2I57BDLM5AFAT7O6OF6GKQOC6SSJNDAVRZ57SPHGU2"}]}},{"key":{"type":"sym","value":"deployed_at"},"value":{"type":"u64","value":1792688983}},{"key":{"type":"sym","value":"deployer"},"value":{"type":"address","value":"GB5AZQKFNV7TUR2BCCNW4J3ANMOFDQEEE3Z7MAI24CSZZLIDQORP4UHX"}},{"key":{"type":"sym","value":"fee"},"value":{"type":"i128","value":"1000000"}},{"key":{"type":"sym","value":"implementation_index"},"value":{"type":"u32","value":0}},{"key":{"type":"sym","value":"min_locked_liquidity"},"value":{"type":"i128","value":"1000000"}},{"key":{"type":"sym","value":"name"},"value":{"type":"string","value":"USDC / USDT0 / PYUSD"}},{"key":{"type":"sym","value":"offpeg_fee_multiplier"},"value":{"type":"i128","value":"100000000000"}},{"key":{"type":"sym","value":"pool_index_within_coin_count"},"value":{"type":"u32","value":0}},{"key":{"type":"sym","value":"scaled_amplification"},"value":{"type":"i128","value":"100000"}},{"key":{"type":"sym","value":"symbol"},"value":{"type":"string","value":"USD3"}}]}"#;

    #[test]
    fn a_curve_two_coin_deploy_is_learned_and_written_as_curve() {
        let mut reg = Registries::new();
        let persisted = snapshot(&reg);
        learn_from_row(
            &row(CURVE_DEPLOY_TOPICS, CURVE_DEPLOY_DATA),
            &emitters(),
            &mut reg,
        );

        let pool = "CDBO7EYIJEORR5OFQ6S7CD53GLJXSQIKKABDIXDPGYRCINOXDHK35NJQ";
        assert_eq!(reg.venue.get(pool), Some(&Venue::Curve));
        let p = reg.curve.lookup(pool).expect("pool coins learned");
        // The pool's own order: coin 0 is USDT0, coin 1 USDC.
        assert_eq!(
            (p.token0.as_str(), p.token1.as_str()),
            (
                "CBSJZEIO5C7KC2SF3MKSNXXJSW5G3VTNBX4ATMKUI3B2MR4JKM4R26YF",
                "CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75"
            )
        );
        assert!(reg.sushiswap.lookup(pool).is_none());

        let rows = reg.pool_rows_unpersisted(&persisted);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].venue, "curve");
        assert_eq!(
            rows[0].token0,
            "CBSJZEIO5C7KC2SF3MKSNXXJSW5G3VTNBX4ATMKUI3B2MR4JKM4R26YF"
        );
    }

    /// Out of scope until task 0370: a 3-coin pool must not be registered
    /// with two of its three coins.
    #[test]
    fn a_curve_three_coin_deploy_learns_nothing() {
        let mut reg = Registries::new();
        learn_from_row(
            &row(CURVE_DEPLOY_3_TOPICS, CURVE_DEPLOY_3_DATA),
            &emitters(),
            &mut reg,
        );
        assert!(reg.venue.is_empty());
    }

    /// Review of #469: a real deploy payload from any contract but Curve's
    /// factory (an unknown surrogate id resolves to no emitter) learns nothing.
    #[test]
    fn a_curve_deploy_from_another_contract_learns_nothing() {
        let mut reg = Registries::new();
        learn_from_row(
            &row_from(8, CURVE_DEPLOY_TOPICS, CURVE_DEPLOY_DATA),
            &emitters(),
            &mut reg,
        );
        assert!(reg.venue.is_empty());
    }

    /// The read selects the emitter's surrogate in the position the row
    /// struct expects (RowBinary frames by position).
    #[test]
    fn the_read_selects_the_emitter_second() {
        let sql = factory_events_sql(1, 2);
        let sql = sql.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(sql.contains(
            "SELECT toUInt32(ledger_sequence) AS ledger_sequence, contract_id, topics_xdr, data_xdr FROM"
        ));
    }

    #[test]
    fn the_read_matches_every_shape_learn_factory_accepts() {
        let sql = factory_events_sql(63_000_000, 63_319_999);
        assert!(sql.contains("ledger_sequence BETWEEN 63000000 AND 63319999"));
        let sql = sql.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(sql.contains(
            "signature IN ('add_pool', 'create', 'pool_created', 'plain_pool_deployed')"
        ));
        // String-topic factories leave `signature` NULL: Phoenix's action is in
        // topic[0], Soroswap's in topic[1] (1-based indexes 1 and 2).
        assert!(sql.contains(
            "signature IS NULL AND (JSONExtractString(topics_xdr, 1, 'value') IN ('add_pool', 'create') \
             OR JSONExtractString(topics_xdr, 2, 'value') = 'new_pair')"
        ));
        // No SETTINGS — the read runs under readonly=1 (see source.rs).
        assert!(!sql.contains("SETTINGS"));
    }
}
