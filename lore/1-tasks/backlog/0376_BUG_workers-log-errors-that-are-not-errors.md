---
id: "0376"
title: "BUG: the ledger processor and the enrichment worker log errors that are not errors"
type: BUG
status: backlog
related_adr: ["0292"]
related_tasks: ["0064", "0367", "0154"]
tags: ["observability", "clickhouse", "effort-small", "priority-low"]
links: []
history:
  - date: 2026-12-28
    status: active
    who: karolkow
    note: >
      Raised from a review of the alarms and logs of 2026-12-24 to 2026-12-28. Two sources of
      noise, no wrong data in either.
  - date: 2026-12-30
    status: active
    who: karolkow
    note: >
      The cause of the month's warning was not a new reference price: the month never changed. The log
      now says so, and a second false warning from the same re-check is gone.
  - date: 2026-12-30
    status: backlog
    who: karolkow
    note: >
      Back to the backlog without an assignee: 0154 goes first. The code is written, reviewed and
      green in CI, and waits unmerged in the draft PR #485.
---

# The ledger processor and the enrichment worker log errors that are not errors

## Summary

Two places fill the logs with problems that do not exist: the ledger processor leaves about
11,500 broken pipe errors a day in ClickHouse's log, and the enrichment worker warns that an old
month "gained work" although nothing changed. A real error is hard to see among them. The data is
correct in both cases.

## Status: Backlog

**Current state:** the code waits in the draft PR #485, not merged, so production still logs these
errors. The sections below describe that PR. What is left: merge `develop` into its branch, merge the
PR, release it, and record the count.

0154 does not replace this task. It gives more candles a USD price, so fewer stay in an old month,
but not zero, and it does not touch the cursor's read.

## Context

**1. Broken pipe in ClickHouse's log.** `ClickHouseCursor::read`
(`packages/prices-ledger-processor/src/cursor/ch.rs`) read the cursor with `fetch_optional`, which
closes the connection once it has the row. ClickHouse sends the end of the response separately, so
it sometimes writes to a closed connection and logs the error. Measured on production, 2026-12-27:
11,475 of the 11,746 broken pipe errors came from this query, which ran 17,571 times. The other
errors came from the explorer's queries. They started with the move to the box (0367): 189 on
2026-12-22, 11,772 on 2026-12-24.

**2. The "gained work" warning.** A month is marked `exhausted` also when candles stay in it that
the worker cannot price: most have a quote asset it has no path for (0154). A week later the re-check in `packages/enrichment-worker/src/frontier.rs` finds
those same candles, re-opens the month and said that it "gained work". Measured from 2026-12-14 to
2026-12-28: 274 re-openings, and in the 144 with an earlier count to compare the number of candles was
the same. None of the sweeps in that time priced a candle.

**3. A second warning from the same re-check.** The re-check counts and prices nothing by design, yet
each one also warned "enriched 0 rows despite a non-empty backlog".

## Implementation

1. The cursor reads the response to its end (`fetch_all`). A failed query is still `Read`, no row is
   still `Empty`. A response cut after the row was read as a value; now it is `Read`, and
   the run is tried again.
2. The log of a re-opened month is `info` and says that the month still has candles without a USD
   value. The month is still re-opened: a reference price can appear later.
3. A pass that may do no work no longer warns that it priced nothing. A pass that tried still warns.

## Acceptance Criteria

The first three are met on the PR's branch, and open until it is merged.

- [ ] The cursor's read leaves no broken pipe error in ClickHouse's log, shown on a local
      ClickHouse before and after
- [ ] A missing row still gives `Empty` and a failed query still gives `Read`
- [ ] A re-opened month is still re-opened and counted, and no longer logs a warning
- [ ] After the release, the daily count of broken pipe errors is recorded here

## The count after the release

Read-only, on production's ClickHouse, for a full day after the release. Before the change it gave
11,475 for the cursor's query (2026-12-27); the target is 0.

```sql
SELECT q.user, count() AS errors, any(q.query) AS query
FROM system.query_log AS q
WHERE q.event_date = yesterday() AND q.type != 'QueryStart'
  AND q.query_id IN (
    SELECT query_id FROM system.text_log
    WHERE event_date = yesterday() AND level <= 'Error' AND message LIKE '%Broken pipe%')
GROUP BY q.user, q.normalized_query_hash
ORDER BY errors DESC
```

## Design Decisions

### From Plan

1. **Read to the end with `fetch_all`**: `clickhouse` 0.15 also stops after the first row, so an
   upgrade does not help.

### Emerged

2. **The log says what is true, not only at a lower level**: the plan kept the text, but the month did
   not gain work.
3. **No comparison with the stored count**: it would show a backfill into an old month at once, for one
   more rule in the code. The count is in the log line.
4. **The re-check's second warning goes too**: it is false every time.

## Notes

- #483 (task 0367) also changes `cursor/ch.rs`, in other lines. A trial merge had no conflict.
- The warnings of a sweep that tried an old month and priced nothing stay: they are true.
- Other `fetch_optional` and `fetch_one` calls stay: production's log shows none of them.
