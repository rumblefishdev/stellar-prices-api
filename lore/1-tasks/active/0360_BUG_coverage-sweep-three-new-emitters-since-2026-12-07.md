---
id: "0360"
title: "coverage-sweep-unclassified: three swap emitters new since the 2026-12-07 run (an lx_swap router deployed twice, an OTC offer book)"
type: BUG
status: active
assignee: okarcz
related_adr: []
related_tasks: ["0353", "0345"]
tags: [layer-backend, priority-medium, effort-small, coverage-sweep, alarms]
links:
  - "../active/0353_BUG_coverage-sweep-residual-untriaged-since-2026-11-09.md"
  - "../active/0345_BUG_new-comet-pools-dropped-and-unregistered-pool-alarm-reads-ok.md"
  - "../../../docs/runbooks/0100-coverage-sweep-triage.md"
  - "../../../packages/coverage-sweep-probe/allowlist.toml"
history:
  - date: 2026-12-10
    status: backlog
    who: okarcz
    note: >
      Spawned from 0353 by the operator's decision: 0353 covers the 2026-12-07
      run's 16 emitters; these three appeared after it and are triaged here.
  - date: 2026-12-10
    status: active
    who: okarcz
    note: >
      Activated: the coverage-sweep alarm stays in ALARM (and in the daily
      stuck-alarm digest) until these three are listed.
  - date: 2026-12-10
    status: active
    who: okarcz
    note: >
      The three listed (#453) and released (#454, prod-2026-12-10). The probe
      matches all three but finds a fourth emitter, CC3UY463, a permissioned
      AMA1/XUSDT order book with its first two trades today; left unclassified
      by the operator's decision (wait and see), so the alarm stays in ALARM.
---

# Three new swap emitters since the 2026-12-07 sweep

## Summary

The probe invoke after release #451 (2026-12-09 19:35 UTC, window
65,689,559–65,910,737) reported `unclassified=3 unclassified_events=9`. None
is one of the 12-07 run's 16 ([[0353]]); all three are new. The
`prices-production-coverage-sweep-unclassified` alarm stays in ALARM until
they are classified and listed.

## Context

Preliminary classification from public RPC samples, recorded in [[0345]]
"Results (2026-12-09…)" step 3:

| contract | wasm | events | what it looks like | outcome |
|---|---|---|---|---|
| `CBX6KRT74ZPSIJFNTOX2RWKVIGMWYDUE6ZNMHRZVEYSUIGDCT2IM4KYA` | `b309d279…` | 5 | `lx_swap` router, only caller `GCVZ2EHC…`; the sampled tx carries the pools' own events (Aquarius-style `CD2O2B6P`, Soroswap `CBQDHNBF`) | (c) |
| `CD3GFAWOOD7H2I7HQYUSEVK4O57P2D4NP3FRWDXERJUNCTYL5LEX62RR` | `e54550f2…` | 2 | second deployment of the same router | (c) |
| `CBBVKTOTBDMGL4GBGI5W7KY6QJY6AK5UOB3H5U4MU2YQPY76VTGTCETA` | `9a6408db…` | 2 (1 tx) | OTC offer book, offer not filled | (c) |

## Triage (2026-12-10, on chain from public RPC)

Wasm fetched and hashed per contract; interface read from the wasm;
read-only calls simulated.

| contract | wasm | what it is | outcome |
|---|---|---|---|
| `CBX6KRT7…4KYA` | `b309d279…` | `lx_swap` fee wrapper: `swap`, `router`, `collector`, constructor; no reserves. `router()` = SushiSwap router `CDMIM23W…` (already listed, [[0290]]); `collector()` = `GAMZFXIJ…` | (c): repeats the pool's own event in the same tx |
| `CD3GFAWO…62RR` | `e54550f2…` | the same wrapper, built against the Aquarius router: `router()` = `CBQDHNBF…` (listed, [[0087]]), same collector | (c) |
| `CBBVKTOT…CETA` | `9a6408db…` | escrowed OTC offer book (`create_batch`, `accept`, `settle`, `reclaim`; makers, takers, commission). `swap_count` = 1: offer 1 is `Open`, unfilled (sell 119,990 of `CDW7AN75…` for `CCW67TSZ…`, taker "Anyone", expires 2027-03) | (c): fixed-price bilateral offers, not a market |

**Decided by the operator 2026-12-10:** the two wrappers are listed one
`[[contract]]` each, not as a `not_a_venue` `[[wasm]]`: each router target got
its own wasm, so a wasm entry would likely miss the next wrapper anyway. A new
instance of any of the three wasms still pages; a test pins it.

## Release and probe (2026-12-10)

PR #453 merged into `develop`; released in #454, `deploy-production.yml` run
48539790544, `prod-2026-12-10` = `d89434fd` = `master`. Production diff (posted
on #454): Lambda code keys only, 2 in Compute and 10 in EventBridge; no
configuration, alarm or IAM change. Probe Lambda updated 12:10:31 UTC.

Probe invoked 12:45 UTC (window 65,701,913–65,923,091): `rows=37
allowlisted=36 unclassified=1 unclassified_events=2 unresolved=0`. All three
entries above matched. The one left is new since this morning:

| contract | wasm | what it is |
|---|---|---|
| `CC3UY463ZNXWUL73G5AXBVJY7EUX4GGWA4MPUI5I6MQIQBTYSIHBOM3X` | `4d6abb0d5dfae9b2450c694e123f1f4f2e614bd109c6b383a03d36d49b2b6bf8` | permissioned central limit order book (whitelist and access-control contracts, price collar, trading phases), AMA1 (`CCWN3BSK…`, issuer `GBJQSD33…`) against XUSDT (`CDU7VBRK…`, issuer `GAOJFTFC…`). Its own trades, no pool event beside them. Trade ids 1 and 2, its first ever: 09:19:31 UTC (ledger 65,920,622) and 12:18:51 UTC (65,922,774), about 11 and 12 XUSDT at price 1,100. 1 buy and 7 sell orders open; not in `pool_registry` |

**Decided by the operator 2026-12-10: wait and see.** It is left unclassified
for now, so `prices-production-coverage-sweep-unclassified` stays in ALARM and
in the daily stuck-alarm digest until it is decided. Options when it is: list
by contract (as CDEXKHTL in [[0345]] and the 0353 AMMs), or a (b) venue task.

**Re-checked 2026-12-10 17:01 UTC:** no trade since 12:18 UTC; at 16:00 UTC the
book emitted `OrderbookPhasesChanged` (back to `OpenForTrading`) and
`IsDynamicCheckEnabledUpdated`, a scheduled trading session, not an abandoned
test. **Decided by the operator:** decide after the Monday 2026-12-14 05:17 UTC
sweep, which shows its activity over the full window and any other new
emitter; then one PR for all of them, released Monday (no prod changes on a
Friday).

## Implementation

- Confirm each outcome on chain per runbook 0100 §3 (more sample txs).
- Decide how to list the `lx_swap` router: one `[[contract]]` per instance,
  or a `not_a_venue` `[[wasm]]` entry. It already runs on two wasms, so a
  wasm entry may not catch the next deployment.
- Allow-list PR, release through `deploy-production.yml`, invoke the probe.

## Acceptance Criteria

- [x] Each of the three has an outcome recorded here, confirmed on chain
      ("Triage (2026-12-10…)")
- [x] Allow-list PR merged and released (#453, release #454,
      `prod-2026-12-10`)
- [ ] Production invoke: `coverage sweep complete` with `unclassified=0`,
      alarm OK (or any newer emitter recorded and handled the same way)
