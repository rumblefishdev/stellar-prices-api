---
id: "0370"
title: "Curve on Stellar: how many coins a pool can have, the cost of supporting n-coin pools, and how to fill Curve's history"
type: RESEARCH
status: backlog
assignee: okarcz
related_adr: []
related_tasks: ["0369", "0360", "0286"]
tags: [layer-indexing, priority-low, effort-small, amm, curve]
links:
  - "../../active/0369_FEATURE_index-the-curve-stableswap-venue.md"
history:
  - date: 2026-12-21
    status: backlog
    who: okarcz
    note: >
      Spawned from 0369 by the operator's decision: 0369 indexes Curve's
      2-coin pools only, with no schema change; n-coin support and the history
      fill are researched and decided here.
---

# Curve n-coin pools and Curve history

## Summary

[[0369]] indexes Curve StableSwap's 2-coin pools only: `pool_registry` and the
in-memory registries hold two tokens per pool (`token0`/`token1`). A Curve
pool can hold more coins, and its `exchange` event names the traded pair by
coin index, so an n-coin pool needs its full coin list stored. Find out how
many coins a Curve pool on Stellar can have, what supporting them would cost,
and decide how Curve's history (2- and n-coin) is filled.

## Context

From [[0369]] "Findings (2026-12-21)":

- The factory `CC2DWZ5RDSC5BZKEDQ5BABNUATX5EFJ4GCOENDXULEDVBHH2OKXFKYS5` keys
  pool code by coin count (`implementation_count(coin_count)`,
  `pool_count_by_coin_count`). Registered on 2026-12-21: 2-coin
  `a14b7606…`, 3-coin `4cbbec8e3604da9fb1115949ca737f5c26641a9b580974bd37c0980e7192b631`.
- One 3-coin pool: `CCCIPCJDDIGV7HAVUNAWHOLD3LGJ7N6OLS5RMGQXJFT2QBDNHMF2DKNI`
  (USDC, USDT0, PYUSD; ~$63; 146 trades from ledger 65,080,820). It stays out
  of the coverage sweep through the `[[wasm]]` entry for `4cbbec8e…`, whose
  `until` moves from 0369 to this task (or its follow-up) when 0369 ships.
- Curve on EVM allows up to 8 coins per StableSwap-NG pool; Stellar's limit is
  not known.
- Curve's first pool is at ledger 65,080,640 (2026-10-22); ~600 trades
  across four pools by 2026-12-21. 0290 and 0300 left their history to the
  0286 re-ingest instead of a run of their own.

## Questions

1. **Coin limit:** the maximum coins per pool on Stellar (factory
   `deploy_plain_pool` validation, the pool wasm's `MAX_COINS`-style
   constant, registered implementations per coin count).
2. **Cost of n-coin support:** options and the work each needs:
   - an `Array(String)` `coins` column on `pool_registry`;
   - a separate Curve pool table;
   - the in-memory registry, `registry_io.rs` load and persist, the
     dispatch arm, `learn_factory`, events-backfill discovery, tests.
   Also whether a 3-coin pool's trades need anything in candles or the
   reprice SQL beyond a pair per trade.
3. **History:** fill Curve's range (from 65,080,640) with a targeted
   events-backfill `--discover-pools` and reprice, or fold it into the 0286
   re-ingest. Decide for 2-coin pools (indexed by 0369) and, if supported,
   n-coin ones.

## Acceptance Criteria

- [ ] Coin limit on Stellar found, with its source (wasm constant or
      validation)
- [ ] Each n-coin option sized, with a recommendation
- [ ] History approach decided by the operator, recorded here
- [ ] Follow-up implementation task(s) spawned, or a recorded decision not
      to support n-coin pools
