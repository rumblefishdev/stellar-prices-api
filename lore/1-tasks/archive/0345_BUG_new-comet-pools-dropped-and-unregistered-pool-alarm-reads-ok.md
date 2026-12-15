---
id: "0345"
title: "Two Comet pools missing from the registry dropped trades on 2026-11-10; three launchpads read as Aquarius pools; unregistered-pool flaps per trade; thirteen unclassified swap emitters"
type: BUG
status: completed
assignee: okarcz
related_adr: []
related_tasks: ["0334", "0337", "0338", "0300", "0291", "0100", "0323", "0242", "0080", "0353", "0360", "0361"]
tags: [layer-ingest, layer-infra, aquarius, priority-high, effort-medium, observability, alarms, pool-registry, comet]
links:
  - "../../../packages/prices-ingest-core/src/static_pools.rs"
  - "../../../packages/prices-ledger-processor/src/reconcile.rs"
  - "../../../packages/prices-ledger-processor/src/metrics.rs"
  - "../../../infra/src/lib/stacks/observability-stack.ts"
  - "../../../docs/runbooks/seed-pool-registry.md"
  - "../../../docs/runbooks/0100-coverage-sweep-triage.md"
  - "../../../docs/runbooks/events-sourced-amm-reprice.md"
  - "https://github.com/rumblefishdev/stellar-x402/pull/186"
  - "https://github.com/rumblefishdev/soroban-block-explorer/pull/733"
history:
  - date: 2026-11-13
    status: backlog
    who: stkrolikiewicz
    note: >
      From the 2026-11-13 read-only CloudWatch review. Re-checked on
      origin/develop (66724665), live CloudWatch and the ledger-processor log the
      same day. Correction to the review: the coverage-sweep alarm (in ALARM since
      2026-11-09) is NOT about these two pools; it lists six other contracts, also
      untracked (part C).
  - date: 2026-11-17
    status: backlog
    who: stkrolikiewicz
    note: >
      After okarcz's review of PR #420. Re-read the ledger-processor log from
      2026-11-01: besides the two Comet pools (2 events, one WARN on 11-10), three
      Aquarius pools have dropped 830 events since 2026-11-14 19:31 UTC, and the
      alarm is in ALARM again. Part A covers all five; the reprice step follows
      0338. Part C's criterion no longer waits on 0323's latch.
  - date: 2026-11-18
    status: backlog
    who: stkrolikiewicz
    note: >
      After adamkoot's on-chain check on PR #420, re-verified the same day: the
      three "Aquarius pools" are token launchpads whose 3-topic `trade` the
      layer-2 matcher takes for a pool's, so their 830 events are false
      positives, not dropped trades. Part A is now the matcher, an allowlist
      entry for each and the two Comet pools; part B ships with or after the
      matcher fix; part C has 13 emitters from the 2026-11-16 sweep, not 6.
  - date: 2026-12-02
    status: backlog
    who: stkrolikiewicz
    note: >
      From the 2026-12-02 alarm triage, re-read in the ledger-processor log
      from 2026-11-17: a fourth contract with the launchpads' 3-topic `trade`,
      `CDEXKHTL`, has dropped 47,340 events since 2026-11-21 and holds
      unregistered-pool in ALARM without a break since 2026-11-24 11:27 UTC.
      Comet `CBFKHCZD` dropped again on 11-20 and 11-30. Part A and its
      allowlist step now name `CDEXKHTL`, pending the same on-chain check.
  - date: 2026-12-07
    status: active
    who: okarcz
    note: >
      Activated; handed over by stkrolikiewicz the same day, together with
      0353. Agreed with him: CDEXKHTL is checked on chain before the matcher
      fix or any allowlist entry (58,296 of 59,357 events in the 12-07 sweep,
      it may be a real venue); part C's triage is done once, in 0353, against
      a fresh sweep; part B rebases on or ahead of PR #445, which also edits
      observability-stack.ts.
  - date: 2026-12-07
    status: active
    who: okarcz
    note: >
      Parts A and B in PR #446 (5 commits, CI green, merges cleanly with
      #445). CDEXKHTL checked on chain: an order-book DEX, not a launchpad,
      allowlisted by contract and not indexed. The two Comet pools are a
      copycat BLNT, registered anyway. Wasm-hash auto-registration: no, Comet
      pools stay manual. Part C moved to 0353. The reprice runs after the
      merge and the Compute deploy. See "Findings (2026-12-07)".
  - date: 2026-12-09
    status: active
    who: okarcz
    note: >
      Review of PR #446 (stkrolikiewicz, approved, all non-blocking) accepted
      in full. On the PR: the alarm description says to read the WARNs over
      the whole ALARM span; the reprice runbook's §4 names
      preroll-live-gap.sql instead of the HISTORICAL preroll-amm-reprice.sql.
      Here: step 3 gains the --discover-pools WRITE, the seven WARN times,
      the pre-roll and the sweep-probe invoke.
  - date: 2026-12-09
    status: active
    who: okarcz
    note: >
      Release #451 deployed (prod-2026-12-09 = 9c272af4). Post-deploy steps
      0-7 run 19:19-20:58 UTC, after stkrolikiewicz's prices backup finished:
      both Comet pools registered (1,008 -> 1,010), 14 dropped trades repriced
      in 7 minutes and pre-rolled, all tiers agree. The probe reports
      unclassified=3, all new since the 12-07 sweep (moved to 0353). Step 8
      (unregistered-pool back to OK) is due about 2026-12-10 14:00 UTC.
      Runbook corrected: CH host, step 4 alias, enrichment cadence.
  - date: 2026-12-10
    status: active
    who: okarcz
    note: >
      Ticked the matcher, STATIC_POOLS and 13-emitter criteria (shipped in
      #446, released in #451), and the other-teams agreement: stkrolikiewicz
      approved #446 before the merge. Left open: the 8 pools behind CDJJA3CJ
      (only CDBZ5OVS confirmed registered) and the alarm criterion, both for
      step 8 after 14:00 UTC.
  - date: 2026-12-10
    status: completed
    who: okarcz
    note: >
      Step 8 done: unregistered-pool went OK 2026-12-10 15:53:37 UTC, no
      UnregisteredPoolEvents since 12-09 13:52 UTC. The operator accepted that
      as the evidence for the 8 pools behind CDJJA3CJ. All eight criteria met:
      launchpad matcher and allow-list, Comet in STATIC_POOLS and registered,
      14 trades repriced, alarm reshaped (PR #446, release #451). Part C went to
      0353; newer emitters to 0360. Spawned 0361 (negative close_usd).
---

# Comet pools missing from the registry, launchpads read as pools, and unregistered-pool has the wrong shape

## Summary

A. Two contracts dropped trades and three were counted as if they had, in
November, and no task covers them:
- **Three token launchpads read as Aquarius pools, 830 events since 2026-11-14
  19:31 UTC.** They aren't pools: each emits a 3-topic `trade` (`trade`, token,
  trader), and `unregistered_pool_venue` takes any `trade` with addresses in
  topic[1] and topic[2] for an Aquarius pool's, which has four (`trade`, sold
  token, bought token, trader). The events are the matcher's false positives,
  not dropped trades, and nothing needs repricing.
- **A fourth, `CDEXKHTL…AXIS`, 47,340 events since 2026-11-21 15:25 UTC**, about
  one WARN a minute, and the reason unregistered-pool has stayed in ALARM since
  2026-11-24. Its `trade` has the launchpads' 3-topic shape (0353's 2026-11-23
  sweep: `sym|address|address -> vec`, wasm `d6cfa312`, new). Not yet checked
  on chain as the three were.
- **Two Comet pools, 2 events in one minute on 2026-11-10 14:17 UTC**; `CBFKHCZD`
  again on 2026-11-20 and 2026-11-30 (re-read 2026-12-02).
  This is the third time for Comet: [[0334]] (from 2026-10-07) and [[0337]]
  (2026-10-23..26) had the same cause. Comet pools have no factory event, so they
  are registered by hand, because [[0337]] deferred automatic wasm-hash
  registration.

B. `prices-production-ledger-processor-unregistered-pool` sends an ALARM and an
OK message for every burst of dropped trades, and reads OK between them while the
pool is still unregistered: 68 ALARM and 67 OK in the 30 days to 2026-11-17. Its
description covers only the factory paths.

C. `prices-production-coverage-sweep-unclassified` has been in ALARM since
2026-11-09 05:18 UTC. Its 2026-11-16 run lists 13 unclassified swap emitters
(6 on 11-09), among them `CDJJA3CJ` and both Comet pools from part A.

## Evidence (2026-11-13, re-read 2026-11-17)

**A. Dropped trades.** Logs Insights on `/aws/lambda/prices-production-ledger-processor`,
2026-11-01 00:00 to 2026-11-17 17:05 UTC, WARN
`"dropped trades from pools missing from prices.pool_registry (task 0291)"`: 656
lines, one per invocation that dropped something:

| contract | venue | WARN lines | first | last |
|---|---|---|---|---|
| `CDJJA3CJRZHMKKW4XRRRIT7GVIL4C4AMS4E2OJ7ZHUL5IUYBAOX7H4XZ` | aquarius | 617 | 11-14 19:31 | 11-17 17:02 |
| `CDQ4LAKS4HZI2KBAMBY46SULO4V4JVOO2C7GMUGIZBX34BGYLYS5KLT7` | aquarius | 26 | 11-17 10:48 | 11-17 16:54 |
| `CDLXYTF3FA26BDZUFX7PGAIFG5VCGOEQZN4LRCB5Z5OUAKFHOEQUZH5T` | aquarius | 24 | 11-17 03:17 | 11-17 15:59 |
| `CBFKHCZDHYOWGO6QQJ4MCDYGSNSVC7IZ5SSMLV5LWV5CJUJMT5AGLKI6` | comet | 1 | 11-10 14:17 | 11-10 14:17 |
| `CBGQHIZUV7SSZQ3MCMN7NETTDU3Z5MCQOGHJJTRD7UTQ7ZVXUGP7AKJJ` | comet | 1 | 11-10 14:17 | 11-10 14:17 |

In all: `aquarius` 830 events, `comet` 2 (the one WARN of 11-10, `{"comet": 2}`).

**A, re-read 2026-12-02.** Logs Insights on the same log group, 2026-11-17 00:00
UTC to 2026-12-02 08:00 UTC, the same WARN, grouped by the first contract on the
line:

| contract | WARN lines | first | last |
|---|---|---|---|
| `CDEXKHTLZ24O7OIKNCUMA6I4KFINHOQQAHZ3RNYUH3THVKAFDLOGAXIS` | 10,245 | 11-21 15:25 | 12-02 07:55 |
| `CDJJA3CJRZHMKKW4XRRRIT7GVIL4C4AMS4E2OJ7ZHUL5IUYBAOX7H4XZ` | 593 | 11-17 00:10 | 11-25 18:35 |
| `CDQ4LAKS4HZI2KBAMBY46SULO4V4JVOO2C7GMUGIZBX34BGYLYS5KLT7` | 185 | 11-17 10:50 | 11-28 06:34 |
| `CDLXYTF3FA26BDZUFX7PGAIFG5VCGOEQZN4LRCB5Z5OUAKFHOEQUZH5T` | 100 | 11-17 03:17 | 11-23 20:52 |
| `CBFKHCZDHYOWGO6QQJ4MCDYGSNSVC7IZ5SSMLV5LWV5CJUJMT5AGLKI6` | 2 | 11-20 13:32 | 11-30 10:45 |

- `CDEXKHTL` alone: 47,340 events (`aquarius`) in 10,246 lines; in the last hour
  before the read, 58 lines.
- The alarm: 413 state changes since 2026-11-17, then ALARM from 2026-11-24
  11:27 UTC without a break, because `CDEXKHTL` drops something in nearly every
  5-minute period.
- [[0353]]'s 2026-11-23 sweep lists `CDEXKHTL…AXIS`, wasm `d6cfa312`, 4 events,
  `trade` / `CBLLEW7H…`, `sym|address|address -> vec`: the shape of `CDJJA3CJ` and
  `CDLXYTF3`. Its wasm is none of the three launchpads'.
- Not verified: what `CDEXKHTL` is. Only its topic shape is read; no on-chain
  check yet.

**A, the three "Aquarius" contracts** (adamkoot on PR #420, 2026-11-18; the
topic counts and the matcher re-checked the same day). Read from a public mainnet
RPC: contract instance and storage, the interface from the wasm spec, simulated
getters, and the events of the transactions named.

| contract | wasm | what it is | evidence |
|---|---|---|---|
| `CDJJA3CJ…H4XZ` | `030cad40` | wrapper over Aquarius concentrated pools | `launch` creates a pool through the Aquarius router (`add_pool`, type `concentrated`, tx `97893af3…`). On each buy or sell the pool emits its own 4-topic `trade`, and the launchpad adds a second `trade` for the same swap (tx `3ccf185f…`, pool `CDBZ5OVS…`). 8 tokens, 8 pools (wasm `155a17b9`) |
| `CDLXYTF3…ZH5T` | `2025999a` | bonding curve, same admin as above | `buy`/`sell` trade against virtual reserves held in the contract; `graduate` would create the pool. 10 tokens, none graduated, no pool yet (tx `abcb50e4…` has no pool event). Upgradable; upgraded 2026-11-17 16:46 UTC |
| `CDQ4LAKS…KLT7` | `6692f39b` | bonding curve | `trade` data carries `venue: curve`; a Soroswap pair is created at launch (`new_pair`, tx `9d243c34…`) and stays empty until graduation. 2 tokens, none graduated |

- `getEvents` on `mainnet.sorobanrpc.com`, 2026-11-18, over the last ~1–3.5 days:
  every `trade` of the three has 3 topics. Their other events are a launchpad's:
  `launch`/`launched`, `quote`, `claim_creator`/`creator_claimed`,
  `earners_paid`, `protocol_collected`, `upgrade`.
- `unregistered_pool_venue` (`packages/prices-ingest-core/src/soroban.rs:729` on
  develop): `"trade" if is_address(1) && is_address(2) => Some(Venue::Aquarius)`,
  with nothing on topic[3].
- `lore/4-notes/samples/soroban-events/trade.jsonl`: all 50 samples of a real
  pool's `trade` have 4 topics.
- Precedent for the allowlist: `CAE54B6C…`, a bonding-curve launchpad, is in
  `packages/coverage-sweep-probe/allowlist.toml` with task [[0323]].
- Registering `CDJJA3CJ` would double-count its pools' trades.
- Not verified: that the 8 pools behind `CDJJA3CJ` are in `prices.pool_registry`.
  Inferred from their `trade` having the Aquarius shape and no ledger-processor
  WARN of the last 8 days naming any of them, only the launchpad.
- Not verified: the source code; none of the three wasms names a repository.
- `packages/prices-ingest-core/src/static_pools.rs:35` lists five Comet pools
  (CAS3FL6T…, CASYAKK3…, CDQMIKIH…, CA5HX3D4…, CCNDNFA7…). Neither new pool is
  among them.
- `git grep` for the two Comet addresses on every local and `origin/*` ref: no hits.
- [[0337]]:70-71: "No wasm-hash auto-registration for now … Revisit if Comet
  pools keep appearing." They keep appearing.

**B. Alarm shape.** Live `describe-alarms`: `Prices/Ingest UnregisteredPoolEvents`,
Sum, period 300 s, 1 of 1, `>= 1`, `notBreaching`, OK action set
(`observability-stack.ts:1471-1497` on develop).
- Re-read 2026-11-17: in ALARM since 16:55 UTC, **68 ALARM + 67 OK** in the
  30 days, 95 of the 135 transitions on 11-14..17. Those 95 are the launchpads'
  false positives, so with the 1-of-24-hours shape (step 4) and no matcher fix,
  the alarm would stay in ALARM for good.
- `describe-alarm-history`, 30-day retention, re-read 2026-11-13 (window from
  2026-10-14 14:31 UTC): **61 ALARM + 62 OK**. The review saw 63 ALARM + 64 OK
  from 13:20 UTC; the window has rolled since. Three bursts:
  - 51 between 10-14 14:41 and 10-19 07:21 UTC ([[0334]], fixed in PR #405),
  - 9 between 10-23 19:00 and 10-26 01:41 UTC ([[0337]]),
  - 1 at 11-10 14:18 UTC (untracked, part A). The alarm returned to OK at 14:33
    while both pools were still unregistered.
- The description (`observability-stack.ts:1476-1477`) speaks only of "an
  Aquarius, Soroswap or Phoenix pool" and prescribes `events-backfill
  --discover-pools`. The counter also counts Comet `POOL/swap`
  (`packages/prices-ledger-processor/src/metrics.rs:57`), and every firing in
  the window was Comet. The fix for Comet is a `STATIC_POOLS` entry, not discovery.

**C. Coverage sweep.** Live `describe-alarms`: `coverage-sweep-unclassified` in
ALARM since 2026-11-09 05:18 UTC (`TreatMissingData ignore`; the sweep runs
`cron(17 5 ? * MON *)`). The 2026-11-09 05:17:21 UTC run
(`/aws/lambda/prices-production-coverage-sweep-probe`) reports `allowlisted 15,
unclassified 6, unclassified_events 1019`:

| contract | wasm (prefix) | events | top_action |
|---|---|---|---|
| CCJQWK4R42GSP42YASHZ2CK4NAD2QYVNIK2S5DG3UST7OIFX5ECN2WP6 | b0266a69 | 985 | `swapped` |
| CDG3X6GSOC6YJEGSJU4ZWTQHKM2JO3G64J456RCBVJGNFTOFGQODSMLT | d4affd49 | 17 | `swap_executed` |
| CBDQRFSKLR5535Y5MHHF25DUSKJHIB54EXLRTNZVDEI24JW3FIA5AUZX | d4affd49 | 12 | `swap_executed` |
| CCCUDVUXYBBY4EST4NXFWFQWNTZZCK5XSUVEJJDHZJMWEIGCQ6ELLYUQ | 2aaffc33 | 2 | `swap_in_loop` |
| CCA56KMCEEAK2SGMHNU7TYJUO7GP5KSDTTFB6ZS2NQY7VQ3SKWLMTEB4 | f550cc18 | 2 | `swap_exact` |
| CDTG4XSKBFJQCSPXEAYXEOUW5HE7BMIHYIXT4X5HJMHGDEJC5ZPT34XM | 1a458fe9 | 1 | `swap_key_set` |

None of the six is in the repo on any ref.

The 2026-11-16 05:17:21 UTC run reports `allowlisted 17, unclassified 13,
unclassified_events 1432`. The six above are still there (CCJQWK4R… with 986
events), and seven are new:

| contract | wasm (prefix) | events | top_action |
|---|---|---|---|
| CDJJA3CJRZHMKKW4XRRRIT7GVIL4C4AMS4E2OJ7ZHUL5IUYBAOX7H4XZ | 030cad40 | 146 | `trade` (launchpad, part A) |
| CDZBNWTPMN2HJCXK6KSRGH7C4KXO5BJQCJBOY3S2CKYWUB5X7ROMM4OJ | c6c69bae | 142 | `swap_settled` |
| CDEISYZM526FZJ4PDWNVKD7UHXFO4ATT46K47YTUQAOLWZQV64ANNBWU | 7dea47b2 | 73 | `swap` |
| CBAM736S3AM3MFVS24PATISSJUOAIE4YFYSGWSBH3ACBWANA7GWODLTG | fa3f548b | 4 | `swap` |
| CA3ROUTE33TFOCZEMUYKPL2FRGEDIH347DSKR752QNWHIDJHUGWFFRTR | 4591d0f3 | 3 | `swap_executed` |
| CBFKHCZDHYOWGO6QQJ4MCDYGSNSVC7IZ5SSMLV5LWV5CJUJMT5AGLKI6 | d735c339 | 1 | `POOL / swap` (Comet, part A) |
| CBGQHIZUV7SSZQ3MCMN7NETTDU3Z5MCQOGHJJTRD7UTQ7ZVXUGP7AKJJ | d735c339 | 1 | `POOL / swap` (Comet, part A) |

The other two launchpads first traded on 11-17, after this run.

## Findings (2026-12-07)

**CDEXKHTL is an order book, not a launchpad.** Checked on chain 2026-12-07:
an oracle-gated order-book DEX. About $400 a day of its fills are real (arb
bots and a route executor). The other 96 % of its trades are its only maker,
`GDQJ6Z…`, trading with itself. Not worth indexing. It is in `allowlist.toml`
as a `[[contract]]` entry, not by wasm, so a new instance of the same code still
pages (PR #446, `3ffb3534`). Its 3-topic `trade` no longer counts as a dropped
Aquarius trade after the matcher fix (`7dcd99ba`).

**The two Comet pools trade a copycat BLNT.** `CBFKHCZD` (BLNT/XLM) and
`CBGQHIZU` (BLNT/USDC) run the Comet v1.1 wasm already in `STATIC_POOLS`. Their
BLNT is `BLNT-GBRDT5KN…` (SAC `CBZAURTT…`), not the real `BLNT-GAP2ACGH…` (SAC
`CCBNWP5L…`). Each pool holds about $1, so their prices mean nothing. They are
registered anyway, by the operator's decision: a pool of an indexed venue goes
in the registry, and leaving it out pages unregistered-pool on every swap. The
copycat is marked in the `STATIC_POOLS` doc comment and in
`docs/runbooks/seed-pool-registry.md` (`465d6973`). On 12-07 the API listed only
the real BLNT; after the deploy a second `BLNT` row is expected.

**Wasm-hash auto-registration: no.** Decided by the operator 2026-12-07.
Comet pools stay registered by hand in `STATIC_POOLS`; no follow-up task. Why:
- the third occurrence was two copycat pools of about $1, exactly what a plain
  auto-registration would have let in. It would need an asset or liquidity
  filter, and new code in the ledger processor's hot path;
- after part B, unregistered-pool stays in ALARM while drops continue and clears
  only after 24 clean hours, so a new Comet pool can no longer go unnoticed
  between bursts. The manual path is now cheap: one `STATIC_POOLS` entry, a
  deploy and a reprice.

This answers [[0337]]'s "revisit if Comet pools keep appearing".

**Part C moved to [[0353]].** Agreed with stkrolikiewicz 2026-12-07. The
sweep's emitters are triaged once, in 0353, against a fresh sweep: the
2026-11-16 list here and 0353's 2026-11-23 list are both stale (five contracts
gone, five new). The launchpads, CDEXKHTL and the two Comet pools are handled
here and leave the sweep's list once PR #446 is deployed.

**Reprice order.** Step 3 runs after PR #446 is merged **and** the Compute stack
(ledger processor) is deployed to production via `deploy-production.yml`:
- `events-backfill` must be built from `develop` with the new `STATIC_POOLS`:
  an older binary doesn't hold the pools and reports a false `to_write=0`
  ([[0338]]);
- until the deploy, live keeps dropping these pools' swaps, so an earlier
  reprice would have to be repeated. After it, one reprice covers the closed
  range from the first drop, 2026-11-10 14:17 UTC, to the deploy.

The deploy also needs the alarm change agreed in stellar-x402#186 and
soroban-block-explorer#733. If `deploy-production.yml` ships all stacks together,
that agreement gates the whole release and so the reprice.

**Not yet checked:** that the 8 pools behind `CDJJA3CJ` are in
`prices.pool_registry` (step 1).

## Implementation

1. **A, the launchpads.** Two changes:
   - In `unregistered_pool_venue`, the Aquarius arm also requires an address in
     topic[3]. A unit test pins that a 3-topic `trade` counts nothing.
   - Add `CDJJA3CJ`, `CDLXYTF3` and `CDQ4LAKS` to
     `packages/coverage-sweep-probe/allowlist.toml`, each with its wasm and a
     reason, as [[0323]] did for `CAE54B6C`. `CDEXKHTL` joins them once an
     on-chain read like adamkoot's confirms it is a launchpad.

   Register none of them: `CDJJA3CJ`'s own pools already carry its trades. Check
   in `prices.pool_registry` that those 8 pools are there.
2. **A, Comet.** Confirm both contracts run a Comet wasm already in `STATIC_POOLS`,
   add them and deploy. Then decide on wasm-hash auto-registration, which [[0337]]
   said to revisit if Comet pools kept appearing. Three occurrences in five weeks
   meet that condition. Record the decision here.
3. **A, reprice.** For each Comet pool registered in step 2, reprice from its
   first drop with `docs/runbooks/events-sourced-amm-reprice.md`, as [[0338]] did for
   [[0334]] and [[0337]], and with what it learned:
   - build a **new** `events-backfill` from develop: an older binary doesn't hold
     the new pools and reports a false `to_write=0`;
   - an enriched row sits at `version + 1`, above what the reprice writes, so a
     reprice fills only empty minutes. Count what comes back, as 0338 did;
   - a new pool can trade a SAC before anything interns it, which leaves an orphan
     asset id. The reprice doesn't heal that; add any such id to [[0242]]'s
     residual list.

   After the deploy: the commands are in "After the deploy (release #451)" below.
4. **B.** After or with step 1's matcher fix, without which the launchpads keep
   it firing: reshape the alarm so it stays firing while drops continue. Sum,
   period 1 h, 1 of 24, `notBreaching`. It then clears after 24 clean hours. The
   window's incidents become one ALARM/OK pair each instead of 68 + 67
   messages. Rewrite the description to cover Comet/`STATIC_POOLS` next to the
   factory path, under the 1024-character guard.
5. **C.** Triage the 2026-11-16 emitters with
   `docs/runbooks/0100-coverage-sweep-triage.md`: index, allowlist with a reason,
   or a task of its own. That's 13 in all: the launchpad and both Comet pools
   are part A's, which leaves ten. The alarm itself clears
   only when [[0323]]'s latch and the next Monday sweep allow it, which is outside
   this task.

## After the deploy (release #451)

Run in this order once `deploy-production.yml` for #451 has finished green.
Each step says where it runs. Prod ClickHouse reads go through `chq`; the
`events-backfill` runs are on the prod host as ClickHouse `default`.

⚠️ The mTLS read endpoint is `https://ch.sorobanscan.com/` (same host,
168.119.73.161). The old `ch.sorobanscan.rumblefish.dev` returns NXDOMAIN
since the move to sorobanscan.com (soroban-block-explorer 0659/0665); a `chq`
still pointing there fails with `Could not resolve host`.

**0. Verify the deploy shipped (local machine, read-only).**

```bash
for f in ledger-processor coverage-sweep-probe; do
  AWS_PROFILE=soroban-readonly aws lambda get-function-configuration \
    --region eu-central-1 --function-name prices-production-$f \
    --query '[FunctionName,LastModified]' --output text
done
AWS_PROFILE=soroban-readonly aws cloudwatch describe-alarms --region eu-central-1 \
  --alarm-names prices-production-ledger-processor-unregistered-pool \
  --query 'MetricAlarms[0].[Period,EvaluationPeriods,StateValue]' --output text
```

Expect both `LastModified` after the workflow's deploy step, and `3600 24 …`.

**1. Build a new `events-backfill` from develop and copy it (local machine).**
An older binary lacks the two pools and reports a false `to_write=0` ([[0338]]).

```bash
git switch develop && git pull --ff-only
cargo lambda build --release -p events-backfill --target x86_64-unknown-linux-musl
scp -i ~/.ssh/sorban-prod_ed25519 target/lambda/events-backfill/bootstrap \
  deploy@168.119.73.161:~/events-backfill
```

**2. Write the two registry rows (prod host, under tmux).** The live processor
routes `STATIC_POOLS` but never writes their rows, and the sweep reads only
`pool_registry` and the allow-list.

```bash
ssh -i ~/.ssh/sorban-prod_ed25519 deploy@168.119.73.161
tmux new -s 0345
TIP=$(docker exec app-clickhouse-1 clickhouse-client -q \
  "SELECT max(ledger_sequence) FROM default.soroban_events")
read -rs CH_PW
CLICKHOUSE_PASSWORD="$CH_PW" ~/events-backfill --discover-pools \
  --start "$TIP" --end "$TIP" --clickhouse-url http://localhost:8123 --dry-run
```

Expect two `change="new"` lines, `CBFKHCZD…` and `CBGQHIZU…`, `venue="comet"`,
then `to_write=2 per_venue={"comet": 2}`. Any `change="changed"`: stop. Then the
same command without `--dry-run`, then the dry run again: `to_write=0`.

**3. Invoke the sweep probe (local machine).** In a later clock hour than its
last run. Needs a role allowed to invoke, not `soroban-readonly`.

```bash
aws lambda invoke --region eu-central-1 \
  --function-name prices-production-coverage-sweep-probe /dev/stdout
```

Expect `coverage sweep complete` with `unclassified=0` in
`/aws/lambda/prices-production-coverage-sweep-probe`, and
`prices-production-coverage-sweep-unclassified` OK within about an hour. A
contract still unclassified: runbook 0100 §3 (the `grep -a -c` on the deployed
bootstrap). This also closes [[0353]]'s production criterion.

**4. Find the swap minutes and their ledgers (`chq`, read-only).** BE's own
events are the record, so this does not depend on the WARNs, whose 11-10 line
leaves CloudWatch around 12-10. The review counted seven WARNs, 14 swaps
(UTC 11-10 14:17, 11-20 13:32, 11-30 10:45, 12-04 14:05, 12-04 23:12,
12-05 22:27, 12-07 10:34); this query should agree, plus any up to the deploy.

```sql
WITH
  pools AS (
    SELECT id FROM default.soroban_contracts FINAL
    WHERE contract_id IN ('CBFKHCZDHYOWGO6QQJ4MCDYGSNSVC7IZ5SSMLV5LWV5CJUJMT5AGLKI6',
                          'CBGQHIZUV7SSZQ3MCMN7NETTDU3Z5MCQOGHJJTRD7UTQ7ZVXUGP7AKJJ')),
  lg AS (
    SELECT sequence, min(closed_at) AS closed_min FROM default.ledgers
    WHERE sequence > 65000000 AND closed_at >= '2026-11-01 00:00:00'
    GROUP BY sequence),
  swaps AS (
    SELECT toStartOfMinute(lg.closed_min) AS minute, count() AS events
    FROM default.soroban_events e INNER JOIN lg ON lg.sequence = e.ledger_sequence
    WHERE e.ledger_sequence > 65000000 AND e.event_type = 1
      AND e.contract_id IN (SELECT id FROM pools)
    GROUP BY minute)
SELECT s.minute, s.events, min(lg.sequence) AS first_ledger, max(lg.sequence) AS last_ledger
FROM swaps s INNER JOIN lg ON toStartOfMinute(lg.closed_min) = s.minute
GROUP BY s.minute, s.events ORDER BY s.minute
```

The alias must not be `closed_at`: ClickHouse substitutes an alias into the
`WHERE` of the same `SELECT`, which then reads `min(closed_at) >= …` and fails
with `Code: 184 ILLEGAL_AGGREGATION`. The first run on 2026-12-09 hit this.

`events` counts every contract event of the pools in that minute, not only
swaps. Each row's `first_ledger`–`last_ledger` is one whole minute: the reprice
ranges below are these, so no other venue's minute is cut in half.

**5. Reprice those minutes (prod host, same tmux).** Plain reprice, no
`DELETE`: an enriched row sits at `version + 1`, so the reprice fills only empty
minutes and leaves other venues' rows alone ([[0338]]). Fill `RANGES` from
step 4, one `first:last` per row:

```bash
RANGES="<first:last> <first:last> …"   # from step 4
for r in $RANGES; do
  CLICKHOUSE_PASSWORD="$CH_PW" ~/events-backfill \
    --start "${r%%:*}" --end "${r##*:}" \
    --clickhouse-url http://localhost:8123 --dry-run
done
```

The dry run must show `comet` ticks in each range. Then the loop again without
`--dry-run`. Then count what came back (`chq`):

```sql
SELECT toDate(timestamp) AS day, count() AS candles, sum(trade_count) AS trades
FROM prices.price_ohlcv_1m FINAL
WHERE source = 'comet' AND timestamp >= '2026-11-10 00:00:00'
GROUP BY day ORDER BY day
```

Record the per-day trades here. A copycat-BLNT trade may land under a SAC-keyed
orphan id if the SAC traded before anything interned its classic
(`BLNT-GBRDT5KN…`); any such id goes on [[0242]]'s residual list.

**6. `close_usd` on the repriced rows (`chq`).** Enrichment fills
`close_usd = 0` rows by itself, but `prices-production-enrichment` runs on
`rate(1 hour)` (passes at :44 on 2026-12-09), so a row waits up to an hour.
0338's "about 90 s" was a write that happened to land just before a pass.
Pre-roll (step 7) only after the repriced rows have `close_usd`, or the
coarse tiers take the zeros.

```sql
SELECT count() FROM prices.price_ohlcv_1m FINAL
WHERE source = 'comet' AND timestamp >= '2026-11-10 00:00:00' AND close_usd = 0
```

If it stays non-zero after the next pass: `coarse-repair --table price_ohlcv_1m
--start-month 202611 --end-month 202612 --skip-snapshot`.

**7. Pre-roll (prod host).** Only the days older than the 7-day reconcile
window on the day you run it; the reconcile MVs repair the newer ones within an
hour. On 2026-12-10 that is 11-10, 11-20 and 11-30, one day each, with
`preroll-live-gap.sql` taken from the repo (never `preroll-amm-reprice.sql`,
HISTORICAL since [[0286]]). From the local machine, repo root on develop:

```bash
for d in 2026-11-10:2026-11-11 2026-11-20:2026-11-21 2026-11-30:2026-12-01; do
  ssh -i ~/.ssh/sorban-prod_ed25519 deploy@168.119.73.161 \
    "docker exec -i app-clickhouse-1 clickhouse-client --multiquery \
     --param_start_ts='${d%%:*} 00:00:00' --param_end_ts='${d##*:} 00:00:00' \
     --receive_timeout=86400" \
    < packages/prices-clickhouse/schema/preroll-live-gap.sql && echo "PREROLL OK $d"
done
```

Then check comet agrees across tiers for those days (1m vs 1d trades), and
the next coarse sweep restores any `sdex` rows the pre-roll left at
`close_usd = 0` (0338 saw 72).

**8. Close out.** Record the counts above and tick the reprice criterion.
Then watch `ledger-processor-unregistered-pool`. It has been in ALARM since
2026-11-24 11:27 UTC, at about 56 events an hour, every WARN on 12-09 naming
only `CDEXKHTL` as `aquarius`, which the 4-topic matcher drops. So:

- `UnregisteredPoolEvents` is zero from the first hour after the deploy;
- the alarm stays in ALARM about 24 h after the deploy, since the new shape
  looks back over 24 hourly periods that still hold the old drops, then goes OK;
- still in ALARM after that: read the WARNs over the whole ALARM span, as the
  description says, since a second contract adds no new message.

```bash
AWS_PROFILE=soroban-readonly aws cloudwatch get-metric-statistics --region eu-central-1 \
  --namespace Prices/Ingest --metric-name UnregisteredPoolEvents \
  --dimensions Name=Environment,Value=production --period 3600 --statistics Sum \
  --start-time "$(date -u -d '-6 hours' +%FT%TZ)" --end-time "$(date -u +%FT%TZ)" \
  --query 'sort_by(Datapoints,&Timestamp)[].[Timestamp,Sum]' --output text
```

No datapoint after the deploy hour means zero (the processor publishes only
non-zero counts).

### Results (2026-12-09, run 19:19-20:58 UTC)

Run after stkrolikiewicz's first prices backup finished
(soroban-block-explorer #788, archive `prices-20261209T141116Z`). Secrets went
in on stdin (`printf '%s\n' "$CH_PW" | ssh -T … 'read -r CLICKHOUSE_PASSWORD; …'`),
not `read -rs` in tmux; every command was a short, rerunnable SSH call.

- **0.** Lambdas updated 13:53:44 / 13:54:27 UTC; unregistered-pool alarm
  `3600 24 ALARM`. `UnregisteredPoolEvents`: 41-61 an hour up to the
  13:16 UTC hour, no datapoint after it.
- **1-2.** Binary built from develop `530ca608`. Dry run: the two pools
  `change="new"`, `to_write=2 per_venue={"comet": 2}`, no `changed`. Written
  19:33:41 UTC; registry 1,008 -> 1,010 pools, comet 5 -> 7, `token0`/`token1`
  empty like the other five. Second dry run `to_write=0`.
- **3.** Probe invoked 19:35 UTC: `unclassified=3 unclassified_events=9
  allowlisted=33 unresolved=0` (window 65,689,559-65,910,737). None of the
  12-07 sweep's 16 is left. The three are new since that run and go to
  [[0353]]: `CBX6KRT7…4KYA` (wasm `b309d279`, 5) and `CD3GFAWO…62RR`
  (`e54550f2`, 2), one `lx_swap` router deployed twice and called only by
  `GCVZ2EHC…`, whose sampled tx carries the pools' own events; and
  `CBBVKTOT…CETA` (`9a6408db`, 2), an OTC offer book with no fill. The alarm
  stays in ALARM until those are listed.
- **4.** Seven minutes, 2 events each, none after 12-07 (the WARN times are
  one minute later than the ledger close times):
  11-10 14:16 `65406824:65406835`, 11-20 13:31 `65579084:65579095`,
  11-30 10:44 `65749868:65749879`, 12-04 14:04 `65821382:65821393`,
  12-04 23:11 `65827945:65827956`, 12-05 22:26 `65844682:65844693`,
  12-07 10:33 `65870486:65870497`.
- **5.** Dry run, then 11-10 alone, then the other six. Comet ticks per minute
  4, 2, 2, 2, 6, 2, 2, against 2 and 4 already stored in the 11-10 and
  12-04 23:11 minutes: **14 trades came back**, one copycat-BLNT/XLM and one
  copycat-BLNT/USDC row per minute. Zero unresolved pools, failed
  dispatches, unproven SAC swaps or decimal drops. The reprice rewrites every
  venue's row in its minute at a version 2-3 below the stored one: all 228
  duplicated keys of the other venues still return the row written before
  the run under `FINAL` (checked by part time). The run interned copycat BLNT
  as classic `BLNT-GBRDT5KN…` with SAC `CBZAURTT…`: no orphan id, nothing for
  [[0242]].
- **6.** The 11-10 rows were enriched by the 19:44 pass, the other twelve by
  the 20:44 pass; all 14 have `close_usd` (about $0.0036-0.0045).
- **7.** `preroll-live-gap.sql` for 11-10, then 11-20 and 11-30 after the
  20:44 pass. Comet trades per day, 1m = 1h = 1d:

  | day | before | after | back |
  |---|---|---|---|
  | 11-10 | 275 | 277 | 2 |
  | 11-20 | 213 | 215 | 2 |
  | 11-30 | 163 | 165 | 2 |
  | 12-04 | 374 | 378 | 4 |
  | 12-05 | 495 | 497 | 2 |
  | 12-07 | 228 | 230 | 2 |

  12-04 to 12-07 were already aligned by the reconcile MVs. Every other venue
  also agrees across the three tiers on all six days. The comet 1m rows at
  `close_usd = 0` (1-2 on some days) predate the run.
- **8.** Done 2026-12-10. `UnregisteredPoolEvents` (Environment=production):
  last datapoint 2026-12-09 13:52 UTC (the old code, replaced 13:53:44), none
  since, also after release #454 (12-10 12:10 UTC). The alarm went ALARM -> OK
  at **2026-12-10 15:53:37 UTC**, "no datapoints were received for 24 periods",
  about 2 h after the 24 h window emptied (CloudWatch evaluation lag, not a
  stuck alarm); the OK went to `prices-production-ops-alarms`.

## Acceptance Criteria

- [x] `unregistered_pool_venue` counts a `trade` as Aquarius only with an
      address in topic[3], and a test pins that a 3-topic launchpad `trade` counts
      nothing. (PR #446, `prices-ingest-core/src/soroban.rs`; released in #451.)
- [x] The three launchpads, and `CDEXKHTL` once checked on chain, are in
      `allowlist.toml` with a reason each, and none is in `prices.pool_registry`. The 8 pools behind `CDJJA3CJ` are checked to be
      registered.
      2026-12-10: the four are in `allowlist.toml` on master (PR #446, test
      `the_0345_launchpads_are_allow_listed_by_contract`). Of the 8 pools only
      the sampled `CDBZ5OVS…` is confirmed in `pool_registry` (as `aquarius`,
      `wasm_hash` empty like every Aquarius row, so the pools' wasm `155a17b9`
      cannot be counted there; the launchpad's instance storage does not list
      them). Accepted by the operator 2026-12-10 on step 8's evidence: no
      `UnregisteredPoolEvents` since the deploy and the alarm OK, so every pool
      that traded is registered; an idle unregistered one would page on its
      first trade.
- [x] Both Comet pools are in `STATIC_POOLS`. (PR #446,
      `prices-ingest-core/src/static_pools.rs`; registered on prod 2026-12-09.)
- [x] The dropped minutes of both Comet pools are repriced, with the count
      of swaps that came back, and any orphan asset id is on [[0242]]'s list.
      (2026-12-09: 7 minutes, 14 trades, no orphan id; see "Results".)
- [x] Decision on wasm-hash auto-registration recorded here: no, Comet pools
      stay manual (Findings, 2026-12-07).
- [x] `ledger-processor-unregistered-pool` stays ALARM for 24 h after the last
      drop. Its description names the Comet fix. A synth test pins the shape.
      (Live: last drop 12-09 13:52 UTC, OK 12-10 15:53 UTC; description names
      STATIC_POOLS for Comet; `tools/scripts/unregistered-pool-alarm.test.mjs`.)
- [x] Each of the 13 emitters of the 2026-11-16 sweep is classified, allowlisted
      with a reason, or has its own task, and the sweep's next run lists none of
      them. (Moved to [[0353]], against a fresh sweep. The 12-09 19:35 UTC probe
      lists none of the 12-07 run's 16; the three newer ones are [[0360]].)
- [x] The alarm change is agreed with the other teams on the shared account
      before it is deployed, in stellar-x402#186 and soroban-block-explorer#733.
      (Agreed through review instead: stkrolikiewicz approved PR #446 before it
      merged, which the operator counts as the other teams' agreement.)
