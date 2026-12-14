---
id: "0365"
title: "RESEARCH: can the ledger processor refill from the public data lake?"
type: RESEARCH
status: active
assignee: stkrolikiewicz
related_adr: ["0007"]
related_tasks: ["0359", "0364"]
tags: ["ledger-processor", "galexie", "s3", "backup", "retention"]
links:
  - https://github.com/rumblefishdev/soroban-block-explorer/tree/develop/lore/1-tasks/backlog/0685_RESEARCH_mainnet-ingestion-off-aws
history:
  - date: 2026-12-14
    status: active
    who: stkrolikiewicz
    note: >
      Created to test whether the explorer's ledger bucket could keep files
      for days, not 35 days: our answer to explorer 0685 decision 2 (0359)
      rests on the processor reading only that bucket.
  - date: 2026-12-14
    status: active
    who: stkrolikiewicz
    note: >
      Compared 8 windows (80,000 ledgers, protocols 26–30, all six venues):
      2,282,272 rows, equal from both sources; an A/A control shows the only
      difference, row order, is the process. notes/R-lake-equivalence.md.
      Spawned 0366 for the fallback itself.
---

# Can the ledger processor refill from the public data lake?

## Summary

After a restore of `prices`, the ledger processor catches up from
`ingest_cursor` by reading the explorer's ledger bucket only, so the bucket must
keep files as long as our oldest weekly archive is old: 35 days (0359). The
public lake (`aws-public-blockchain`, `v1.1/stellar/ledgers/pubnet/`) has the
same keys and config, but other bytes. If the processor emits the same rows from
lake files, a lake fallback lets the bucket keep only days.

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

`tests/lake_equivalence.rs` (ignored): the same `Reconciler`, empty registries,
over one range twice (our files, lake files), with a sink that records every
row; compare the two recordings.

### Step 2: Windows

10,000-ledger windows chosen on purpose: the oldest in our bucket, the protocol
30 upgrade, the busiest, the newest, and ones with Phoenix and Comet trades.
Record size, how drawn, and what the sample cannot show.

### Step 3: Verdict

Equal → a lake fallback in `S3Fetcher` (prefix + bucket) is worth building, and
0685 decision 2 could go below 35 days. Not equal → say what differs and why.

## Verdict (2026-12-14)

Lake files give the processor the same rows as our bucket's files
(`notes/R-lake-equivalence.md`, a sample of 80,000 ledgers chosen to include the
rare classes). A lake fallback is worth building (0366). Once it runs, a restore
of `prices` no longer needs the explorer's bucket to keep 35 days, and files on
ch-prod-01 (explorer 0685 stage 2) can be lost with the box without losing the
refill.

## Acceptance Criteria

- [x] Every window compared; result and its limits in `notes/`.
- [ ] Verdict recorded here, and in 0359/0364 if it changes our answer.
