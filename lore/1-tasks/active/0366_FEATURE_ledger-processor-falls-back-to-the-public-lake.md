---
id: "0366"
title: "FEATURE: the ledger processor falls back to the public lake"
type: FEATURE
status: active
assignee: stkrolikiewicz
related_adr: ["0007"]
related_tasks: ["0365", "0359", "0364", "0367"]
tags: ["ledger-processor", "galexie", "s3", "lake", "effort-small"]
links:
  - https://github.com/rumblefishdev/soroban-block-explorer/tree/develop/lore/1-tasks/backlog/0685_RESEARCH_mainnet-ingestion-off-aws
history:
  - date: 2026-12-14
    status: backlog
    who: stkrolikiewicz
    note: "Spawned from 0365: lake files gave the same rows in 8 of 8 windows."
  - date: 2026-12-15
    status: active
    who: stkrolikiewicz
    note: "Activated on a branch from research/0365 (this file is not on develop yet)."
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
- [ ] In production after the release (#458): ingestion at the tip, no
      `fallback source failed` warnings, `LakeFallbackReads` absent or an
      occasional 1 at the tip.

## Implementation Notes

- `object_fetcher/fallback.rs`: `FallbackFetcher<P, S>`, the explorer's bucket
  first, the lake on a miss. 6 unit tests (two `LocalDiskFetcher`s).
- `S3Fetcher::public_lake()`: anonymous client in `us-east-2`, key prefix
  `v1.1/stellar/ledgers/pubnet/`, timeouts and retries as the CloudWatch
  publish (≤ ~6 s). `tests/public_lake_it.rs` (network class, never run by
  CI) reads ledger 65,990,000 and misses a future one: the lake answers 404,
  so a miss stays `Ok(None)`.
- `LakeFallbackReads` (`Prices/Ingest`), emitted only when non-zero. No alarm.
- No infra change: the lake is public and the Lambda has no VPC.
- After Oskar's review of #458: a run's lake time is capped at 20 s
  (`LAKE_BUDGET_PER_RUN`, `LakeRun`), the read count is reset before each run,
  a lake error names the prefixed object, and `galexie_key::object_key` pins
  the lake key in a unit test CI runs.

## Design Decisions

### Emerged

1. **The lake is asked at every gap, the chain tip included.** Limiting it to
   ledgers older than the newest in our bucket needs that ledger from the
   doorbell, which the handler ignores today. Cost at the tip: one anonymous
   GET to `us-east-2` per doorbell. An occasional 1 in `LakeFallbackReads` at
   the tip means SDF's file landed first.
2. **A lake error is a gap, not an error.** A run must never fail because of
   the fallback; the bucket's own errors still fail it.
3. **Counted in a shared `LakeRun` (atomics), not in `RunStats`.** Keeps
   `reconcile.rs` unchanged.
4. **The lake is hard-coded and always on**, not the optional env-configured
   second bucket the Implementation planned. There is one pubnet environment,
   so a switch would be configuration nobody sets.
5. **A run gets 20 s of lake time, then misses are gaps** (from #458's
   review). A run commits its cursor only at its end; 32 slow lake reads
   (6 s each at worst) would outlive the 60 s timeout and save nothing, run
   after run. With the budget a slow lake slows a refill but never stops it.
