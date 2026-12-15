---
id: "0364"
title: "DOCS: the ledger-file replay window is 35 days once the explorer's lifecycle ships"
type: DOCS
status: backlog
related_adr: ["0007"]
related_tasks: ["0359", "0365", "0366"]
tags: ["docs", "backup", "s3", "effort-small", "priority-low"]
links:
  - https://github.com/rumblefishdev/soroban-block-explorer/tree/develop/lore/1-tasks/backlog/0685_RESEARCH_mainnet-ingestion-off-aws
history:
  - date: 2026-12-14
    status: backlog
    who: stkrolikiewicz
    note: "Spawned from 0359: our answer to explorer 0685 decision 2 was 35 days."
---

# The ledger-file replay window is 35 days once the explorer's lifecycle ships

## Summary

Our docs say OHLCV data replays from the explorer's ledger bucket for any
window, because the explorer keeps the files forever (its ADR 0006). We agreed
(0359, explorer 0685 decision 2) to a 35-day lifecycle on that bucket. Once it
is deployed, replay reaches back 35 days only, and the docs must say so.

## Context

The ledger processor reads only that bucket (`S3Fetcher`, `BUCKET_NAME`); a
missing file is a gap it waits on. 35 days covers the oldest of the 4 weekly
`prices-<stamp>` archives even after one missed Sunday run.

Once 0366 ships (a missing file is read from the public lake, which gave the
processor the same rows in 0365), replay is not bounded by the bucket: the
docs then say replay reads the lake, and the bucket may keep a few days only
(explorer 0685 decision 2 says so). Write whichever holds when this runs.

## Implementation

Gate: the lifecycle is live on `production-stellar-ledger-data`. Then change
"indefinite retention" and "replay of arbitrary windows" to 35 days in:

- ADR 0007 (§ Amendment (2026-12-14) and the replay claims);
- `docs/database-schema/database-schema-overview.md` (§9 backup bullet, risk
  table: cross-cloud outage and backup RPO rows);
- `docs/prices-api-general-overview.md` (same risk rows).

## Acceptance Criteria

- [ ] No doc claims replay beyond 35 days or indefinite retention of the
      explorer's ledger files.
