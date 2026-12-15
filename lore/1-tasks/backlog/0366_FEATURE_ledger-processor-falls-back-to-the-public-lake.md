---
id: "0366"
title: "FEATURE: the ledger processor falls back to the public lake"
type: FEATURE
status: backlog
related_adr: ["0007"]
related_tasks: ["0365", "0359", "0364"]
tags: ["ledger-processor", "galexie", "s3", "lake", "effort-small"]
links:
  - https://github.com/rumblefishdev/soroban-block-explorer/tree/develop/lore/1-tasks/backlog/0685_RESEARCH_mainnet-ingestion-off-aws
history:
  - date: 2026-12-14
    status: backlog
    who: stkrolikiewicz
    note: "Spawned from 0365: lake files gave the same rows in 8 of 8 windows."
---

# The ledger processor falls back to the public lake

## Summary

A ledger missing from the explorer's bucket is today a gap the processor waits
on. Read it from the public lake instead (`aws-public-blockchain`, `us-east-2`,
prefix `v1.1/stellar/ledgers/pubnet/`, same keys). Then a restored `prices`
refills from any point, we need not keep any files, so the explorer's S3
bucket can go (explorer 0685 stage 2), and losing ch-prod-01 with its files
does not stop the refill.

## Context

0365 compared the processor's rows from both sources over 80,000 ledgers:
equal. `sdex-backfill` already reads the lake.

## Implementation

- `S3Fetcher`: a second, optional bucket + key prefix + region (env), tried
  when the first returns `NoSuchKey`; unsigned requests for the lake.
- Decide when the fallback applies: only for keys older than the newest one in
  our bucket (a refill), or for every gap (also while our Galexie is down).
- A metric for objects read from the lake, so a fallback that runs all the time
  is seen.

## Acceptance Criteria

- [ ] A ledger deleted from our bucket is read from the lake (test).
- [ ] Lake reads are counted in a metric.
- [ ] ADR 0007 and the overviews say the refill does not depend on the
      explorer's retention.
