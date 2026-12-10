---
id: "0361"
title: "An Aquarius price_ohlcv_1m row (2026-11-10 14:16) carries close_usd = -9163636391 — likely an enrichment overflow"
type: BUG
status: backlog
related_adr: []
related_tasks: ["0345"]
tags: [layer-backend, priority-medium, effort-small, enrichment, data-correctness]
links:
  - "../active/0345_BUG_new-comet-pools-dropped-and-unregistered-pool-alarm-reads-ok.md"
  - "../../../packages/enrichment-worker/src/ch_enrich.rs"
history:
  - date: 2026-12-10
    status: backlog
    who: okarcz
    note: >
      Spawned from 0345: seen during the 2026-12-09 post-deploy checks of the
      11-10 14:16 minute, outside that task's scope.
---

# Negative close_usd on an Aquarius 1m row

## Summary

While checking the 2026-11-10 14:16 UTC minute for [[0345]] (2026-12-09), an
Aquarius `price_ohlcv_1m` row showed `close_usd = -9163636391`. Assets:
`11859153179585706086` vs `5209214538714742248`; `close` about `1.7e11`.
A negative USD price is impossible, and the API serves `close_usd`.

## Context

The magnitude of `close` suggests the enrichment multiply overflows (wraps)
for extreme ratios. Not yet confirmed; nothing else measured.

## Implementation

- Re-read the row on prod and find how `close_usd` is computed for it
  (`ch_enrich.rs`): type, multiply, cast.
- Count rows with `close_usd < 0` across every tier.
- Fix the computation (reject, saturate or skip such rows: decide), add a test,
  and repair the affected rows.

## Acceptance Criteria

- [ ] Root cause recorded here
- [ ] No row in any `price_ohlcv_*` tier has `close_usd < 0` after the repair
- [ ] A test pins the overflow case
