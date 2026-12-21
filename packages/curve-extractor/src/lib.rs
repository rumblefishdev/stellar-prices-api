//! Curve StableSwap pool exchange extractor (task 0369).
//!
//! Curve launched StableSwap on Stellar mainnet on 2026-10-29. Its one mainnet
//! factory is `CC2DWZ5RDSC5BZKEDQ5BABNUATX5EFJ4GCOENDXULEDVBHH2OKXFKYS5`
//! (confirmed from Curve's own app config). A pool emits ONE event per trade:
//!
//!   topics = [ Symbol("exchange"), Address(buyer),
//!              U32(input_coin_index), U32(output_coin_index) ]
//!   data   = Map { admin_fee_cut, fee: I128 (output-coin units),
//!                  post_state: Map { active_balances: Vec<I128> (one per coin),
//!                                    admin_balances, lp_supply },
//!                  receiver, receiver_muxed_id,
//!                  tokens_bought: I128 (output coin, after the fee),
//!                  tokens_sold:   I128 (input coin) }
//!
//! The event names the traded coins by INDEX, not by address, so a pool's coin
//! list is needed to price it. That list comes from the factory's
//! `plain_pool_deployed` event ([`two_coin_pool_from_deploy`]).
//!
//! **2-coin pools only** (task 0369 scope, decided by the operator): coin 0 and
//! coin 1 are the pool's `token0` and `token1`, in the pool's own order, so
//! the venue reuses the pair registry ([`TokenPair`]) with no schema change. A
//! pool can hold more coins (one 3-coin pool exists); those are out of scope
//! until task 0370, and every predicate here rejects them by the length of
//! `post_state.active_balances` or of the deploy event's `coins`.
//!
//! The pool's other events (`add_liquidity`, `remove_liquidity*`, `mint`,
//! `burn`, …) are liquidity, not trades, and are skipped.

/// Curve's one mainnet StableSwap factory, the only contract whose
/// `plain_pool_deployed` registers a pool. Any contract can emit an event of
/// that name and shape; trusting the shape alone would let one register a pool
/// of its own, at any price (task 0369 review).
pub const MAINNET_FACTORY: &str = "CC2DWZ5RDSC5BZKEDQ5BABNUATX5EFJ4GCOENDXULEDVBHH2OKXFKYS5";

use extractors_core::{
    ExtractError, ExtractResult, SorobanEventRow, SwapExtractor, TaggedValue, TradeRow, Venue,
};
use soroswap_extractor::TokenPair;

/// The Symbol/String value of topic `i`. [`TaggedValue::as_str`] also answers
/// for an Address, which must never pass for an event name.
fn topic_name(topics: &[TaggedValue], i: usize) -> Option<&str> {
    match topics.get(i)? {
        TaggedValue::Symbol(s) | TaggedValue::String(s) => Some(s),
        _ => None,
    }
}

fn map_get<'a>(value: &'a TaggedValue, key: &str) -> Option<&'a TaggedValue> {
    let TaggedValue::Map(map) = value else {
        return None;
    };
    map.iter()
        .find(|(k, _)| k.as_str() == Some(key))
        .map(|(_, v)| v)
}

/// The number of coins the pool held after this exchange, from
/// `post_state.active_balances`.
fn coin_count(row: &SorobanEventRow) -> Option<usize> {
    match map_get(map_get(&row.data, "post_state")?, "active_balances")? {
        TaggedValue::Vec(balances) => Some(balances.len()),
        _ => None,
    }
}

/// Whether `row` is a 2-coin Curve pool's `exchange`: topic 0 is `"exchange"`,
/// topic 1 the buyer's Address, topics 2 and 3 the coin indexes, the data
/// carries `tokens_sold` and `tokens_bought`, and `post_state.active_balances`
/// holds exactly two balances.
///
/// The ONE predicate for this shape: `dispatch` decodes exactly these rows, and
/// `prices-ingest-core`'s dispatch-error, unresolved and unregistered-pool
/// sensors count exactly these rows, so what is priced and what is counted
/// cannot drift. A 3-coin pool's exchange fails it, so that unindexed pool
/// is not reported as a gap (task 0369 scope).
pub fn is_two_coin_exchange(row: &SorobanEventRow) -> bool {
    topic_name(&row.topics, 0) == Some("exchange")
        && row
            .topics
            .get(1)
            .and_then(TaggedValue::as_address)
            .is_some()
        && row.topics.get(2).and_then(TaggedValue::as_i128).is_some()
        && row.topics.get(3).and_then(TaggedValue::as_i128).is_some()
        && map_get(&row.data, "tokens_sold").is_some()
        && map_get(&row.data, "tokens_bought").is_some()
        && coin_count(row) == Some(2)
}

/// The pool and its two coins, in the pool's order, from the factory's
/// `plain_pool_deployed` event, or `None` for any other event and for a pool
/// of another coin count:
///
///   topics = [ Symbol("plain_pool_deployed"), Address(pool), U32(pool_index),
///              Bytes(wasm_hash) ]
///   data   = Map { coin_count: U32, coins: Vec<Address>, coin_decimals, … }
///
/// Shape only: the caller checks the emitter is [`MAINNET_FACTORY`] (any
/// contract can emit an event of this name). `coin_count` and `coins` must
/// both say two, so a differently shaped event of the same name cannot
/// register a pool with empty or wrong tokens.
pub fn two_coin_pool_from_deploy(
    topics: &[TaggedValue],
    data: &TaggedValue,
) -> Option<(String, TokenPair)> {
    if topic_name(topics, 0) != Some("plain_pool_deployed") {
        return None;
    }
    let pool = topics.get(1)?.as_address()?.to_string();
    if map_get(data, "coin_count")?.as_i128()? != 2 {
        return None;
    }
    let TaggedValue::Vec(coins) = map_get(data, "coins")? else {
        return None;
    };
    let [token0, token1] = coins.as_slice() else {
        return None;
    };
    Some((
        pool,
        TokenPair {
            token0: token0.as_address()?.to_string(),
            token1: token1.as_address()?.to_string(),
        },
    ))
}

/// Extracts the exchanges of one 2-coin Curve pool, with its coins resolved.
pub struct CurveExchangeExtractor<'a> {
    pub pair: &'a TokenPair,
}

impl<'a> CurveExchangeExtractor<'a> {
    pub fn new(pair: &'a TokenPair) -> Self {
        Self { pair }
    }

    fn token(&self, row: &SorobanEventRow, topic: usize) -> Result<String, ExtractError> {
        match row.topics.get(topic).and_then(TaggedValue::as_i128) {
            Some(0) => Ok(self.pair.token0.clone()),
            Some(1) => Ok(self.pair.token1.clone()),
            _ => Err(ExtractError::UnexpectedTopicShape(row.event_index)),
        }
    }

    /// Decode one exchange row into a [`TradeRow`].
    fn extract_one(&self, row: &SorobanEventRow) -> Result<TradeRow, ExtractError> {
        let token_in = self.token(row, 2)?;
        let token_out = self.token(row, 3)?;
        if token_in == token_out {
            // Both indexes name the same coin: not a trade this pool can make.
            return Err(ExtractError::UnexpectedTopicShape(row.event_index));
        }
        // A trade moves a positive amount each way. Anything else is an error,
        // so it is counted as a dispatch error instead of becoming a tick. That
        // includes 0: the typed-JSON conversion reads an unparseable i128
        // string as 0, and without this check it would be dropped silently.
        let amount = |key: &str| {
            let value = map_get(&row.data, key)
                .and_then(TaggedValue::as_i128)
                .ok_or_else(|| ExtractError::MissingField(key.to_string()))?;
            if value <= 0 {
                return Err(ExtractError::NonPositiveAmount {
                    field: key.to_string(),
                    value,
                });
            }
            Ok(value)
        };

        Ok(TradeRow {
            venue: Venue::Curve,
            contract_id: row.contract_id.clone(),
            transaction_id: row.transaction_id.clone(),
            ledger_sequence: row.ledger_sequence,
            first_event_index: row.event_index,
            token_in,
            token_out,
            amount_in: amount("tokens_sold")?,
            // What the receiver got: the fee is already taken out of it.
            amount_out: amount("tokens_bought")?,
            fee: map_get(&row.data, "fee").and_then(TaggedValue::as_i128),
            trader: row
                .topics
                .get(1)
                .and_then(TaggedValue::as_address)
                .map(String::from),
        })
    }
}

impl SwapExtractor for CurveExchangeExtractor<'_> {
    /// A group is the events of one (transaction, contract). Every 2-coin
    /// `exchange` in it is decoded independently; every other row is skipped.
    /// A malformed exchange fails the whole group, as Comet and Aquarius do.
    fn extract(&self, rows: &[SorobanEventRow]) -> Result<ExtractResult, ExtractError> {
        if rows.is_empty() {
            return Err(ExtractError::InsufficientRows {
                expected: 1,
                actual: 0,
            });
        }

        let trades = rows
            .iter()
            .filter(|row| is_two_coin_exchange(row))
            .map(|row| self.extract_one(row))
            .collect::<Result<Vec<_>, _>>()?;

        Ok(ExtractResult {
            rows_consumed: rows.len(),
            trades,
        })
    }
}

/// Rows shaped like production's, for this crate's tests and its callers'
/// (task 0369). The fields the decoder reads (topics, `tokens_sold`,
/// `tokens_bought`, `fee`, the balances' count, the deploy's `coin_count` and
/// `coins`) carry the real values; the rest are trimmed. The verbatim rows are
/// in `prices-ingest-core`'s `curve_tests`. Behind the `test-fixtures`
/// feature, as Phoenix's, so they stay out of production binaries.
#[cfg(any(test, feature = "test-fixtures"))]
pub mod test_fixtures {
    use extractors_core::{SorobanEventRow, TaggedValue};

    /// The USDT0/USDC pool, factory pool index 1, ~$1.5M on 2026-12-21.
    pub const USDT0_USDC_POOL: &str = "CDBO7EYIJEORR5OFQ6S7CD53GLJXSQIKKABDIXDPGYRCINOXDHK35NJQ";
    /// The USDC/USDT0/PYUSD pool, factory pool index 0: 3 coins, out of scope.
    pub const THREE_COIN_POOL: &str = "CCCIPCJDDIGV7HAVUNAWHOLD3LGJ7N6OLS5RMGQXJFT2QBDNHMF2DKNI";
    pub const USDT0: &str = "CBSJZEIO5C7KC2SF3MKSNXXJSW5G3VTNBX4ATMKUI3B2MR4JKM4R26YF";
    pub const USDC: &str = "CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75";
    pub const PYUSD: &str = "CCCRWH6Q3FNP3I2I57BDLM5AFAT7O6OF6GKQOC6SSJNDAVRZ57SPHGU2";
    /// The buyer and receiver of the `CDBO7EYI…` sample exchange.
    pub const ARB_BOT: &str = "CD5D72H4BGH5UNXUOPGCTK4WK5OJFJIK5UQLE4L3JLAPRUQYOACNFAVG";

    fn sym(s: &str) -> TaggedValue {
        TaggedValue::Symbol(s.to_string())
    }

    fn addr(s: &str) -> TaggedValue {
        TaggedValue::Address(s.to_string())
    }

    fn i(v: i128) -> TaggedValue {
        TaggedValue::I128(v)
    }

    /// An `exchange` with BE's key order and the given balances.
    fn exchange(
        pool: &str,
        ledger: u64,
        event_index: u32,
        buyer: &str,
        indexes: (i128, i128),
        sold_bought_fee: (i128, i128, i128),
        active_balances: &[i128],
    ) -> SorobanEventRow {
        SorobanEventRow {
            contract_id: pool.to_string(),
            transaction_id: format!("{ledger}:{event_index}"),
            ledger_sequence: ledger,
            event_index,
            topics: vec![sym("exchange"), addr(buyer), i(indexes.0), i(indexes.1)],
            data: TaggedValue::Map(vec![
                (sym("admin_fee_cut"), i(sold_bought_fee.2 / 2)),
                (sym("fee"), i(sold_bought_fee.2)),
                (
                    sym("post_state"),
                    TaggedValue::Map(vec![
                        (
                            sym("active_balances"),
                            TaggedValue::Vec(active_balances.iter().copied().map(i).collect()),
                        ),
                        (
                            sym("admin_balances"),
                            TaggedValue::Vec(active_balances.iter().map(|_| i(0)).collect()),
                        ),
                        (sym("lp_supply"), i(1)),
                    ]),
                ),
                (sym("receiver"), addr(buyer)),
                (sym("receiver_muxed_id"), TaggedValue::Null),
                (sym("tokens_bought"), i(sold_bought_fee.1)),
                (sym("tokens_sold"), i(sold_bought_fee.0)),
            ]),
        }
    }

    /// `CDBO7EYI…`, ledger 66,108,454, tx 433, event 10 (an arbitrage through
    /// Soroswap, Curve and Aquarius): coin 0 → 1, sold 1,481,411 USDT0,
    /// bought 1,480,053 USDC, fee 83 (admin cut 41).
    pub fn usdt0_to_usdc() -> SorobanEventRow {
        exchange(
            USDT0_USDC_POOL,
            66_108_454,
            10,
            ARB_BOT,
            (0, 1),
            (1_481_411, 1_480_053, 83),
            &[10_036_368_818_803, 4_964_730_460_801],
        )
    }

    /// `CCCIPCJD…`, ledger 66,067,339, tx 196, event 18: coin 2 (PYUSD) → 0
    /// (USDC), sold 24,220,716, bought 24,204,147, fee 2,519. Three balances:
    /// out of scope.
    pub fn three_coin_pyusd_to_usdc() -> SorobanEventRow {
        exchange(
            THREE_COIN_POOL,
            66_067_339,
            18,
            "CARVQXFP4JF5ELLXUMQ6DALR346YVGBMQOHB4ENA7SSVXAYABXLBDDC4",
            (2, 0),
            (24_220_716, 24_204_147, 2_519),
            &[128_157_099, 274_858_418, 225_958_321],
        )
    }

    /// The factory's `plain_pool_deployed` for `CDBO7EYI…` (ledger 65,444,293,
    /// tx 141, event 1), as `learn_factory` sees it after `json_to_tagged`.
    pub fn deploy_usdt0_usdc() -> (Vec<TaggedValue>, TaggedValue) {
        deploy(USDT0_USDC_POOL, 1, &[USDT0, USDC])
    }

    /// The factory's `plain_pool_deployed` for the 3-coin pool (index 0).
    pub fn deploy_three_coin() -> (Vec<TaggedValue>, TaggedValue) {
        deploy(THREE_COIN_POOL, 0, &[USDC, USDT0, PYUSD])
    }

    fn deploy(pool: &str, index: i128, coins: &[&str]) -> (Vec<TaggedValue>, TaggedValue) {
        (
            // topic 3 is Bytes(wasm_hash), which `json_to_tagged` reads as Null.
            vec![
                sym("plain_pool_deployed"),
                addr(pool),
                i(index),
                TaggedValue::Null,
            ],
            TaggedValue::Map(vec![
                (sym("admin_fee"), i(5_000_000_000)),
                (sym("coin_count"), i(coins.len() as i128)),
                (
                    sym("coin_decimals"),
                    TaggedValue::Vec(coins.iter().map(|_| i(7)).collect()),
                ),
                (
                    sym("coins"),
                    TaggedValue::Vec(coins.iter().map(|c| addr(c)).collect()),
                ),
                (sym("deployed_at"), i(1_794_507_507)),
                (
                    sym("deployer"),
                    addr("GAZAA5GXBEFPTKSEZJJASWVLB7NA4D2NZL2RYCZOLWE4VEOQGJOI52VQ"),
                ),
                (sym("fee"), i(1_000_000)),
                (sym("name"), TaggedValue::String("USDT0 / USDC".into())),
                (sym("scaled_amplification"), i(100_000)),
            ]),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::test_fixtures::*;
    use super::*;

    fn pair() -> TokenPair {
        TokenPair {
            token0: USDT0.into(),
            token1: USDC.into(),
        }
    }

    #[test]
    fn decodes_a_real_exchange_by_coin_index() {
        let pair = pair();
        let result = CurveExchangeExtractor::new(&pair)
            .extract(&[usdt0_to_usdc()])
            .unwrap();
        assert_eq!(result.trades.len(), 1);
        let t = &result.trades[0];
        assert_eq!(t.venue, Venue::Curve);
        assert_eq!(t.contract_id, USDT0_USDC_POOL);
        assert_eq!(t.ledger_sequence, 66_108_454);
        assert_eq!(t.first_event_index, 10);
        assert_eq!((t.token_in.as_str(), t.token_out.as_str()), (USDT0, USDC));
        assert_eq!((t.amount_in, t.amount_out), (1_481_411, 1_480_053));
        assert_eq!(t.fee, Some(83));
        assert_eq!(t.trader.as_deref(), Some(ARB_BOT));
    }

    #[test]
    fn the_reverse_direction_swaps_the_tokens() {
        let mut row = usdt0_to_usdc();
        row.topics[2] = TaggedValue::I128(1);
        row.topics[3] = TaggedValue::I128(0);
        let pair = pair();
        let t = &CurveExchangeExtractor::new(&pair)
            .extract(&[row])
            .unwrap()
            .trades[0];
        assert_eq!((t.token_in.as_str(), t.token_out.as_str()), (USDC, USDT0));
    }

    #[test]
    fn liquidity_events_are_skipped() {
        let mut add = usdt0_to_usdc();
        add.topics = vec![
            TaggedValue::Symbol("add_liquidity".into()),
            TaggedValue::Address(ARB_BOT.into()),
        ];
        let pair = pair();
        let result = CurveExchangeExtractor::new(&pair)
            .extract(&[add, usdt0_to_usdc()])
            .unwrap();
        assert_eq!(result.trades.len(), 1);
        assert_eq!(result.rows_consumed, 2);
    }

    #[test]
    fn a_three_coin_exchange_is_not_a_two_coin_exchange() {
        assert!(is_two_coin_exchange(&usdt0_to_usdc()));
        assert!(!is_two_coin_exchange(&three_coin_pyusd_to_usdc()));
        // Not even through the extractor: no trade, no error.
        let pair = pair();
        let result = CurveExchangeExtractor::new(&pair)
            .extract(&[three_coin_pyusd_to_usdc()])
            .unwrap();
        assert!(result.trades.is_empty());
    }

    #[test]
    fn an_address_topic_named_exchange_is_not_an_exchange() {
        let mut row = usdt0_to_usdc();
        row.topics[0] = TaggedValue::Address("exchange".into());
        assert!(!is_two_coin_exchange(&row));
    }

    #[test]
    fn a_zero_amount_is_an_error_not_a_trade() {
        let mut row = usdt0_to_usdc();
        let TaggedValue::Map(map) = &mut row.data else {
            unreachable!()
        };
        for (k, v) in map.iter_mut() {
            if k.as_str() == Some("tokens_bought") {
                *v = TaggedValue::I128(0);
            }
        }
        let pair = pair();
        let err = CurveExchangeExtractor::new(&pair)
            .extract(&[row])
            .unwrap_err();
        assert!(
            matches!(err, ExtractError::NonPositiveAmount { .. }),
            "{err}"
        );
    }

    #[test]
    fn the_same_coin_on_both_sides_is_an_error() {
        let mut row = usdt0_to_usdc();
        row.topics[3] = TaggedValue::I128(0);
        let pair = pair();
        assert!(CurveExchangeExtractor::new(&pair).extract(&[row]).is_err());
    }

    #[test]
    fn a_two_coin_deploy_yields_the_pool_and_its_coins_in_order() {
        let (topics, data) = deploy_usdt0_usdc();
        let (pool, pair) = two_coin_pool_from_deploy(&topics, &data).unwrap();
        assert_eq!(pool, USDT0_USDC_POOL);
        assert_eq!((pair.token0.as_str(), pair.token1.as_str()), (USDT0, USDC));
    }

    #[test]
    fn a_three_coin_deploy_yields_nothing() {
        let (topics, data) = deploy_three_coin();
        assert!(two_coin_pool_from_deploy(&topics, &data).is_none());
    }

    #[test]
    fn a_deploy_without_coins_yields_nothing() {
        let (topics, _) = deploy_usdt0_usdc();
        let data = TaggedValue::Map(vec![(
            TaggedValue::Symbol("coin_count".into()),
            TaggedValue::I128(2),
        )]);
        assert!(two_coin_pool_from_deploy(&topics, &data).is_none());
    }

    /// Replace (or, with `None`, drop) one key of an event's data map.
    fn set_key(data: &mut TaggedValue, key: &str, value: Option<TaggedValue>) {
        let TaggedValue::Map(m) = data else {
            panic!("data is a map")
        };
        let at = m
            .iter()
            .position(|(k, _)| k.as_str() == Some(key))
            .expect(key);
        match value {
            Some(v) => m[at].1 = v,
            None => {
                m.remove(at);
            }
        }
    }

    /// Review of #469: every condition of the predicate is needed on its own.
    #[test]
    fn each_condition_of_the_two_coin_predicate_is_needed() {
        assert!(is_two_coin_exchange(&usdt0_to_usdc()));
        type Mutation = fn(&mut SorobanEventRow);
        let cases: [(&str, Mutation); 6] = [
            ("buyer not an address", |r| {
                r.topics[1] = TaggedValue::Symbol("x".into())
            }),
            ("input index not a number", |r| {
                r.topics[2] = TaggedValue::Symbol("x".into())
            }),
            ("output index not a number", |r| {
                r.topics[3] = TaggedValue::Symbol("x".into())
            }),
            ("no output index", |r| {
                r.topics.truncate(3);
            }),
            ("no tokens_sold", |r| {
                set_key(&mut r.data, "tokens_sold", None)
            }),
            ("no tokens_bought", |r| {
                set_key(&mut r.data, "tokens_bought", None)
            }),
        ];
        for (what, mutate) in cases {
            let mut row = usdt0_to_usdc();
            mutate(&mut row);
            assert!(!is_two_coin_exchange(&row), "{what}");
        }
    }

    /// Review of #469: `coin_count` and `coins` must BOTH say two.
    #[test]
    fn a_deploy_whose_count_and_coins_disagree_yields_nothing() {
        let (topics, mut data) = deploy_three_coin();
        set_key(&mut data, "coin_count", Some(TaggedValue::I128(2)));
        assert!(
            two_coin_pool_from_deploy(&topics, &data).is_none(),
            "count 2, 3 coins"
        );

        let (topics, mut data) = deploy_usdt0_usdc();
        set_key(&mut data, "coin_count", Some(TaggedValue::I128(3)));
        assert!(
            two_coin_pool_from_deploy(&topics, &data).is_none(),
            "count 3, 2 coins"
        );
    }
}
