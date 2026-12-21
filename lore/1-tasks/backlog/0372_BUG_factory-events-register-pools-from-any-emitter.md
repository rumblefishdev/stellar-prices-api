---
id: "0372"
title: "Factory events register pools from any emitter: any contract can register a pool at any price, or relabel or re-pair a real one"
type: BUG
status: backlog
assignee: okarcz
related_adr: []
related_tasks: ["0369", "0290", "0291", "0135"]
tags: [layer-indexing, priority-medium, effort-small, amm, ingestion, security]
links:
  - "../active/0369_FEATURE_index-the-curve-stableswap-venue.md"
history:
  - date: 2026-12-21
    status: backlog
    who: okarcz
    note: >
      Spawned from the #469 review (Stan, Adam) by the operator's decision:
      0369 guards its own Curve arm (factory address, no overwrite); this
      task does the same for every other learn_factory arm.
---

# Factory events register pools from any emitter

## Summary

`learn_factory` matches factory events by name and shape only. Any contract
can emit an `add_pool`, `create`/`liquidity_pool`, `new_pair` or
`pool_created` event of the right shape and so:

- register a contract of its own as a pool with chosen tokens, then emit
  swaps at any ratio and get priced ticks;
- relabel a registered pool as another venue (`reg.venue.insert`
  overwrites), so its real trades stop pricing with no error;
- re-pair a registered pool (`register` is a plain insert), so its prices
  invert.

The live processor writes the changed rows back to `pool_registry`.
Downstream, the outlier filter covers `vwap_24h` and `sources` but not
`price_usd`, the latest close from any venue (`current.sql:483-487`, task
[[0135]]'s open decision).

## Context

Found in the review of #469 (task [[0369]]). Adam showed all three outcomes
in a scratch test against the Curve arm. The Curve arm now accepts deploys
only from Curve's factory and never over a registered pool (#469). Comet is
pinned by `STATIC_POOLS`. The other arms are as open as before.

Not every arm has one factory: SushiSwap V3 has several factory generations
still trading (task [[0290]]), and Phoenix and Aquarius each have their own
factory or router. Discovery (`events-backfill --discover-pools`) has no
emitter filter on purpose today, to learn every generation's pools.

## Implementation

- Per arm, list the factory or router addresses that emit its event on
  mainnet (production `soroban_events`, by signature and emitter), or the
  factory wasm hash if addresses change.
- Check the emitter in each arm (or the emitter's wasm), as the Curve arm
  does. Discovery passes the emitter through BE's `contract_id` surrogate,
  as #469 does for Curve.
- In every arm, never overwrite a pool already registered (venue or pair).
- Tests: a real factory payload from another emitter learns nothing; a
  factory event naming a registered pool changes nothing.

## Acceptance Criteria

- [ ] Every learn_factory arm checks its emitter (address or wasm)
- [ ] No arm overwrites a registered pool's venue or pair
- [ ] Discovery over the whole Soroban era learns the same pools as today
      (a dry run's `per_venue` unchanged)
