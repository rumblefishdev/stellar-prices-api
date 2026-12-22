use aquarius_extractor::AquariusPoolExtractor;
use comet_extractor::CometPoolExtractor;
use curve_extractor::CurveExchangeExtractor;
use extractors_core::{
    ExtractError, SorobanEventRow, SwapExtractor, TradeRow, Venue, VenueRegistry,
};
use phoenix_extractor::{
    PHOENIX_STABLE_EVENT_COUNT, PHOENIX_XYK_MIN_EVENT_COUNT, POOL_TYPE_XYK, PhoenixPoolRegistry,
    PhoenixXykExtractor,
};
use soroswap_extractor::{PairPoolRegistry, PairSwapExtractor, SoroswapPairExtractor};

#[derive(Debug, thiserror::Error)]
pub enum DispatchError {
    #[error("extract error: {0}")]
    Extract(#[from] ExtractError),
    #[error("pool {contract_id} not found in Phoenix registry")]
    UnknownPool { contract_id: String },
    #[error(
        "unknown Phoenix pool_type {pool_type} with {event_count} events for pool {contract_id}"
    )]
    UnknownPhoenixShape {
        contract_id: String,
        pool_type: u32,
        event_count: usize,
    },
    #[error("venue {venue:?} extractor not yet implemented for pool {contract_id}")]
    VenueNotImplemented { venue: Venue, contract_id: String },
}

/// Route a batch of contiguous Soroban event rows for a single
/// (transaction_id, contract_id) group to the correct extractor.
///
/// Phoenix routing uses (pool_type, event_count) — never WASM hash.
pub fn dispatch_phoenix(
    rows: &[SorobanEventRow],
    registry: &PhoenixPoolRegistry,
) -> Result<Vec<TradeRow>, DispatchError> {
    if rows.is_empty() {
        return Ok(vec![]);
    }

    let contract_id = &rows[0].contract_id;
    let pool = registry
        .lookup(contract_id)
        .ok_or_else(|| DispatchError::UnknownPool {
            contract_id: contract_id.clone(),
        })?;

    match (pool.pool_type, rows.len()) {
        // Gate on the MINIMUM priceable group, not the fully-populated one.
        // Phoenix omits optional fields, so swap groups are variable length;
        // `>= PHOENIX_XYK_EVENT_COUNT` (8) discarded every 7-event swap — 5,175
        // of them (~2.1%) over the Soroban era, in live as well as backfill.
        // The extractor validates the four required fields and rejects
        // non-swap groups (liquidity events) on topic0 / missing fields.
        (POOL_TYPE_XYK, n) if n >= PHOENIX_XYK_MIN_EVENT_COUNT => {
            let result = PhoenixXykExtractor.extract(rows)?;
            Ok(result.trades)
        }
        (pool_type, n) if pool_type != POOL_TYPE_XYK && n >= PHOENIX_STABLE_EVENT_COUNT => {
            // Stable extractor not yet implemented — no stable pools exist on mainnet.
            Err(DispatchError::UnknownPhoenixShape {
                contract_id: contract_id.clone(),
                pool_type,
                event_count: n,
            })
        }
        (pool_type, event_count) => Err(DispatchError::UnknownPhoenixShape {
            contract_id: contract_id.clone(),
            pool_type,
            event_count,
        }),
    }
}

/// The pair-backed venues' pool registries, carried as ONE argument with
/// NAMED fields.
///
/// Both are a [`PairPoolRegistry`], so as two adjacent positional parameters
/// they were freely interchangeable: transposing them compiled silently and
/// produced no runtime error — every Soroswap pool would have resolved against
/// SushiSwap's token table and vice versa, emitting candles for the wrong asset
/// pair. Naming the fields makes that mistake something you have to write on
/// purpose, and `Registries::pair_registries` in `prices-ingest-core` is the
/// only place that wires them (task 0290 review).
#[derive(Clone, Copy)]
pub struct PairRegistries<'a> {
    pub soroswap: &'a PairPoolRegistry,
    pub sushiswap: &'a PairPoolRegistry,
    /// Curve 2-coin pools (task 0369): coin 0 and coin 1 as `token0`/`token1`.
    pub curve: &'a PairPoolRegistry,
}

/// Top-level dispatcher: routes events by venue, then by pool shape for Phoenix.
///
/// Soroswap, SushiSwap and Curve require the pool→tokens registry to resolve
/// token identities; an unresolved pool (created before the indexed window) yields no
/// trades rather than an error. Aquarius, Phoenix and Comet carry tokens inline.
///
/// The pair-backed venues keep SEPARATE registries so a contract_id can
/// never resolve to the wrong venue's tokens (task 0290); they arrive together
/// in [`PairRegistries`], which names them rather than ordering them.
pub fn dispatch(
    rows: &[SorobanEventRow],
    venue_registry: &VenueRegistry,
    phoenix_registry: &PhoenixPoolRegistry,
    pairs: PairRegistries<'_>,
) -> Result<Vec<TradeRow>, DispatchError> {
    if rows.is_empty() {
        return Ok(vec![]);
    }

    let contract_id = &rows[0].contract_id;
    let venue = venue_registry.get(contract_id);

    match venue {
        Some(Venue::Phoenix) => dispatch_phoenix(rows, phoenix_registry),
        Some(Venue::Soroswap) => match pairs.soroswap.lookup(contract_id) {
            Some(pair) => Ok(SoroswapPairExtractor::new(pair).extract(rows)?.trades),
            None => Ok(vec![]),
        },
        Some(Venue::Sushiswap) => match pairs.sushiswap.lookup(contract_id) {
            Some(pair) => Ok(PairSwapExtractor::with_venue(Venue::Sushiswap, pair)
                .extract(rows)?
                .trades),
            None => Ok(vec![]),
        },
        Some(Venue::Aquarius) => Ok(AquariusPoolExtractor.extract(rows)?.trades),
        // Tokens and amounts are inline in the swap's data map (task 0300).
        Some(Venue::Comet) => Ok(CometPoolExtractor.extract(rows)?.trades),
        // Coins by index, resolved through the pool's pair (task 0369).
        Some(Venue::Curve) => match pairs.curve.lookup(contract_id) {
            Some(pair) => Ok(CurveExchangeExtractor::new(pair).extract(rows)?.trades),
            None => Ok(vec![]),
        },
        None => Ok(vec![]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use phoenix_extractor::test_fixtures::*;

    fn phoenix_registry_both_wasm_variants() -> PhoenixPoolRegistry {
        PhoenixPoolRegistry::from_fixture(&[(XLM_USDC_POOL, 0), (PHO_USDC_POOL, 0)])
    }

    fn venue_registry_phoenix(pools: &[&str]) -> VenueRegistry {
        pools
            .iter()
            .map(|p| (p.to_string(), Venue::Phoenix))
            .collect()
    }

    #[test]
    fn dispatch_routes_xlm_usdc_xyk_pool() {
        let rows = make_phoenix_xyk_events(XLM_USDC_POOL, 5);
        let phoenix_reg = phoenix_registry_both_wasm_variants();
        let venue_reg = venue_registry_phoenix(&[XLM_USDC_POOL, PHO_USDC_POOL]);

        let trades = dispatch(
            &rows,
            &venue_reg,
            &phoenix_reg,
            PairRegistries {
                soroswap: &PairPoolRegistry::new(),
                sushiswap: &PairPoolRegistry::new(),
                curve: &PairPoolRegistry::new(),
            },
        )
        .unwrap();
        assert_eq!(trades.len(), 1);
        assert_eq!(trades[0].contract_id, XLM_USDC_POOL);
        assert_eq!(trades[0].venue, Venue::Phoenix);
    }

    #[test]
    fn dispatch_routes_pho_usdc_alt_wasm_pool_identically() {
        let rows = make_phoenix_xyk_events(PHO_USDC_POOL, 5);
        let phoenix_reg = phoenix_registry_both_wasm_variants();
        let venue_reg = venue_registry_phoenix(&[XLM_USDC_POOL, PHO_USDC_POOL]);

        let trades = dispatch(
            &rows,
            &venue_reg,
            &phoenix_reg,
            PairRegistries {
                soroswap: &PairPoolRegistry::new(),
                sushiswap: &PairPoolRegistry::new(),
                curve: &PairPoolRegistry::new(),
            },
        )
        .unwrap();
        assert_eq!(trades.len(), 1);
        assert_eq!(trades[0].contract_id, PHO_USDC_POOL);
        assert_eq!(trades[0].amount_in, 11659417676);
        assert_eq!(trades[0].amount_out, 1857322909);
    }

    #[test]
    fn dispatch_phoenix_uses_pool_type_not_wasm_hash() {
        let mut reg = PhoenixPoolRegistry::new();
        reg.register_with_wasm(XLM_USDC_POOL.to_string(), 0, common_xyk_wasm_hash());
        reg.register_with_wasm(PHO_USDC_POOL.to_string(), 0, alt_xyk_wasm_hash());

        let pool_a = reg.lookup(XLM_USDC_POOL).unwrap();
        let pool_b = reg.lookup(PHO_USDC_POOL).unwrap();
        assert_ne!(pool_a.wasm_hash, pool_b.wasm_hash);

        for pool in [XLM_USDC_POOL, PHO_USDC_POOL] {
            let rows = make_phoenix_xyk_events(pool, 5);
            let trades = dispatch_phoenix(&rows, &reg).unwrap();
            assert_eq!(trades.len(), 1, "pool {pool} should produce 1 trade");
        }
    }

    #[test]
    fn dispatch_stable_pool_returns_error_unimplemented() {
        let rows = make_phoenix_xyk_events(XLM_USDC_POOL, 0);
        let mut reg = PhoenixPoolRegistry::new();
        reg.register(XLM_USDC_POOL.to_string(), 1);

        let result = dispatch_phoenix(&rows, &reg);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("unknown Phoenix pool_type 1"),
            "expected stable-pool error, got: {err}"
        );
    }

    #[test]
    fn dispatch_skips_unknown_venue() {
        let rows = make_phoenix_xyk_events("CUNKNOWN_POOL_NOT_IN_REGISTRY", 5);
        let phoenix_reg = phoenix_registry_both_wasm_variants();
        let venue_reg = venue_registry_phoenix(&[XLM_USDC_POOL]);

        let trades = dispatch(
            &rows,
            &venue_reg,
            &phoenix_reg,
            PairRegistries {
                soroswap: &PairPoolRegistry::new(),
                sushiswap: &PairPoolRegistry::new(),
                curve: &PairPoolRegistry::new(),
            },
        )
        .unwrap();
        assert!(trades.is_empty());
    }

    /// Task 0300: a registry mapping the Comet pool to `Venue::Comet` routes its
    /// `POOL/swap` group to one Comet trade. Values are the real
    /// `typical_blnd_to_usdc_recent` swap (ledger 64,573,919, tx idx 233, ev 9).
    #[test]
    fn dispatch_routes_a_comet_pool_swap() {
        use extractors_core::TaggedValue;
        const COMET: &str = "CAS3FL6TLZKDGGSISDBWGGPXT3NRR4DYTZD7YOD3HMYO6LTJUVGRVEAM";
        const BLND: &str = "CD25MNVTZDL4Y3XBCPCJXGXATV5WUHHOWMYFF4YBEGU5FCPGMYTVG5JY";
        const USDC: &str = "CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75";
        let sym = |s: &str| TaggedValue::Symbol(s.to_string());
        let addr = |s: &str| TaggedValue::Address(s.to_string());
        let rows = [SorobanEventRow {
            contract_id: COMET.to_string(),
            transaction_id: "64573919:233".to_string(),
            ledger_sequence: 64_573_919,
            event_index: 9,
            topics: vec![sym("POOL"), sym("swap")],
            data: TaggedValue::Map(vec![
                (
                    sym("caller"),
                    addr("CBNVK5PE7JCL773P5SHWE3YUCHQVVVPVOG72SKCEFVTZOLLQWVTCPLZ3"),
                ),
                (sym("token_amount_in"), TaggedValue::I128(1263056538)),
                (sym("token_amount_out"), TaggedValue::I128(6938342)),
                (sym("token_in"), addr(BLND)),
                (sym("token_out"), addr(USDC)),
            ]),
        }];
        let venue_reg: VenueRegistry = [(COMET.to_string(), Venue::Comet)].into();

        let trades = dispatch(
            &rows,
            &venue_reg,
            &PhoenixPoolRegistry::new(),
            PairRegistries {
                soroswap: &PairPoolRegistry::new(),
                sushiswap: &PairPoolRegistry::new(),
                curve: &PairPoolRegistry::new(),
            },
        )
        .unwrap();
        assert_eq!(trades.len(), 1);
        assert_eq!(trades[0].venue, Venue::Comet);
        assert_eq!(trades[0].contract_id, COMET);
        assert_eq!(
            (trades[0].amount_in, trades[0].amount_out),
            (1263056538, 6938342)
        );
        assert_eq!(trades[0].token_in, BLND);
        assert_eq!(trades[0].token_out, USDC);
    }

    #[test]
    fn dispatch_routes_a_curve_exchange_through_its_own_pair_registry() {
        use curve_extractor::test_fixtures::{USDC, USDT0, USDT0_USDC_POOL, usdt0_to_usdc};
        let venue_reg: VenueRegistry = [(USDT0_USDC_POOL.to_string(), Venue::Curve)].into();
        let curve = PairPoolRegistry::from_fixture(&[(USDT0_USDC_POOL, USDT0, USDC)]);
        // The same pool in the SushiSwap registry with the coins swapped: a
        // Curve pool must never resolve through another venue's pair.
        let sushiswap = PairPoolRegistry::from_fixture(&[(USDT0_USDC_POOL, USDC, USDT0)]);

        let trades = dispatch(
            &[usdt0_to_usdc()],
            &venue_reg,
            &PhoenixPoolRegistry::new(),
            PairRegistries {
                soroswap: &PairPoolRegistry::new(),
                sushiswap: &sushiswap,
                curve: &curve,
            },
        )
        .unwrap();
        assert_eq!(trades.len(), 1);
        assert_eq!(trades[0].venue, Venue::Curve);
        assert_eq!(
            (trades[0].token_in.as_str(), trades[0].token_out.as_str()),
            (USDT0, USDC)
        );

        // Venue-known but its pair not loaded: no trade, no error (the
        // caller records it as unresolved).
        let none = dispatch(
            &[usdt0_to_usdc()],
            &venue_reg,
            &PhoenixPoolRegistry::new(),
            PairRegistries {
                soroswap: &PairPoolRegistry::new(),
                sushiswap: &sushiswap,
                curve: &PairPoolRegistry::new(),
            },
        )
        .unwrap();
        assert!(none.is_empty());
    }

    #[test]
    fn dispatch_empty_rows_returns_empty() {
        let phoenix_reg = phoenix_registry_both_wasm_variants();
        let venue_reg = venue_registry_phoenix(&[XLM_USDC_POOL]);

        let trades = dispatch(
            &[],
            &venue_reg,
            &phoenix_reg,
            PairRegistries {
                soroswap: &PairPoolRegistry::new(),
                sushiswap: &PairPoolRegistry::new(),
                curve: &PairPoolRegistry::new(),
            },
        )
        .unwrap();
        assert!(trades.is_empty());
    }
}
