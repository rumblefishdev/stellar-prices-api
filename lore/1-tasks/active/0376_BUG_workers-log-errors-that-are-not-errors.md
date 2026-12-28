---
id: "0376"
title: "BUG: the ledger processor and the enrichment worker log errors that are not errors"
type: BUG
status: active
assignee: karolkow
related_adr: []
related_tasks: ["0064", "0367"]
tags: ["observability", "clickhouse", "effort-small", "priority-low"]
links: []
history:
  - date: 2026-12-28
    status: active
    who: karolkow
    note: >
      Raised from a review of the alarms and logs of 2026-12-24 to 2026-12-28. Two sources of
      noise, no wrong data in either.
---

# The ledger processor and the enrichment worker log errors that are not errors

## Summary

Two places fill the logs with problems that do not exist: the ledger processor leaves about
11,500 broken pipe errors a day in ClickHouse's log, and the enrichment worker warns about a
"re-opened" month although nothing is wrong. A real error is hard to see among them. The data is
correct in both cases.

## Status: Active

**Current state:** not started.

## Context

**1. Broken pipe in ClickHouse's log.** `ClickHouseCursor::read`
(`packages/prices-ledger-processor/src/cursor/ch.rs`) reads the cursor with
`fetch_optional::<u64>()`. It stops at the first row and leaves the rest of the response unread,
so ClickHouse writes to a closed connection and logs the error. Measured: about 11,500 a day.

**2. The "re-opening an exhausted month" warning.** The re-check loop in
`packages/enrichment-worker/src/frontier.rs` calls `warn!` when a finished month has candidates
again: 104 times from 2026-12-24 to 2026-12-28. This is normal: a new reference price makes old
candles priceable.

## Implementation Plan

1. Read the cursor's response to its end (`fetch_all`, at most one row with `FINAL`). Keep the two
   outcomes apart, as today: a failed query is `Read`, no row is `Empty`.
2. Lower the log's level for a re-opened month. Keep the re-opening itself: without it those
   candles stay without a USD value.

## Acceptance Criteria

- [ ] The cursor's read leaves no broken pipe error in ClickHouse's log, shown on a local
      ClickHouse before and after
- [ ] A missing row still gives `Empty` and a failed query still gives `Read`
- [ ] A re-opened month is still re-opened and counted, and no longer logs a warning
- [ ] After the release, the daily count of broken pipe errors is recorded here

## Notes

- #483 (task 0367) also changes `cursor/ch.rs`. Agree the order with its author before the merge.
- Other `fetch_optional` calls in the workspace are out of scope unless the log shows them too.
