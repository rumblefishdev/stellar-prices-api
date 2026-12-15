---
id: "0365"
title: "RESEARCH: can the ledger processor refill from the public data lake?"
type: RESEARCH
status: completed
assignee: stkrolikiewicz
related_adr: ["0007"]
related_tasks: ["0359", "0364", "0366"]
tags: ["ledger-processor", "galexie", "s3", "backup", "retention"]
links:
  - https://github.com/rumblefishdev/soroban-block-explorer/tree/develop/lore/1-tasks/backlog/0685_RESEARCH_mainnet-ingestion-off-aws
history:
  - date: 2026-12-14
    status: active
    who: stkrolikiewicz
    note: >
      Created to test whether prices could stop depending on the explorer's
      ledger bucket, which explorer 0685 stage 2 removes: our answer to its
      decision 2 (0359) rests on the processor reading only that bucket.
  - date: 2026-12-14
    status: active
    who: stkrolikiewicz
    note: >
      Compared 8 windows (80,000 ledgers, protocols 26–30, all six venues):
      2,282,272 rows, equal from both sources; an A/A control shows the only
      difference, row order, is the process. notes/R-lake-equivalence.md.
      Spawned 0366 for the fallback itself.
  - date: 2026-12-15
    status: completed
    who: stkrolikiewicz
    note: >
      Verdict recorded here and in 0364; explorer 0685 decision 2 now reads
      35 days until 0366 ships, then none (the bucket goes in its stage 2).
      Harness kept as an ignored
      test (tests/lake_equivalence_it.rs).
---

# Can the ledger processor refill from the public data lake?

## Summary

After a restore of `prices`, the ledger processor catches up from
`ingest_cursor` by reading the explorer's ledger bucket only, so the bucket must
keep files as long as our oldest weekly archive is old: 35 days (0359). The
public lake (`aws-public-blockchain`, `v1.1/stellar/ledgers/pubnet/`) has the
same keys and config, but other bytes. If the processor emits the same rows from
lake files, a lake fallback means we need not keep files at all.

## Context

- Our fetchers: `S3Fetcher` (bucket from `BUCKET_NAME`, `NoSuchKey` = a gap) and
  `LocalDiskFetcher`. `sdex-backfill` already reads the lake.
- Explorer 0685 `notes/R-raw-files-readers-retention.md`: 38 of 40 sampled
  ledgers decode equal except the order of ledger-entry changes and
  `core_metrics invoke_time_nsecs`; 2 protocol-30 ledgers did not decode in the
  local CLI. A sample.
- Ledger 65,990,000: 86,875 bytes in our bucket, 87,048 in the lake.

## Implementation Plan

### Step 1: A/B harness

`tests/lake_equivalence_it.rs` (ignored): the same `Reconciler`, empty registries,
over one range twice (our files, lake files), with a sink that records every
row; compare the two recordings.

### Step 2: Windows

10,000-ledger windows chosen on purpose: the oldest in our bucket, the protocol
30 upgrade, the busiest, the newest, and ones with Phoenix and Comet trades.
Record size, how drawn, and what the sample cannot show.

### Step 3: Verdict

Equal → a lake fallback in `S3Fetcher` (prefix + bucket) is worth building, and
prices needs no kept files (0685 decision 2). Not equal → say what differs and why.

## Verdict (2026-12-14)

Lake files give the processor the same rows as our bucket's files
(`notes/R-lake-equivalence.md`, a sample of 80,000 ledgers chosen to include the
rare classes). A lake fallback is worth building (0366). Once it runs, a restore
of `prices` no longer needs the explorer's bucket to keep 35 days, and files on
ch-prod-01 (explorer 0685 stage 2) can be lost with the box without losing the
refill.

## Acceptance Criteria

- [x] Every window compared; result and its limits in `notes/`.
- [x] Verdict recorded here, and in 0359/0364 if it changes our answer
      (0364 notes that 0366 lifts the 35-day bound; 0359's answer holds until
      0366 ships, and explorer 0685 says so).

## Implementation Notes

- `packages/prices-ledger-processor/tests/lake_equivalence_it.rs` (`#[ignore]`,
  env `LAKE_EQ_*`): two `Reconciler::run_terminal` runs over local copies of
  the two sources, a recording `CandleSink`, multiset comparison.
- Files: our bucket by `aws s3 sync`, the lake by `curl` from `us-east-2`;
  every file checked with `zstd -t`. ~4 min per 10,000-ledger window.

## Issues Encountered

- **Weak AMM coverage with empty registries:** the first run of the oldest
  window had 44 AMM candles of 216,754. Fix: `LAKE_EQ_POOLS`, a TSV of
  `prices.pool_registry FINAL` loaded like the Lambda's cold start (1,012 pools).
- **Truncated downloads:** a restarted `curl` run left 48 lake files cut short,
  3 more failed outright; `zstd -t` found them, they were fetched again.
- **Row order differs between runs:** per-venue batches and new assets follow
  `HashMap` order; an A/A run of our files shows the same, so rows are
  compared as multisets.

## Design Decisions

### Emerged

1. **Pool registry from production, not empty:** without it the comparison
   says nothing about AMM venues; with it, both runs start from the same state.
2. **Harness stays as an ignored test:** 0366 can rerun it on any window.

## Future Work

- The fallback itself: 0366.
