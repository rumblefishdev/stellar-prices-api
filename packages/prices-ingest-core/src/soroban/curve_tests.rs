//! Task 0369 — Curve StableSwap 2-coin pools as the AMM venue `curve`, pinned
//! end to end on REAL production payloads.
//!
//! Every fixture is a verbatim `topics_xdr` / `data_xdr` pair read from BE's
//! `default.soroban_events` on 2026-12-21, cited by ledger / transaction index
//! / operation / event index. Like `comet_tests`, a child module of `soroban`
//! so it reaches the private classification through `super::`.

use super::*;

const USDT0_USDC_POOL: &str = "CDBO7EYIJEORR5OFQ6S7CD53GLJXSQIKKABDIXDPGYRCINOXDHK35NJQ";
const THREE_COIN_POOL: &str = "CCCIPCJDDIGV7HAVUNAWHOLD3LGJ7N6OLS5RMGQXJFT2QBDNHMF2DKNI";
const USDT0_SAC: &str = "CBSJZEIO5C7KC2SF3MKSNXXJSW5G3VTNBX4ATMKUI3B2MR4JKM4R26YF";
const USDC_SAC: &str = "CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75";
/// USDT0's issuer, as its SAC's `name()` reports it.
const USDT0_ISSUER: &str = "GATISXX6BZ6NC7IKQBY37CJD4SOZL3CYZJWXEDG6JVIY4WBS6KXJHN6Q";
const FACTORY: &str = "CC2DWZ5RDSC5BZKEDQ5BABNUATX5EFJ4GCOENDXULEDVBHH2OKXFKYS5";
const CLOSED_AT: i64 = 1_700_000_000;

fn usdc() -> AssetIdentity {
    AssetIdentity::Credit {
        code: "USDC".to_string(),
        issuer: USDC_ISSUER.to_string(),
    }
}

fn usdt0() -> AssetIdentity {
    AssetIdentity::Credit {
        code: "USDT0".to_string(),
        issuer: USDT0_ISSUER.to_string(),
    }
}

fn seeded_assets() -> AssetRegistry {
    AssetRegistry::from_existing(vec![usdc(), usdt0()])
}

fn d(raw: i128) -> Decimal {
    Decimal::from_i128_with_scale(raw, 7)
}

fn event(
    contract: &str,
    ledger: u32,
    tx_index: u16,
    event_index: u32,
    topics: &str,
    data: &str,
) -> RawSorobanEvent {
    RawSorobanEvent {
        contract_id: contract.to_string(),
        transaction_id: format!("{ledger}:{tx_index}"),
        transaction_index: tx_index,
        ledger_sequence: ledger,
        event_index,
        topics: serde_json::from_str(topics).unwrap(),
        data: serde_json::from_str(data).unwrap(),
    }
}

fn run(
    ledger: u32,
    events: &[RawSorobanEvent],
    reg: &mut Registries,
    assets: &mut AssetRegistry,
) -> LedgerSoroban {
    let mut out = LedgerSoroban::default();
    process_soroban_event_rows(ledger, CLOSED_AT, events, reg, assets, &mut out);
    out
}

/// The factory's `plain_pool_deployed` for `CDBO7EYI…` — ledger 65,444,293,
/// tx idx 141, op 0, event 1.
fn deploy_usdt0_usdc() -> RawSorobanEvent {
    event(
        FACTORY,
        65_444_293,
        141,
        1,
        r#"[{"type":"sym","value":"plain_pool_deployed"},{"type":"address","value":"CDBO7EYIJEORR5OFQ6S7CD53GLJXSQIKKABDIXDPGYRCINOXDHK35NJQ"},{"type":"u32","value":1},{"type":"bytes","value":"oUt2BohNSkkxRWAMFTgFLvf706tQkwLAvlTb6wbJaYQ="}]"#,
        r#"{"type":"map","value":[{"key":{"type":"sym","value":"admin_fee"},"value":{"type":"i128","value":"5000000000"}},{"key":{"type":"sym","value":"coin_count"},"value":{"type":"u32","value":2}},{"key":{"type":"sym","value":"coin_decimals"},"value":{"type":"vec","value":[{"type":"u32","value":7},{"type":"u32","value":7}]}},{"key":{"type":"sym","value":"coins"},"value":{"type":"vec","value":[{"type":"address","value":"CBSJZEIO5C7KC2SF3MKSNXXJSW5G3VTNBX4ATMKUI3B2MR4JKM4R26YF"},{"type":"address","value":"CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75"}]}},{"key":{"type":"sym","value":"deployed_at"},"value":{"type":"u64","value":1794507507}},{"key":{"type":"sym","value":"deployer"},"value":{"type":"address","value":"GAZAA5GXBEFPTKSEZJJASWVLB7NA4D2NZL2RYCZOLWE4VEOQGJOI52VQ"}},{"key":{"type":"sym","value":"fee"},"value":{"type":"i128","value":"1000000"}},{"key":{"type":"sym","value":"implementation_index"},"value":{"type":"u32","value":0}},{"key":{"type":"sym","value":"min_locked_liquidity"},"value":{"type":"i128","value":"1000000"}},{"key":{"type":"sym","value":"name"},"value":{"type":"string","value":"USDT0 / USDC"}},{"key":{"type":"sym","value":"offpeg_fee_multiplier"},"value":{"type":"i128","value":"100000000000"}},{"key":{"type":"sym","value":"pool_index_within_coin_count"},"value":{"type":"u32","value":0}},{"key":{"type":"sym","value":"scaled_amplification"},"value":{"type":"i128","value":"100000"}},{"key":{"type":"sym","value":"symbol"},"value":{"type":"string","value":"USDT0USDC"}}]}"#,
    )
}

/// The factory's `plain_pool_deployed` for the 3-coin `CCCIPCJD…` — ledger
/// 65,080,640, tx idx 189, op 0, event 1.
fn deploy_three_coin() -> RawSorobanEvent {
    event(
        FACTORY,
        65_080_640,
        189,
        1,
        r#"[{"type":"sym","value":"plain_pool_deployed"},{"type":"address","value":"CCCIPCJDDIGV7HAVUNAWHOLD3LGJ7N6OLS5RMGQXJFT2QBDNHMF2DKNI"},{"type":"u32","value":0},{"type":"bytes","value":"TLvsjjYE2p+xEVlJynN/XCZkGptYCXS9N8CYDnGStjE="}]"#,
        r#"{"type":"map","value":[{"key":{"type":"sym","value":"admin_fee"},"value":{"type":"i128","value":"5000000000"}},{"key":{"type":"sym","value":"coin_count"},"value":{"type":"u32","value":3}},{"key":{"type":"sym","value":"coin_decimals"},"value":{"type":"vec","value":[{"type":"u32","value":7},{"type":"u32","value":7},{"type":"u32","value":7}]}},{"key":{"type":"sym","value":"coins"},"value":{"type":"vec","value":[{"type":"address","value":"CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75"},{"type":"address","value":"CBSJZEIO5C7KC2SF3MKSNXXJSW5G3VTNBX4ATMKUI3B2MR4JKM4R26YF"},{"type":"address","value":"CCCRWH6Q3FNP3I2I57BDLM5AFAT7O6OF6GKQOC6SSJNDAVRZ57SPHGU2"}]}},{"key":{"type":"sym","value":"deployed_at"},"value":{"type":"u64","value":1792688983}},{"key":{"type":"sym","value":"deployer"},"value":{"type":"address","value":"GB5AZQKFNV7TUR2BCCNW4J3ANMOFDQEEE3Z7MAI24CSZZLIDQORP4UHX"}},{"key":{"type":"sym","value":"fee"},"value":{"type":"i128","value":"1000000"}},{"key":{"type":"sym","value":"implementation_index"},"value":{"type":"u32","value":0}},{"key":{"type":"sym","value":"min_locked_liquidity"},"value":{"type":"i128","value":"1000000"}},{"key":{"type":"sym","value":"name"},"value":{"type":"string","value":"USDC / USDT0 / PYUSD"}},{"key":{"type":"sym","value":"offpeg_fee_multiplier"},"value":{"type":"i128","value":"100000000000"}},{"key":{"type":"sym","value":"pool_index_within_coin_count"},"value":{"type":"u32","value":0}},{"key":{"type":"sym","value":"scaled_amplification"},"value":{"type":"i128","value":"100000"}},{"key":{"type":"sym","value":"symbol"},"value":{"type":"string","value":"USD3"}}]}"#,
    )
}

/// `CDBO7EYI…` exchange — ledger 66,108,454, tx idx 433, op 0, event 10. Coin
/// 0 (USDT0) → 1 (USDC), 1,481,411 sold / 1,480,053 bought, fee 83.
fn usdt0_to_usdc() -> RawSorobanEvent {
    event(
        USDT0_USDC_POOL,
        66_108_454,
        433,
        10,
        r#"[{"type":"sym","value":"exchange"},{"type":"address","value":"CD5D72H4BGH5UNXUOPGCTK4WK5OJFJIK5UQLE4L3JLAPRUQYOACNFAVG"},{"type":"u32","value":0},{"type":"u32","value":1}]"#,
        r#"{"type":"map","value":[{"key":{"type":"sym","value":"admin_fee_cut"},"value":{"type":"i128","value":"41"}},{"key":{"type":"sym","value":"fee"},"value":{"type":"i128","value":"83"}},{"key":{"type":"sym","value":"post_state"},"value":{"type":"map","value":[{"key":{"type":"sym","value":"active_balances"},"value":{"type":"vec","value":[{"type":"i128","value":"10036368818803"},{"type":"i128","value":"4964730460801"}]}},{"key":{"type":"sym","value":"admin_balances"},"value":{"type":"vec","value":[{"type":"i128","value":"521808"},{"type":"i128","value":"132027209"}]}},{"key":{"type":"sym","value":"lp_supply"},"value":{"type":"i128","value":"7499997135654296371"}}]}},{"key":{"type":"sym","value":"receiver"},"value":{"type":"address","value":"CD5D72H4BGH5UNXUOPGCTK4WK5OJFJIK5UQLE4L3JLAPRUQYOACNFAVG"}},{"key":{"type":"sym","value":"receiver_muxed_id"},"value":{"type":"void","value":null}},{"key":{"type":"sym","value":"tokens_bought"},"value":{"type":"i128","value":"1480053"}},{"key":{"type":"sym","value":"tokens_sold"},"value":{"type":"i128","value":"1481411"}}]}"#,
    )
}

/// `CCCIPCJD…` exchange — ledger 66,067,339, tx idx 196, op 0, event 18. Coin
/// 2 (PYUSD) → 0 (USDC): a 3-coin pool, out of scope (task 0370).
fn three_coin_pyusd_to_usdc() -> RawSorobanEvent {
    event(
        THREE_COIN_POOL,
        66_067_339,
        196,
        18,
        r#"[{"type":"sym","value":"exchange"},{"type":"address","value":"CARVQXFP4JF5ELLXUMQ6DALR346YVGBMQOHB4ENA7SSVXAYABXLBDDC4"},{"type":"u32","value":2},{"type":"u32","value":0}]"#,
        r#"{"type":"map","value":[{"key":{"type":"sym","value":"admin_fee_cut"},"value":{"type":"i128","value":"1259"}},{"key":{"type":"sym","value":"fee"},"value":{"type":"i128","value":"2519"}},{"key":{"type":"sym","value":"post_state"},"value":{"type":"map","value":[{"key":{"type":"sym","value":"active_balances"},"value":{"type":"vec","value":[{"type":"i128","value":"128157099"},{"type":"i128","value":"274858418"},{"type":"i128","value":"225958321"}]}},{"key":{"type":"sym","value":"admin_balances"},"value":{"type":"vec","value":[{"type":"i128","value":"91911"},{"type":"i128","value":"59235"},{"type":"i128","value":"112169"}]}},{"key":{"type":"sym","value":"lp_supply"},"value":{"type":"i128","value":"62852239607321987986"}}]}},{"key":{"type":"sym","value":"receiver"},"value":{"type":"address","value":"CARVQXFP4JF5ELLXUMQ6DALR346YVGBMQOHB4ENA7SSVXAYABXLBDDC4"}},{"key":{"type":"sym","value":"receiver_muxed_id"},"value":{"type":"void","value":null}},{"key":{"type":"sym","value":"tokens_bought"},"value":{"type":"i128","value":"24204147"}},{"key":{"type":"sym","value":"tokens_sold"},"value":{"type":"i128","value":"24220716"}}]}"#,
    )
}

/// The tracer: the factory's deploy registers the pool with its coins in the
/// pool's order, and its exchange becomes a `"curve"` tick.
#[test]
fn a_deployed_two_coin_pool_exchange_becomes_a_curve_tick() {
    let mut reg = Registries::new();
    let mut assets = seeded_assets();
    run(65_444_293, &[deploy_usdt0_usdc()], &mut reg, &mut assets);
    assert_eq!(reg.venue.get(USDT0_USDC_POOL), Some(&Venue::Curve));
    let pair = reg.curve.lookup(USDT0_USDC_POOL).expect("coins learned");
    assert_eq!(
        (pair.token0.as_str(), pair.token1.as_str()),
        (USDT0_SAC, USDC_SAC)
    );

    let out = run(66_108_454, &[usdt0_to_usdc()], &mut reg, &mut assets);
    assert_eq!(out.amm_ticks.len(), 1, "one exchange, one tick");
    let (source, tick) = &out.amm_ticks[0];
    assert_eq!(*source, "curve");
    assert_eq!(tick.base, usdt0(), "USDT0 is the base");
    assert_eq!(tick.quote, usdc(), "USDC is the quote");
    assert_eq!(tick.price, d(1_480_053) / d(1_481_411));
    assert_eq!(tick.volume_base, d(1_481_411));
    assert_eq!(tick.volume_quote, d(1_480_053));
    assert_eq!(tick.transaction_index, 433);
    assert!(out.dispatch_errors.is_empty());
    assert!(out.unresolved.is_empty());
    assert!(out.unregistered_pool_events.is_empty());
}

/// A pool the registry lacks: its exchange is counted as an unregistered
/// `curve` pool event (task 0291's sensor) and recorded as unresolved.
#[test]
fn an_unregistered_two_coin_pool_is_counted_not_dropped_silently() {
    let mut reg = Registries::new();
    let mut assets = seeded_assets();
    let out = run(66_108_454, &[usdt0_to_usdc()], &mut reg, &mut assets);
    assert!(out.amm_ticks.is_empty());
    assert_eq!(out.unregistered_pool_events, vec![("curve", 1)]);
    assert_eq!(
        out.unregistered_pool_contracts,
        vec![USDT0_USDC_POOL.to_string()]
    );
    assert_eq!(out.unresolved.len(), 1);
}

/// Venue known (a `pool_registry` row) but its coins not loaded: the pair miss
/// task 0096 made loud must be loud for Curve too.
#[test]
fn a_curve_pool_without_its_coins_is_unresolved() {
    let mut reg = Registries::new();
    reg.venue.insert(USDT0_USDC_POOL.to_string(), Venue::Curve);
    let mut assets = seeded_assets();
    let out = run(66_108_454, &[usdt0_to_usdc()], &mut reg, &mut assets);
    assert!(out.amm_ticks.is_empty());
    assert_eq!(out.unresolved.len(), 1);
    assert_eq!(out.unresolved[0].contract_id, USDT0_USDC_POOL);
}

/// Out of scope until task 0370: the 3-coin pool is neither registered by its
/// deploy nor reported by its exchange, so it cannot trip the unresolved-pools
/// guard or the unregistered-pool alarm.
#[test]
fn the_three_coin_pool_is_ignored_end_to_end() {
    let mut reg = Registries::new();
    let mut assets = seeded_assets();
    run(65_080_640, &[deploy_three_coin()], &mut reg, &mut assets);
    assert!(reg.venue.is_empty(), "a 3-coin deploy learns nothing");

    let out = run(
        66_067_339,
        &[three_coin_pyusd_to_usdc()],
        &mut reg,
        &mut assets,
    );
    assert!(out.amm_ticks.is_empty());
    assert!(out.unresolved.is_empty());
    assert!(out.unregistered_pool_events.is_empty());
    assert!(out.dispatch_errors.is_empty());
}

/// The registry round-trips through `pool_registry`: a Curve row keeps its
/// coins, and one with blank coins loads its venue only.
#[test]
fn a_curve_pool_row_round_trips() {
    let mut reg = Registries::new();
    let mut assets = seeded_assets();
    run(65_444_293, &[deploy_usdt0_usdc()], &mut reg, &mut assets);
    let rows = reg.to_pool_rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].venue, "curve");
    assert_eq!(
        (rows[0].token0.as_str(), rows[0].token1.as_str()),
        (USDT0_SAC, USDC_SAC)
    );

    let mut loaded = Registries::new();
    loaded.load_pool_rows(&rows);
    assert_eq!(loaded.venue.get(USDT0_USDC_POOL), Some(&Venue::Curve));
    // The coins load in the pool's order: a flip would invert every tick, and
    // near 1.0 nobody would notice (review of #469).
    let pair = loaded.curve.lookup(USDT0_USDC_POOL).expect("coins loaded");
    assert_eq!(
        (pair.token0.as_str(), pair.token1.as_str()),
        (USDT0_SAC, USDC_SAC)
    );
    assert!(!loaded.sushiswap.contains(USDT0_USDC_POOL));

    let mut blank = rows[0].clone();
    blank.token0 = String::new();
    let mut partial = Registries::new();
    partial.load_pool_rows(&[blank]);
    assert_eq!(partial.venue.get(USDT0_USDC_POOL), Some(&Venue::Curve));
    assert!(!partial.curve.contains(USDT0_USDC_POOL));
}

/// A registered pool's exchange that names a coin the pool does not have is a
/// counted `curve` dispatch error, never a tick and never silence.
#[test]
fn a_bad_exchange_from_a_registered_pool_is_a_counted_dispatch_error() {
    let mut reg = Registries::new();
    let mut assets = seeded_assets();
    run(65_444_293, &[deploy_usdt0_usdc()], &mut reg, &mut assets);

    let mut bad = usdt0_to_usdc();
    bad.topics[3]["value"] = serde_json::json!(2);
    let out = run(66_108_454, &[bad], &mut reg, &mut assets);
    assert!(out.amm_ticks.is_empty());
    assert_eq!(out.dispatch_errors, vec![("curve", 1)]);
}

/// Review of #469: the real deploy payload from any contract but Curve's
/// factory registers nothing.
#[test]
fn a_deploy_from_another_contract_registers_nothing() {
    let mut reg = Registries::new();
    let mut assets = seeded_assets();
    let mut fake = deploy_usdt0_usdc();
    fake.contract_id = "CBFROBSJ00000000000000000000000000000000000000000000000".to_string();
    run(65_444_293, &[fake], &mut reg, &mut assets);
    assert!(reg.venue.is_empty());
}

/// Review of #469: a deploy never relabels or re-pairs a pool already
/// registered, whatever its venue.
#[test]
fn a_deploy_never_overwrites_a_registered_pool() {
    let mut assets = seeded_assets();

    // Already another venue's pool: it stays that venue's, unpaired by Curve.
    let mut reg = Registries::new();
    reg.venue
        .insert(USDT0_USDC_POOL.to_string(), Venue::Soroswap);
    run(65_444_293, &[deploy_usdt0_usdc()], &mut reg, &mut assets);
    assert_eq!(reg.venue.get(USDT0_USDC_POOL), Some(&Venue::Soroswap));
    assert!(!reg.curve.contains(USDT0_USDC_POOL));

    // Already a Curve pool: a second deploy naming it with swapped coins
    // (here, from the factory itself) leaves the first pair in place.
    let mut reg = Registries::new();
    run(65_444_293, &[deploy_usdt0_usdc()], &mut reg, &mut assets);
    let swapped = deploy_usdt0_usdc()
        .data
        .to_string()
        .replace(USDT0_SAC, "TMP")
        .replace(USDC_SAC, USDT0_SAC)
        .replace("TMP", USDC_SAC);
    let mut again = deploy_usdt0_usdc();
    again.data = serde_json::from_str(&swapped).unwrap();
    run(65_444_294, &[again], &mut reg, &mut assets);
    let pair = reg.curve.lookup(USDT0_USDC_POOL).unwrap();
    assert_eq!(
        (pair.token0.as_str(), pair.token1.as_str()),
        (USDT0_SAC, USDC_SAC)
    );
}
