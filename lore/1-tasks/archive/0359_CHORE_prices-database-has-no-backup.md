---
id: "0359"
title: "The prices database has no backup: the weekly Borg job covers only the explorer's database"
type: CHORE
status: completed
assignee: stkrolikiewicz
related_adr: ["0007"]
related_tasks: ["0105", "0167", "0177", "0286"]
tags: [layer-infra, priority-high, effort-medium]
links:
  - "https://github.com/rumblefishdev/soroban-block-explorer/blob/develop/infra-hetzner/ansible/roles/backup/templates/ch-backup.sh.j2"
  - "https://github.com/rumblefishdev/soroban-block-explorer/blob/develop/docs/backups.md"
history:
  - date: 2026-12-07
    status: backlog
    who: stkrolikiewicz
    note: >
      Found while reading the explorer's backup docs around the ch-prod-01
      reboot. From code and docs only, nothing measured on the box yet.
  - date: 2026-12-08
    status: active
    who: stkrolikiewicz
    note: >
      Activated. Steps 1 and 2 done: sizes measured on the box, scope B chosen
      (all of prices without the leftover tables, about 115 GB; the Storage Box
      has 3.1 TB free). Step 3 gained three traps read from the backup script.
  - date: 2026-12-09
    status: active
    who: stkrolikiewicz
    note: >
      Step 3 done: explorer #788 merged and deployed to ch-prod-01, then the job
      run by hand (14:36–15:53 CET). Archive prices-20261209T141116Z: 115.4 GB,
      88.9 GB stored, 42 min; the 47 leftover tables skipped, ch-* count
      unchanged. First scheduled run: Sunday 2026-12-13 03:30 UTC.
  - date: 2026-12-14
    status: active
    who: stkrolikiewicz
    note: >
      Restore drill from the first scheduled archive, prices-20261213T043143Z,
      into a throwaway ClickHouse 26.3 on the box (no network, own data dir):
      every part attached (usd_rate 179, oracle_prices 20). Against production
      up to the archive's last row, FINAL: usd_rate 301,040 rows, content hash
      equal; oracle_prices 967,652 rows, equal but for 2 Reflector readings of
      04:30:00 that production re-wrote after the backup (same price, raw_data
      {"asset":…} → {"symbol":…}).
  - date: 2026-12-14
    status: active
    who: stkrolikiewicz
    note: >
      Step 4 docs: ADR 0007 amended (weekly, up to 7 days; B7 resolved), the
      database-schema and general overviews corrected. Explorer's
      docs/backups.md already had prices (explorer 0686). Left: 0685 decision 2.
  - date: 2026-12-14
    status: active
    who: stkrolikiewicz
    note: >
      Answered explorer 0685 decision 2: a lifecycle on the ledger bucket at 35
      days, not the proposed 30. The ledger processor reads only that bucket, so
      a restored prices refills only from kept files, and one missed Sunday run
      makes the oldest of the 4 weekly archives ~35 days old. Spawned 0364 for
      the docs once the lifecycle ships.
  - date: 2026-12-15
    status: completed
    who: stkrolikiewicz
    note: >
      All five criteria met; closed after #455 merged (ADR 0007 amendment, both
      overviews). The 35-day answer to explorer 0685 decision 2 lasts until
      0366 ships: from then the processor refills from the public lake and
      needs no kept files (0365, 0366; 0364 closed in 0366's PR).
---

# The prices database has no backup

## Summary

The backup job on ch-prod-01 saves only the explorer's `default` database. If
the box or its disk is lost, `prices` is gone, and part of it cannot be rebuilt.
Back up at least that part, prove that it restores, and correct our docs, which
say we have a daily backup.

## Context

**What runs today.** The explorer's `ch-backup.sh.j2` has `readonly DB="default"`
and runs weekly (Sunday 03:30 UTC, four weeks kept), to a Hetzner Storage Box.

**What our docs say.** ADR 0007 and both overviews say "daily Borg", managed by
the explorer. Neither half is true for `prices`: the job is weekly, and it does
not include us.

**What cannot be rebuilt:**

- `usd_rate`: kept forever because its readings "cannot be re-derived after the
  fact" ([[0167]]). Tiny: about 2.3 MiB a year by the schema overview's estimate.
- `oracle_prices`, the rows from polling Reflector every 5 minutes. A missed
  poll cannot be repeated.

**What can be rebuilt.** Candles replay from ledgers. The [[0286]] runbook puts a
whole re-ingest at about 18 days on a home line, and at hours on an EC2 in
us-east-2 (an estimate). The manual repairs would have to be redone on top.

**That replay may get harder.** ADR 0007 counts on the explorer keeping raw
ledger files in S3 forever. Explorer task 0685 (decision 2) proposes deleting
them after 30 days and needs our agreement. The public ledger archive, which
`sdex-backfill` reads, would remain.

## Measurements (2026-12-08, read-only)

Active parts in `prices`, 268 GB (250 GiB) in all:

| Group | Tables | Size |
|---|---|---|
| Candles (`price_ohlcv_1m` … `1M`) | 7 | 115.2 GB |
| Other live tables, of which `backfill_sdex_ledgers` is 260 MB | 14 | 0.3 GB |
| Leftovers (`bak` or `0139` in the name) | 47 | 152.7 GB |

- `usd_rate` is 2.3 MB and `oracle_prices` 31 MB.
- **Storage Box:** 5.0 TB, 1.9 TB used, **3.1 TB free**. The explorer's Borg
  repository is 617 GB of that, after deduplication.
- **Growth:** 104.9 of the 107.3 GiB of candle parts date from 2026-11-18, the
  day of [[0242]]'s delete; everything written since is 2.4 GiB. Expect 1–2 GB in
  a normal week, and up to the full 115 GB after a campaign like that one.
- **Run time:** the explorer's run takes 37 minutes. On 2026-10-04 it pushed
  332 GB of new data in 2 h 9 min, so our first run should add about 45 minutes
  (estimate).

## Decision (2026-12-08): scope B

All of `prices` without the leftovers. It fits: even if a campaign rewrote
everything every week, the four archives kept would take about 460 GB. After a
loss, the candles and their manual repairs come back with the restore.

Still open: a weekly run can lose up to seven days of `usd_rate` and
`oracle_prices` for good. Scope A is about 60 MB without
`backfill_sdex_ledgers`, so a daily run of it is cheap to add later.

## Implementation Plan

### Step 1: Measure (done)

Size per table in `prices`, and `borg info` plus free space on the Storage Box.

### Step 2: Decide what to save (done: B)

- **A: the small tables that cannot be rebuilt**, plus state tables such as
  `ingest_cursor`, `pool_registry` and `asset_metadata`. Cheap; after a loss,
  candles must be replayed.
- **B: all of `prices` without the `_bak_` tables.** Candles come back with the
  restore; needs room on the Storage Box and a longer backup run.

### Step 3: Change the backup job (explorer repo) (done: explorer #788)

- Cover `prices`. The script lists tables, writes the schema and writes the UUID
  map for one database, so it needs a second pass or a second job.
- It freezes a marker table first and fails without it. `ingest_cursor` looks
  right: the ledger processor writes it last, so a frozen cursor is never ahead
  of the candles. Check the other writers.
- The job's ClickHouse user is `default`, which may already read and freeze
  `prices`.
- Select tables by leaving out names that match `bak|0139`, so that a new table
  is saved by default. `_bak_` alone misses `price_ohlcv_1m__pre0139` and others.
- **Do not name a second archive `ch-…`.** `borg prune` keeps only the last
  archive of each week in the whole `ch-*` glob, so ours would push out the
  explorer's. Use one archive for both databases, or another prefix with its own
  prune.
- `_schema.sql` holds only MergeTree tables and dictionaries. `prices` also has
  13 materialized views and 8 views, and the restore needs them, created after
  the data is attached.
- A failure in `prices` must not stop the explorer's backup.

### Step 4: Prove it, then fix the docs

- Restore `prices` tables from one archive into a scratch ClickHouse.
- Correct ADR 0007, `docs/database-schema/database-schema-overview.md` and
  `docs/prices-api-general-overview.md`; add `prices` to the explorer's
  `docs/backups.md`.

## Acceptance Criteria

- [x] Table sizes and Storage Box free space recorded; A or B chosen (B)
- [x] A scheduled run has produced an archive that contains the chosen tables
      (a manual run of the deployed job on 2026-12-09, as agreed in explorer #788:
      `prices-20261209T141116Z`)
- [x] `usd_rate` and `oracle_prices` restored from it, row counts checked
      (2026-12-14, from `prices-20261213T043143Z`; history has the numbers)
- [x] No doc here claims a daily backup; the real schedule and scope are stated
      (ADR 0007 amended; both overviews corrected)
- [x] Our answer to explorer 0685 decision 2 is given with this in mind
      (35 days, recorded in 0685 on 2026-12-14)
