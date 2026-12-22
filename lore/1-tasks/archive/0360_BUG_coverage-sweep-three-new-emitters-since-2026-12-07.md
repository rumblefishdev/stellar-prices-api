---
id: "0360"
title: "coverage-sweep-unclassified: three swap emitters new since the 2026-12-07 run (an lx_swap router deployed twice, an OTC offer book)"
type: BUG
status: completed
assignee: okarcz
related_adr: []
related_tasks: ["0353", "0345", "0369", "0370", "0373", "0374"]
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
  - date: 2026-12-21
    status: active
    who: okarcz
    note: >
      The 12-14 and 12-21 sweeps triaged: five new emitters, all (c), and
      CC3UY463 idle since 12-10; all six to be listed by contract. Found the
      Curve StableSwap pools (factory CC2DWZ5R…), unregistered and invisible
      to the sweep because they emit `exchange`; the filter gains `exchange`
      in the same PR, Curve indexing goes to a backlog task.
  - date: 2026-12-22
    status: completed
    who: okarcz
    note: >
      Closed. The six emitters listed and the sweep matching `exchange`
      (#466) released with Curve (#469) in prod-2026-12-22 (#470,
      09371349). Probe invoke 10:56 UTC: 26 rows, 26 allow-listed,
      unclassified=0; the alarm went ALARM -> OK at 10:57:24 UTC, in ALARM
      since 2026-11-09. Follow-ups spawned: 0373 (re-check CB3NZHYF and
      CC3UY463 by 2027-03-31), 0374 (alarm description still says
      swap/trade).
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

## Sweeps of 2026-12-14 and 2026-12-21

Nobody followed up the 12-14 run. The daily digest still lists the alarm
(in ALARM since 2026-11-09). `UnclassifiedSwapEvents`: 2 (12-10 invoke),
6 (12-14), 66 (12-21).

| run | window | rows | allowlisted | unclassified | events | unresolved |
|---|---|---|---|---|---|---|
| 12-14 05:17 | 65,765,649–65,986,827 | 33 | 29 | 4 | 6 | 0 |
| 12-21 05:17 | 65,886,590–66,107,768 | 26 | 20 | 6 | 66 | 0 |

### Triage (2026-12-21, on chain)

Wasm fetched from public RPC and hashed (all match the sweep); interface and
contract meta read from the wasm; read-only calls simulated. The events older
than RPC retention (oldest ledger 65,988,997) were read from BE's
`soroban_events` with `dev_read`, with every other event in the same tx.

| contract | wasm | events | what it is | outcome |
|---|---|---|---|---|
| `CB3NZHYFSDHB7NBXFVNQLU52SEQB222GSFX4ZY62HJWKCRT4E3N4M2TD` | `280027b8…` | 59 (59 txs, 66,082,661–66,101,940) | bonding-curve token launchpad, first launch 2026-12-19: `count()` = 9 curves (test tokens, BALLON, QCAT; quotes XLM, USDC, EURC, USDT0), none graduated, ~863 XLM of volume on the XLM curves. Also has a built-in pair-DEX (`create_pair`, `add_liquidity`, `swap`, `Swap` event), unused so far | (c): prices a launched token on its own curve |
| `CDRF6L5VUMRXCAGJJ2OCE33JKUNCMXJGBJLH5GSKVBX7VQLRJOGFYSEZ` | `ba3dd4aa…` | 1 | perpetual-futures exchange: `markets()` = USDCNGN, USDCGHS, up to 5×, oracle-pushed index, funding. The `traded` event is a maker/taker perp fill (size 26,800) | (c): a derivative, no spot pair |
| `CCTMKF4PIHIW6UKF3ETVNLE4Z3ZSGLI4HMDWVWCXKSHJHVZEILKGMG7O` | `94eca264…` | 2 | `CurveAdapter`, "Curve (StableSwap-NG on Soroban) adapter", called by router `CCMGVR6R…` (`route`). `get_factory()` = `CC2DWZ5R…`. Both txs hold the pool's own `exchange` (`CDBO7EYI…`) | (c) |
| `CD5OBDRQIL4FEZFGIAPNTRUZZWCMAXMOZVVUTMK3QZHDA2ILFR576GOL` | `dffd505e…` | 1 | operator-run EURQ→EURC swap service (`swap_and_return`, `refund`), through Curve pool `CDGKGEF2…`, whose own `exchange` is in the same tx; `paused = true` | (c) |
| `CD5PCNVOWJPXHDCCV5EG2YUUMGQW5QCQNASHPX5SVUPJJ6GQNVKCW3P2` | `9d7954af…` | 1 | `spield-srmarket-0.1.0`, the same wasm as the listed `CCPZ64XU…` ([[0353]]); reserves ~1.0 PT / ~0.86 Spield SR | real AMM, too small: listed by contract |
| `CC3UY463ZNXWUL73G5AXBVJY7EUX4GGWA4MPUI5I6MQIQBTYSIHBOM3X` | `4d6abb0d…` | 2 | the permissioned order book (above): still only trades 1 and 2 of 12-10, none in the 12-21 window | listed by contract (as `CDEXKHTL` in [[0345]]) |

**Decided by the operator 2026-12-21:** all six listed one `[[contract]]`
each, in one PR. Three of them (and `CC3UY463`) would age out of the 12-28
window if quiet, but listing records the triage and the order book trades in
sessions.

### Curve StableSwap pools, invisible to the sweep

The two adapters trade through pools of factory
`CC2DWZ5RDSC5BZKEDQ5BABNUATX5EFJ4GCOENDXULEDVBHH2OKXFKYS5` (wasm `0738851d…`).
Contract meta of the factory and pools: `name: factory` / `stableswap-pool`,
`source_repo: github:curvefi/stableswap-rs`. Curve announced StableSwap on
Stellar mainnet on 2026-10-29 (app `stellar.curve.finance`); the factory's
first pool is at ledger 65,444,293 (~11-12). Not verified: the repo returns
404 (private or unpublished), and the meta is self-declared; no official
address list was found.

| pool | wasm | coins | reserves (12-21) | `exchange` in the 12-21 window |
|---|---|---|---|---|
| `CDBO7EYIJEORR5OFQ6S7CD53GLJXSQIKKABDIXDPGYRCINOXDHK35NJQ` | `a14b7606…` | USDT0 / USDC | ~1,003,637 / ~496,473 | 171 (441 since 11-12) |
| `CCCIPCJDDIGV7HAVUNAWHOLD3LGJ7N6OLS5RMGQXJFT2QBDNHMF2DKNI` | `4cbbec8e…` | USDC / USDT0 / PYUSD | ~12.8 / ~27.5 / ~22.6 | 26 |
| `CD3P4C5ALF5PCM4H26KQNDOF6OMVV4K4YKIKCHUW6J24KVWSN7ERV3GK` | `a14b7606…` | USDT0 / USDC | ~1.3 / ~0.7 | 5 |
| `CDGKGEF2XOJ7X7K4NL7N3WIMN72NRCZIL2G3T65EILX6MX44CR6VUOLG` | `a14b7606…` | EURC / EURQ | ~0.3 / ~0.9 | 4 |

None is in `pool_registry` or the allow-list. The sweep never saw them: it
matches only topics containing `swap|trade`
(`packages/coverage-sweep-probe/src/sweep.rs:139`), and their trade event is
`exchange`.

**Measured 2026-12-21** (read-only, the sweep's predicate with `exchange`
in place of `swap|trade`, excluding what already matches, window
65,886,590–66,107,768): exactly these four contracts, 206 events. Nothing
else on chain would be added.

**Decided by the operator 2026-12-21:**
- Curve gets a backlog venue task, [[0369]] (as [[0290]] for SushiSwap V3), not
  indexed in this task.
- The sweep matches `exchange` too, in the same PR. Until the Curve task
  registers the pools, two `[[wasm]]` entries (`a14b7606…`, `4cbbec8e…`)
  with `until = "0369"` keep them out of the residual.

## Implementation

- Confirm each outcome on chain per runbook 0100 §3 (more sample txs).
- Decide how to list the `lx_swap` router: one `[[contract]]` per instance,
  or a `not_a_venue` `[[wasm]]` entry. It already runs on two wasms, so a
  wasm entry may not catch the next deployment.
- Allow-list PR, release through `deploy-production.yml`, invoke the probe.
- 12-21: create the Curve backlog task first (its id is the `until` of the
  two `[[wasm]]` entries), then one PR: six `[[contract]]` entries, the two
  `[[wasm]]` entries, `exchange` in the sweep filter (with its test).
- Review of #466 (Adam, Stan), applied in 659c862f: the 3-coin Curve wasm's
  `until` moves to 0370 here (operator's decision), stale "swap/trade" docs
  and comments now name `exchange`, and each allow-listed row is logged at
  INFO (`allow-listed swap emitter`, with `top_action`, events, txs).
- **Re-check (Stan's point, operator's decision):** a `[[contract]]` entry
  skips a contract whatever it does, so the launchpad `CB3NZHYF…` (if a
  launched token starts spot trading on its pair DEX) or the order book
  `CC3UY463…` (if it trades again) would never page. From the release on,
  read the weekly run's `allow-listed swap emitter` lines for these two;
  re-check both by 2027-03-31 at the latest, and turn an entry into a venue
  task if real trading appears. The alarm description at
  `observability-stack.ts:1731` still says swap/trade: next Observability
  deploy.

## Acceptance Criteria

- [x] Each of the three has an outcome recorded here, confirmed on chain
      ("Triage (2026-12-10…)")
- [x] Allow-list PR merged and released (#453, release #454,
      `prod-2026-12-10`)
- [x] Production invoke: `coverage sweep complete` with `unclassified=0`,
      alarm OK (or any newer emitter recorded and handled the same way):
      2026-12-22, after `prod-2026-12-22` (below)
- [x] The 12-14 and 12-21 emitters (six) listed and the sweep matching
      `exchange`: #466, released in `prod-2026-12-22`

## Release and probe (2026-12-22)

#466 shipped with [[0369]]'s #469 and [[0367]]'s #464/#465 in release #470
(`09371349`, tag `prod-2026-12-22`, run 51036863680). Before the release the
three Curve 2-coin pools were written to `pool_registry` (0369's rollout), so
the 2-coin wasm `a14b7606…` no longer needed its `[[wasm]]` entry; the 3-coin
`4cbbec8e…` keeps it until [[0370]].

Probe invoke 2026-12-22 10:56 UTC (operator, `soroban-admin`): window
65,907,938–66,129,116, `rows = 26`, `allowlisted = 26`, `unclassified = 0`,
`unclassified_events = 0`, `unresolved = 0`.
`prices-production-coverage-sweep-unclassified` went ALARM -> OK at
10:57:24 UTC, in ALARM since 2026-11-09.

## Design Decisions

### From Plan

1. **List by contract, one `[[contract]]` each** (operator, 2026-12-21): all
   six emitters of the 12-14 and 12-21 runs, the order book included, in one
   PR.
2. **Curve is a venue task, not an allow-list entry** ([[0369]]); the sweep
   matches `exchange` in the same PR, and two `[[wasm]]` entries with an
   `until` keep the Curve pools out of the residual until they are indexed.

### Emerged

3. **The 3-coin Curve wasm's `until` is 0370, not 0369** (review of #466,
   operator's decision): 0369 indexes 2-coin pools only.
4. **Each allow-listed row logged at INFO** (`allow-listed swap emitter`,
   review of #466): a `[[contract]]` entry hides a contract whatever it does;
   the log line is how a re-check sees activity ([[0373]]).

## Future Work

- Re-check the launchpad `CB3NZHYF…` and the order book `CC3UY463…` by
  2027-03-31: [[0373]].
- The alarm description still says "swap/trade-shaped": [[0374]]. The note
  above ("next Observability deploy") was wrong: #466 did not change the
  description, so `prod-2026-12-22` shipped Observability without it.
