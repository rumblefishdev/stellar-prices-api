---
id: "0366"
title: "FEATURE: the ledger processor falls back to the public lake"
type: FEATURE
status: completed
assignee: stkrolikiewicz
related_adr: ["0007"]
related_tasks: ["0365", "0359", "0364", "0367"]
tags: ["ledger-processor", "galexie", "s3", "lake", "effort-small"]
links:
  - https://github.com/rumblefishdev/soroban-block-explorer/tree/develop/lore/1-tasks/backlog/0685_RESEARCH_mainnet-ingestion-off-aws
  - https://github.com/rumblefishdev/stellar-prices-api/pull/457
  - https://github.com/rumblefishdev/stellar-prices-api/pull/459
  - https://github.com/rumblefishdev/stellar-prices-api/pull/458
  - https://github.com/rumblefishdev/stellar-prices-api/pull/462
history:
  - date: 2026-12-14
    status: backlog
    who: stkrolikiewicz
    note: "Spawned from 0365: lake files gave the same rows in 8 of 8 windows."
  - date: 2026-12-15
    status: active
    who: stkrolikiewicz
    note: "Activated on a branch from research/0365 (this file is not on develop yet)."
  - date: 2026-12-17
    status: completed
    who: stkrolikiewicz
    note: >
      In production in two releases: #458 (the fallback, 08:43 UTC) and #462
      (the run and lake-read limits of #459, 13:27 UTC). 6 decisions, all
      emerged; 77 tests in the crate. The lake was not read once in
      production, so the fallback and its limits rest on the tests. What is
      left of the bucket is 0367.
---

# The ledger processor falls back to the public lake

## Summary

A ledger missing from the explorer's bucket is today a gap the processor waits
on. Read it from the public lake instead (`aws-public-blockchain`, `us-east-2`,
prefix `v1.1/stellar/ledgers/pubnet/`, same keys). Then a restored `prices`
refills from any point, and the explorer need keep no files (its 0685
decision 2). The bucket itself stays needed, for the trigger and because a
missing bucket fails the run: removing it (0685 stage 2) waits on 0367.

## Context

0365 compared the processor's rows from both sources over 80,000 ledgers:
equal. `sdex-backfill` already reads the lake.

## Implementation

- `S3Fetcher`: a second, optional bucket + key prefix + region (env), tried
  when the first returns `NoSuchKey`; unsigned requests for the lake.
- Applies at every gap (decision 1 below).
- A metric for objects read from the lake, so a fallback that runs all the time
  is seen.

## Acceptance Criteria

- [x] A ledger deleted from our bucket is read from the lake (test).
- [x] Lake reads are counted in a metric.
- [x] ADR 0007 and the overviews say the refill does not depend on the
      explorer's retention: the processor rows in both overviews, ADR 0007
      § Amendment (2026-12-15), the backup bullet and both risk rows (0364
      closed here, after #455 merged).
- [x] In production after #458's release and the release carrying #459:
      ingestion at the tip, no `treated as a gap` warnings,
      `LakeFallbackReads` absent or an occasional 1 at the tip, no `LakeGaps`
      datapoints. Checked 2026-12-17, see "In production".

## Implementation Notes

- `object_fetcher/fallback.rs`: `FallbackFetcher<P, S>`, the explorer's bucket
  first, the lake on a miss. 6 unit tests (`LocalDiskFetcher`s, one behind a
  sleep).
- `S3Fetcher::public_lake()`: anonymous client in `us-east-2`, key prefix
  `v1.1/stellar/ledgers/pubnet/`, timeouts and retries as the CloudWatch
  publish (≤ ~6 s to the headers; the body is read after them, so
  `FallbackFetcher` cuts the whole read at 8 s). `tests/public_lake_it.rs`
  (network class, never run by CI) reads ledger 65,990,000 and misses a future
  one: the lake answers 404, so a miss stays `Ok(None)`.
- `LakeFallbackReads` (emitted only when non-zero) and `LakeGaps` (only when
  non-zero in a run whose cursor did not move), both `Prices/Ingest`. No alarm
  on either (decision 6 for `LakeGaps`).
- No infra change: the lake is public and the Lambda has no VPC.
- After #458's review: the read count is reset before each run, a lake error
  names the prefixed object, and `galexie_key::object_key` pins the lake key in
  a unit test CI runs.
- After #459's review: past 20 s a run ends at its last whole minute, never
  before one (`Reconciler::with_time_budget`, `RUN_TIME_BUDGET`, tested as
  `ends_early`); a lake read is cut at 8 s, body included
  (`LAKE_READ_TIMEOUT`); `LakeGaps` counts lake failures in a run that did not
  move. New tests CI runs: `ends_early`, `lake_gap_metrics`, a slow lake cut
  at the read timeout. Two drains in `reconcile_drain.rs` with a zero budget:
  each run stops at its first whole minute, and the escape hatch still forces
  a minute denser than `max_iterations`. Like the rest of that file they
  self-skip without the fixture; run here on ledger 62,460,540 read from the
  lake, and both fail with the rule removed or with a stop that ignores the
  whole minute. On real lake files (65 ledgers from 52.0M, 58.5M, 62.46M and
  65.99M): with the budget spent, a run read the minute plus one ledger and
  moved the cursor to its end. 77 tests in the crate (+4).

## In production (2026-12-17)

| | After #458 (08:43 UTC) | After #462 (13:27 UTC) |
| --- | --- | --- |
| Window read | the first 15 minutes | the first 11 minutes, 128 runs |
| Errors, throttles | 0 | 0 |
| Run time, mean | ~850 ms | 704 ms (max 1,549 ms) |
| Oldest message in `prices-ingest` | not read | 0 s |

- At 13:41:48 UTC the processor logged ledger 66,044,716; Horizon's newest
  ten seconds later was 66,044,718.
- No `treated as a gap` line since 08:43 UTC. `LakeFallbackReads` and
  `LakeGaps` do not exist in CloudWatch: neither was emitted once.
- All ten `ledger-processor-*` alarms OK.
- **Not shown by this:** the fallback, the 20 s run budget and the 8 s read
  cut never ran in production, because the explorer's bucket had every file.
  They rest on the tests above and on the lake reads of 0365.

## Design Decisions

### Emerged

1. **The lake is asked at every gap, the chain tip included.** Limiting it to
   ledgers older than the newest in our bucket needs that ledger from the
   doorbell, which the handler ignores today. Cost at the tip: one anonymous
   GET to `us-east-2` per doorbell. An occasional 1 in `LakeFallbackReads` at
   the tip means SDF's file landed first.
2. **A lake error is a gap, not an error.** A run must never fail because of
   the fallback; the bucket's own errors still fail it.
3. **Counted in a shared `LakeRun` (atomics), not in `RunStats`.** Keeps the
   counting out of `reconcile.rs`; only the time budget is there (decision 5).
4. **The lake is hard-coded and always on**, not the optional env-configured
   second bucket the Implementation planned. There is one pubnet environment,
   so a switch would be configuration nobody sets.
5. **Past 20 s a run ends at its last whole minute, never before one** (from
   #458's review, reworked after #459's). A run commits its cursor only at its
   end; 32 slow lake reads (6 s each to the headers alone, the body unbounded)
   would outlive the 60 s timeout and save nothing, run after run. #459 first
   capped the lake time at 20 s, after which misses were gaps. A run that hit
   the cap before a whole minute then held, and the next, reading the same
   files, held at the same place: a refill stalled with no error. The cap now
   lives in the reconciler, the only part that knows where a minute ends, and
   stops a run only with a whole minute in hand. A slow lake moves the cursor
   at least a minute per run while its reads stay under ~4 s (13 reads, the
   writes and the metric publish in 60 s). Reads that finish in ~4–8 s fail
   the run (Lambda `Errors`), as before #459. A read the lake does not answer
   in time (no headers in 3 s, twice, or the whole read past 8 s, the body
   included) is a gap like a lake error: a run without a whole minute holds,
   seen only as `LakeGaps` (decisions 2 and 6).
6. **`LakeGaps` has no alarm.** It counts lake failures in runs that did not
   move. At the tip runs hold by design until the minute turns, so an outage
   of the lake alone gives the same steady stream (~11–12 a minute at 12
   ledgers a minute, one per held run) as a refill stuck on the lake, though
   only the second matters. `RollupLagSeconds` tells them apart, and in a
   refill its alarm is already firing. A refill from the lake follows a
   restore, which an operator runs and watches; if that stops being true, a
   metric-math alarm on `LakeGaps` while `RollupLagSeconds` is high is the
   upgrade. A lake failure mid-minute still holds a run (decision 2); this
   metric is how that is seen.
