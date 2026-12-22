---
id: "0369"
title: "Index the Curve StableSwap venue (factory CC2DWZ5R…): a ~$1.5M USDT0/USDC pool and three small ones, trading since 2026-10-22, that we never see"
type: FEATURE
status: active
assignee: okarcz
related_adr: []
related_tasks: ["0360", "0290", "0370", "0371", "0372"]
tags: [layer-indexing, priority-low, effort-medium, amm, ingestion, coverage-sweep]
links:
  - "../archive/0360_BUG_coverage-sweep-three-new-emitters-since-2026-12-07.md"
  - "../archive/0290_FEATURE_index-the-uniswap-v3-style-clmm-venue.md"
  - "../../../packages/coverage-sweep-probe/allowlist.toml"
history:
  - date: 2026-12-21
    status: backlog
    who: okarcz
    note: >
      Spawned from 0360's 12-21 triage by the operator's decision: Curve
      StableSwap pools trade on mainnet, unregistered and invisible to the
      coverage sweep (their event is `exchange`). Indexed as a venue, not
      urgent: every pool is stablecoin against stablecoin.
  - date: 2026-12-21
    status: active
    who: okarcz
    note: >
      Activated by the operator while 0360's PR #466 waits for review. Start
      with the factory's identity and the `exchange` event decode.
  - date: 2026-12-21
    status: active
    who: okarcz
    note: >
      Scoped by the operator: 2-coin pools only, no schema change. n-coin
      support and the history fill go to the research task 0370.
  - date: 2026-12-21
    status: active
    who: okarcz
    note: >
      Review of #469 (Adam, Stan) applied in 6512eecd. Operator's decisions:
      Curve deploys only from Curve's factory and never over a registered
      pool, with the all-arms check in 0372; the silent drop of a registered
      pool's odd-shaped exchange deferred to 0370; the 3-coin wasm's `until`
      moved to 0370 in #466 instead of here.
---

# Index the Curve StableSwap venue

## Summary

Curve launched StableSwap on Stellar mainnet on 2026-10-29. Its pools are not
in `pool_registry`, so none of their trades reach the candles. One pool has
real size: USDT0/USDC, ~$1.5M of reserves, 441 `exchange` events between
2026-11-12 and 2026-12-21. The family has traded since 2026-10-22 (600 trades
across four pools by 2026-12-21). Index the family through its factory, as [[0290]]
did for SushiSwap V3.

## Context

Found in [[0360]] ("Curve StableSwap pools, invisible to the sweep"). Two
adapters that paged the 12-21 sweep trade through these pools.

- Factory `CC2DWZ5RDSC5BZKEDQ5BABNUATX5EFJ4GCOENDXULEDVBHH2OKXFKYS5`, wasm
  `0738851d…`. Contract meta: `source_repo: github:curvefi/stableswap-rs`
  (that repo returns 404: private or unpublished). Meta is self-declared;
  confirmed 2026-12-21 from Curve's app (see Findings).
- Pool wasms: `a14b7606884d4a493145600c1538052ef7fbd3ab509302c0be54dbeb06c96984`
  (2 coins) and `4cbbec8e…` (3 coins: `4cbbec8e3604da9fb1115949ca737f5c26641a9b580974bd37c0980e7192b631`). Interface: `exchange`, `get_dy`,
  `pool_info` (coins, decimals, rates, factory), `get_balances`, `fee`,
  `ema_price`, `last_price`, `price_oracle`.
- Pools on 2026-12-21:

  | pool | coins | reserves |
  |---|---|---|
  | `CDBO7EYIJEORR5OFQ6S7CD53GLJXSQIKKABDIXDPGYRCINOXDHK35NJQ` | USDT0 / USDC | ~1,003,637 / ~496,473 |
  | `CCCIPCJDDIGV7HAVUNAWHOLD3LGJ7N6OLS5RMGQXJFT2QBDNHMF2DKNI` | USDC / USDT0 / PYUSD | ~12.8 / ~27.5 / ~22.6 |
  | `CD3P4C5ALF5PCM4H26KQNDOF6OMVV4K4YKIKCHUW6J24KVWSN7ERV3GK` | USDT0 / USDC | ~1.3 / ~0.7 |
  | `CDGKGEF2XOJ7X7K4NL7N3WIMN72NRCZIL2G3T65EILX6MX44CR6VUOLG` | EURC / EURQ | ~0.3 / ~0.9 |

- Until this task registers the pools, the coverage sweep (which matches
  `exchange` since [[0360]]) skips both pool wasms through `[[wasm]]` entries
  with `until = "0369"`.
- Curve plans FXSwap (non-pegged pairs) after its audit; that would make the
  venue matter for prices, not only volume.

## Findings (2026-12-21)

**The factory is Curve's.** Curve's own app bundle
(`stellar.curve.finance`, `/assets/index-C9RAwzI8.js`, fetched 2026-12-21)
configures `stellar: { factories: { stableswap: [{ implementationIndex: 0,
address: "CC2DWZ5R…" }] } }`: one mainnet StableSwap factory, this one (the
testnet one is `CDCOYFMU…`). DefiLlama's merged `curve-dex` adapter
(DefiLlama/yield-server#3264, 2026-11-25) reads the same factory.

**Factory** (`0738851daec0513310d9714f0d2757002f2a1102c22f3b23e9cf340bd1170834`):
`pool_count()`, `pool_registration(pool_index)` → `{pool, coins, coin_decimals,
coin_count, wasm_hash, deployer, deployed_at, implementation_index, …}`,
`pool_registration_by_address`, `deploy_plain_pool` (permissionless). Event
`plain_pool_deployed`: topics `[sym, pool address, u32 pool_index, bytes
wasm_hash]`, data with `coin_count`, `deployer`, `coins`, `coin_decimals`,
`scaled_amplification`, …; enough for live discovery without a call. Other
events: `factory_initialized`, `implementation_registered` (implementations
are keyed by coin count; 2-coin `a14b7606…`, 3-coin `4cbbec8e…`),
`implementation_deploy_changed`, ownership events.

Pools on 2026-12-21 (`pool_count` = 4):

| idx | pool | coins | wasm | deployed (UTC) | `exchange` total |
|---|---|---|---|---|---|
| 0 | `CCCIPCJD…DKNI` | USDC, USDT0, PYUSD | `4cbbec8e` | 2026-10-22 17:09 (ledger ~65,080,640) | 146 (from 65,080,820) |
| 1 | `CDBO7EYI…5NJQ` | USDT0, USDC | `a14b7606` | 2026-11-12 18:18 | 441 (from 65,454,822) |
| 2 | `CD3P4C5A…V3GK` | USDT0, USDC | `a14b7606` | 2026-12-02 19:02 | 8 |
| 3 | `CDGKGEF2…UOLG` | EURC, EURQ | `a14b7606` | 2026-12-07 08:35 | 5 |

Coin order is the pool's, not sorted: index 0 of `CDBO7EYI` is USDT0.
All coins have 7 decimals so far; `rates` are all 1e29 (plain pools, no
oracle rates).

**The `exchange` event** (struct `Exchange` in the pool wasm):

- topics: `[sym "exchange", address buyer, u32 input_coin_index, u32
  output_coin_index]`
- data (map): `tokens_sold` (i128, of the input coin), `tokens_bought` (i128,
  of the output coin, after the fee), `fee` (i128, output-coin units),
  `admin_fee_cut`, `receiver`, `receiver_muxed_id` (Option<u64>), `post_state`
  `{active_balances: Vec<i128> per coin, admin_balances, lp_supply}`.
- Real rows (BE `soroban_events`):
  - `CDBO7EYI`, ledger 66,108,454, tx 433: indexes 0 → 1, sold 1,481,411
    USDT0, bought 1,480,053 USDC, fee 83.
  - `CCCIPCJD`, ledger 66,067,339, tx 196: indexes 2 → 0, sold 24,220,716
    PYUSD, bought 24,204,147 USDC, fee 2,519.
- One event is one trade of one coin pair; in a 3-coin pool the pair is
  chosen by the two indexes. The pool's other events (`add_liquidity`,
  `remove_liquidity*`, `mint`, `burn`) are not trades.

## Decisions (2026-12-21)

**Decided by the operator:**

- **2-coin pools only, no schema change.** Curve 2-coin pools use
  `token0`/`token1` (coin 0, coin 1 in the pool's order). The 3-coin pool
  `CCCIPCJD…` stays unindexed: its wasm `4cbbec8e…` stays on the coverage
  allow-list, `until` moved from 0369 to [[0370]] (done in [[0360]]'s
  #466, on review, by the operator's decision; this task's PR only removes
  the 2-coin `a14b7606…` entry).
- **History is not filled here.** How Curve's history is filled (a targeted
  backfill or the 0286 re-ingest) is decided in [[0370]], with n-coin
  support.

## Implementation

- Confirm the factory is Curve's (official docs, app, or announcement with
  the address).
- Decode the `exchange` event (topics, data: sold/bought coin index, amounts,
  fee) from sample transactions; pin a fixture.
- Extractor for StableSwap `exchange`, 2-coin pools (coin index 0/1 →
  `token0`/`token1`). Pool discovery from the factory's
  `plain_pool_deployed` event (2-coin pools only).
- Register the three existing 2-coin pools (history fill: [[0370]]).
- Remove the `a14b7606…` `[[wasm]]` entry from `allowlist.toml`; point the
  `4cbbec8e…` entry's `until` at 0370.

## Implementation notes (2026-12-21, PR #469)

Branch `feat/0369_index-the-curve-stableswap-venue`, commits `4de57b82`
and `6512eecd` (review):

- `packages/curve-extractor` (new): `is_two_coin_exchange` (the one
  predicate dispatch and every gap sensor use), `two_coin_pool_from_deploy`,
  `CurveExchangeExtractor`, `MAINNET_FACTORY`, `test_fixtures` (shaped
  like production's rows, behind the `test-fixtures` feature as Phoenix's).
- `Venue::Curve` (`"curve"`); `PairRegistries.curve` and `Registries.curve`;
  the dispatch arm; `learn_factory` arm for `plain_pool_deployed`;
  `pair_unresolved`, `unregistered_pool_venue` and the `swaps` gap filter;
  `registry_io` to/load (`token0`/`token1`, blank coins load the venue only).
- `events-backfill`: `factory_events_sql` reads `plain_pool_deployed` and the
  emitter's `contract_id` surrogate; discovery resolves Curve's factory to
  its id first. The dry-run coverage probe counts `exchange` (so it warns
  about the 3-coin pool until [[0370]]).
- `docs/runbooks/seed-pool-registry.md`: a Curve section (range, emitter
  check, expected `{"curve": 3}`, run up to the release ledger).
- CI: `curve-extractor` on ci.yml's clippy line and in `.husky/pre-push`.
- `preroll-amm-reprice.sql` (historical) gains `'curve'` in all 97 filters, as
  0300 did, to keep its pinning test true; `init.sql` comments; the
  `UnregisteredPoolEvents` alarm description (954 of 1,024 characters).
- Not changed: `tools/scripts/reingest_0286.py` (history is [[0370]]); the
  public API docs, the skill and the portal copy, which list venues and
  already leave out Comet.
- Waits for #466 to merge: drop the `a14b7606…` `[[wasm]]` entry and fix
  the tests that pin it (`allowlist.rs` count and `until` checks,
  `curve_pools_are_skipped_by_wasm_until_their_tasks`, and
  `coverage_sweep_it.rs`'s exchange test, which uses that entry). #469 must
  not merge before that commit.

Tests: 1,661 workspace unit tests and 101 infra tests pass; both ci.yml
clippy lines clean. `lake_equivalence_it` needs `LAKE_EQ_*` and was not run
here. (An earlier note here said `usd_rate_population_it` fails the same on
`develop`: wrong, a stale local schema; it passes on a fresh one.) Review
(Adam) ran every real event of the family through this code: 600
`exchange`, 454 ticks, all matching an independent recomputation, 0 errors.

### Design decisions

#### Emerged

1. **2-coin by the event itself.** An `exchange` carries
   `post_state.active_balances`, one per coin; requiring two keeps the 3-coin
   pool out of every sensor without a registry lookup. Two older contracts
   emit a 2-topic `exchange` (`sold_id`/`bought_id`, ledgers 63.37M–64.23M,
   likely Curve pre-launch pools); the 4-topic predicate rejects them.
   Weak spot (review): a REGISTERED pool's `exchange` of another shape is
   dropped with no count. Deferred to [[0370]] by the operator.
2. **Own crate, reusing `TokenPair`.** Like Comet's crate; the pair type and
   registry come from `soroswap-extractor`, as SushiSwap's do.
3. **Only Curve's factory, never over a registered pool** (changed on
   review). First matched by shape like every other arm; Stan and Adam
   showed any contract could then register a pool at any price, or relabel
   or re-pair a real one. The operator chose the guard here and a check
   across all arms in [[0372]]. `coin_count` and `coins` must both say two.
4. **`fee` recorded, `tokens_bought` is the amount out** (already net of the
   fee), so price = bought / sold, what the trader got.

## Rollout (after #469 merges and releases)

Order matters. The live processor learns pools only from factory events it
sees; the three existing pools were deployed before it, so it treats their
trades as **unregistered**, and `prices-production-ledger-processor-unregistered-pool`
fires, until `pool_registry` holds them. Their rows must therefore be written
**before** the new binary goes live, by an `events-backfill` built from
this branch (an older binary skips the `curve` venue; 0300's gate). An older
live binary loads a `curve` row as an unknown venue and skips it, so writing
first is safe.

1. On the prod host, as ClickHouse `default` against `localhost:8123`, with
   the static musl build of the merged `develop` (the runbook's "Run
   identity": `events-backfill` has no mTLS options), dry run per
   `docs/runbooks/seed-pool-registry.md` "Curve StableSwap":
   `--discover-pools --dry-run --start 65080000 --end <tip>`. Expect
   `to_write=3 per_venue={"curve": 3}` (`CDBO7EYI…`, `CD3P4C5A…`,
   `CDGKGEF2…`), no 3-coin pool, no "Curve factory not in
   soroban_contracts" WARN. Run it as close to the release as possible: a
   pool deployed after `--end` and before the release is missed (loud:
   the unregistered-pool alarm).
2. Same command without `--dry-run`; rerun until `to_write=0`.
3. Check: `SELECT contract_id, venue, token0, token1 FROM
   prices.pool_registry FINAL WHERE venue = 'curve'` → 3 rows, coins in pool
   order.
4. Release through `deploy-production.yml` (Compute stack: the processor;
   Observability: the alarm description).
5. Watch: first `curve` ticks in `amm_ticks`/`price_ohlcv_1m`
   (`source = 'curve'`), `UnregisteredPoolEvents` stays silent, no
   `dispatch_errors` for `curve`.
6. Next coverage sweep (or a probe invoke): no Curve contract unclassified.

History before the release stays unfilled until [[0370]] decides how.

## Acceptance Criteria

- [x] Factory identity confirmed and recorded here ("Findings (2026-12-21)")
- [x] `exchange` decoded and covered by tests on real rows: 2-coin decoded,
      3-coin ignored end to end (#469)
- [ ] The three 2-coin factory pools in `pool_registry` (rollout steps 1–3);
      new 2-coin pools from Curve's factory discovered automatically (#469)
- [ ] History repriced (deferred to [[0370]]; the family trades from ledger
      65,080,640, the first 2-coin pool from 65,444,293)
- [ ] `[[wasm]]` entry `a14b7606…` removed, `4cbbec8e…` kept until 0370
      (#466); the sweep reads 0 unclassified for the Curve pools
