---
id: "0369"
title: "Index the Curve StableSwap venue (factory CC2DWZ5R…): a ~$1.5M USDT0/USDC pool trading since 2026-11-12 that we never see"
type: FEATURE
status: active
assignee: okarcz
related_adr: []
related_tasks: ["0360", "0290"]
tags: [layer-indexing, priority-low, effort-medium, amm, ingestion, coverage-sweep]
links:
  - "../active/0360_BUG_coverage-sweep-three-new-emitters-since-2026-12-07.md"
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
---

# Index the Curve StableSwap venue

## Summary

Curve launched StableSwap on Stellar mainnet on 2026-10-29. Its pools are not
in `pool_registry`, so none of their trades reach the candles. One pool has
real size: USDT0/USDC, ~$1.5M of reserves, 441 `exchange` events between
2026-11-12 and 2026-12-21. Index the family through its factory, as [[0290]]
did for SushiSwap V3.

## Context

Found in [[0360]] ("Curve StableSwap pools, invisible to the sweep"). Two
adapters that paged the 12-21 sweep trade through these pools.

- Factory `CC2DWZ5RDSC5BZKEDQ5BABNUATX5EFJ4GCOENDXULEDVBHH2OKXFKYS5`, wasm
  `0738851d…`. Contract meta: `source_repo: github:curvefi/stableswap-rs`
  (that repo returns 404: private or unpublished). Meta is self-declared;
  confirm the factory against an official Curve source before indexing.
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

## Implementation

- Confirm the factory is Curve's (official docs, app, or announcement with
  the address).
- Decode the `exchange` event (topics, data: sold/bought coin index, amounts,
  fee) from sample transactions; pin a fixture.
- Extractor for StableSwap `exchange`, n-coin pools (coin index → token via
  `pool_info`). Pool discovery from the factory's deploy events.
- Seed `pool_registry` with the existing pools and reprice their range
  (`docs/runbooks/seed-pool-registry.md`).
- Remove the two `[[wasm]]` entries from `allowlist.toml`.

## Acceptance Criteria

- [ ] Factory identity confirmed and recorded here
- [ ] `exchange` decoded and covered by a fixture test, 2- and 3-coin pools
- [ ] All factory pools in `pool_registry`; new pools discovered automatically
- [ ] History repriced from the first pool (ledger 65,444,293)
- [ ] `[[wasm]]` entries `a14b7606…` and `4cbbec8e…` removed; the sweep reads
      0 unclassified for them
