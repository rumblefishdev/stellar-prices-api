---
id: "0353"
title: "coverage-sweep-unclassified has been in ALARM since 2026-11-09 — 16 swap emitters (2,091 events) untriaged and growing"
type: BUG
status: completed
assignee: okarcz
related_adr: []
related_tasks: ["0323", "0100", "0290", "0336", "0214", "0345", "0360", "0363"]
tags: [layer-backend, priority-medium, effort-medium, observability, coverage, soroban, alarms]
links:
  - "../../../docs/runbooks/0100-coverage-sweep-triage.md"
  - "../../../packages/coverage-sweep-probe/allowlist.toml"
history:
  - date: 2026-11-24
    status: backlog
    who: stkrolikiewicz
    note: >
      Created from the 2026-11-24 board review. 0323's latch works as designed
      (OK on 2026-11-02, ALARM on the next non-zero run), but no one has
      triaged the residual for three Monday runs. The runbook's owner is
      still TBD.
  - date: 2026-12-07
    status: active
    who: okarcz
    note: >
      Activated; handed over by stkrolikiewicz the same day, together with
      0345. Takes 0345's part C: the sweep's emitters are triaged once, here,
      against the fresh 2026-12-07 run. The 2026-11-23 list below is stale
      (five contracts gone, five new). The launchpads, CDEXKHTL and the two
      Comet pools are 0345's (PR #446).
  - date: 2026-12-07
    status: active
    who: okarcz
    note: >
      Triaged the 2026-12-07 run: 16 unclassified, 6 of them 0345's, 10 here,
      classified on chain. All ten allow-listed by contract (six wrappers or
      non-markets, four tiny real AMMs as 0338 did for Spreadless). The three
      `until` wasm entries of 0290 and 0300 pruned. Code on branch
      fix/0353_…, not yet in a PR. Runbook §1 owner left TBD for now.
  - date: 2026-12-10
    status: active
    who: okarcz
    note: >
      Allow-list merged in PR #449 and released in #451 (prod-2026-12-09,
      9c272af4). The 12-09 19:35 UTC probe invoke lists none of the 12-07
      run's 16; the three emitters new since then moved to 0360 by the
      operator's decision, and the probe criterion now covers the 12-07 set.
      Stays active: runbook §1 owner left TBD by the operator.
  - date: 2026-12-10
    status: completed
    who: okarcz
    note: >
      Closed. The 2026-12-07 run's 16 emitters all have an outcome: six went
      with 0345 (#446), ten were allow-listed by contract here (#449, released
      in #451), and the three stale wasm entries were pruned. The emitters new
      since 12-07 are 0360's. The runbook §1 owner criterion is deferred to
      0363 (docs only), by the operator's decision.
---

# coverage-sweep-unclassified: residual untriaged since 2026-11-09

## Summary

`prices-production-coverage-sweep-unclassified` went to ALARM on
2026-11-09 06:18 CET and has stayed there. Each Monday run finds more swap
emitters that are neither indexed nor allow-listed. Triage them per runbook
0100 §3 until a run reports `unclassified=0` and the alarm returns to OK.

## Evidence (CloudWatch, 2026-11-24)

| Run (UTC) | unclassified | events | allowlisted |
|---|---|---|---|
| 2026-11-09 05:17 | 6 | 1,019 | 15 |
| 2026-11-16 05:17 | 13 | 1,432 | 17 |
| 2026-11-23 05:17 | 16 | 2,091 | 17 |

Emitters from the 2026-11-23 run (`unclassified swap emitter` WARN lines):

| Contract | wasm | events | top_action | top_shape |
|---|---|---|---|---|
| `CDJJA3CJ…H4XZ` | `030cad40` | 1212 | trade / CCCWWXJ5… | sym\|address\|address -> vec |
| `CCVENFSV…F3TR` | `39cf2442` | 231 | router / swap | sym\|sym -> map |
| `CDQ4LAKS…KLT7` | `6692f39b` | 170 | trade / CC5UXGDQ… | sym\|address\|address -> map |
| `CDZBNWTP…M4OJ` | `c6c69bae` | 142 | swap_settled / GBSBQGBN… | sym\|address\|address -> map |
| `CDLXYTF3…ZH5T` | `2025999a` | 126 | trade / CA35B5JS… | sym\|address\|address -> vec |
| `CDEISYZM…NBWU` | `7dea47b2` | 114 | swap / GDZACFEQ… | sym\|address\|address -> map |
| `CDG3X6GS…SMLT` | `d4affd49` | 28 | swap_executed | sym -> vec |
| `CBDQRFSK…AUZX` | `d4affd49` | 23 | swap_executed | sym -> vec |
| `CBOU2RGF…WB6P` | `ac14d1e4` | 16 | swap_executed / CBFY4Q26… | sym\|address\|address\|address -> map |
| `CCA56KMC…TEB4` | `f550cc18` | 13 | swap_exact / CBAEVZTB… | sym\|address\|address\|vec -> map |
| `CDEXKHTL…AXIS` | `d6cfa312` | 4 | trade / CBLLEW7H… | sym\|address\|address -> vec |
| `CBAM736S…DLTG` | `fa3f548b` | 4 | swap / 0 | sym\|u32\|address -> map |
| `CA3ROUTE…FRTR` | `4591d0f3` | 3 | swap_executed / GA3ROUTE… | sym\|address\|address\|address -> map |
| `CBFKHCZD…LKI6` | `d735c339` | 2 | POOL / swap | sym\|sym -> map |
| `CBGQHIZU…AKJJ` | `d735c339` | 2 | POOL / swap | sym\|sym -> map |
| `CCJQWK4R…2WP6` | `b0266a69` | 1 | swapped | sym -> map |

Full addresses come from the runbook §3 Logs Insights query. The run's
`unmatched_allowlist` still lists stale entries (for example
`CDYPJTUT…` from 2026-09-28), which are candidates for pruning.

## Triage of the 2026-12-07 run

The 2026-12-07 05:17 UTC run (`max_ledger` 65,866,695, window from 65,645,517):
`unclassified 16, unclassified_events 59,357, allowlisted 19, unresolved 0`.

**Six are [[0345]]'s** (PR #446): `CDEXKHTL` (58,296 events, an order book),
the launchpads `CDJJA3CJ`, `CDQ4LAKS`, `CDLXYTF3`, and the Comet pools
`CBFKHCZD`, `CBGQHIZU`. They leave the list when #446 is deployed.

**The other ten**, classified on chain 2026-12-07 from public RPC (contract
instance and storage, the wasm's interface, sample transactions). Outcome (c)
means a contract that wraps or repeats a pool's trade, or prices nothing:

| contract | wasm | events | what it is | outcome |
|---|---|---|---|---|
| `CCVENFSV…F3TR` | `b8ec4f8d` | 589 | swap aggregator with fees, also called via LI.FI; upgraded from `39cf2442` since 11-23 | (c): the pools' own events in the same tx, 6/6 sampled |
| `CBOU2RGF…WB6P` | `ac14d1e4` | 58 | operator-run trading and LP bot on SushiSwap V3 pool `CBFY4Q26…` | (c): the pool's own swap in the same tx, 6/6 |
| `CBDQRFSK…AUZX` | `d4affd49` | 44 | XLM/USDC best-execution swap adapter for leveraged vaults, no reserves | (c): the pool's own event in 52/52 txs (both instances) |
| `CDG3X6GS…SMLT` | `d4affd49` | 23 | second instance of the same adapter; only two exist, one deployer, idle since 11-06 | (c) |
| `CCS7NB2P…2DI4` | `9f19a2d1` | 8 | generic route executor | (c): SushiSwap V3 and Aquarius pool events in the same tx, 2/8 |
| `CCX2EEVM…PO3C` | `76d69e79` | 7 | marketplace for non-fungible rights; `swap_acc` exchanges right ids, no token amount | (c): nothing to price |
| `CDEISYZM…NBWU` | `7dea47b2` | 159 | Gravity HITZ hub AMM: every asset against HITZ, reserves in the contract; ~$2.5k TVL, ~$81 USDC volume in 7 days, 129/138 swaps by one account | real AMM, too small: listed by contract |
| `CCZVKHKU…BFCAN` | `3151df80` | 23 | Spield PT-USTRY/USTRY yield market (Pendle-style), ~$29 of reserves | real AMM, too small: listed by contract |
| `CBJ34RNS…CTML` | `3151df80` | 2 | second Spield PT-USTRY series, ~$2, traded only by its deployer | real AMM, too small: listed by contract |
| `CCPZ64XU…O4HM` | `9d7954af` | 6 | Spield PT/SR market against Spield's own SR token, ~2.5 units | real AMM, too small: listed by contract |

**Decided by the operator 2026-12-07:** the HITZ hub and the three Spield
markets are listed one contract each, as [[0338]] did for the Spreadless pool,
not as (b) with a task and a `[[wasm]] until` entry. They are real AMMs, but
tiny, one-sided, or priced in their own tokens; Spield ships a new wasm per
release, so a `[[wasm]]` entry would not catch the next one anyway. A new
instance of any of these wasms still pages. Two tests pin both.

**Not verified:** the source code of any of the ten wasms (none names a
repository); network-wide instance counts per wasm (stellar.expert's API now
returns 402, and RPC has no wasm-to-contract lookup); the events older than RPC
retention (~7 of the 14 days), which match only by shape.

The seven contracts of the older lists that this run no longer shows
(`CCJQWK4R`, `CCCUDVUX`, `CCA56KMC`, `CDTG4XSK`, `CDZBNWTP`, `CBAM736S`,
`CA3ROUTE`) fell out of the 14-day window and need no outcome now.

**Pruning (plan step 3), decided by the operator 2026-12-07:** the run's
`unmatched_allowlist` named 16 `[[contract]]` and 3 `[[wasm]]` entries.
- The three `[[wasm]]` entries are removed: SushiSwap V3 `003710b3…` and
  `95a8e001…` (`until = "0290"`) and Comet BLND/USDC `8abc2891…`
  (`until = "0300"`). Both tasks have registered their pools; kept, the entries
  would hide a new, unregistered pool of either family. [[0300]] listed the
  removal as its own open clean-up item.
- The 16 `[[contract]]` entries stay: they are permanent routers, bots and
  other non-markets that were quiet for 14 days, and a pruned one that trades
  again would page for nothing.

## Plan

1. Classify each emitter as (a) a pool of an indexed venue, (b) an unindexed
   venue, or (c) a non-AMM contract (runbook §3). Start with `CDJJA3CJ…`,
   which carries 58 % of the events.
2. (a): register the pool and reprice its range. (b): open a task per venue
   and add a `[[wasm]]` entry with `until`. (c): add `[[contract]]` entries,
   or a `not_a_venue` `[[wasm]]` entry when one wasm keeps spawning instances.
3. Prune stale `unmatched_allowlist` entries.
4. Merge the allow-list PR, deploy the probe, invoke it once.

## Acceptance Criteria

- [x] Every emitter above has an outcome (a), (b) or (c) recorded here:
      the 2026-12-07 run's 16 ("Triage of the 2026-12-07 run")
- [x] Allow-list PR merged; any (b) venue has its own task (no (b): the
      four real AMMs are listed by contract, by the operator's decision)
      (PR #449, released in #451 on 2026-12-09)
- [x] Production invoke: `coverage sweep complete` lists none of the
      2026-12-07 run's 16 emitters. (Narrowed 2026-12-10 by the operator's
      decision: the 12-09 19:35 UTC invoke gave `unclassified=3`, all three
      new since 12-07; they, `unclassified=0` and alarm OK moved to [[0360]].)
- [ ] Runbook §1 owner agreed with the team and written in (the TBD is why
      this went unnoticed for three runs) (deferred to [[0363]], a docs task,
      by the operator's decision 2026-12-10)
