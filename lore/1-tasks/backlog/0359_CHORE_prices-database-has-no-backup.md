---
id: "0359"
title: "The prices database has no backup: the weekly Borg job covers only the explorer's database"
type: CHORE
status: backlog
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

**Size.** `prices` was 250 GiB on 2026-12-04 (explorer PR 784), including `_bak_`
tables ([[0105]], [[0177]]). Free space on the Storage Box is not measured.

## Implementation Plan

### Step 1: Measure

Size per table in `prices`, and `borg info` plus free space on the Storage Box.

### Step 2: Decide what to save

- **A: the small tables that cannot be rebuilt**, plus state tables such as
  `ingest_cursor`, `pool_registry` and `asset_metadata`. Cheap; after a loss,
  candles must be replayed.
- **B: all of `prices` without the `_bak_` tables.** Candles come back with the
  restore; needs room on the Storage Box and a longer backup run.

Start with A if B does not fit right away: A protects what would be lost for good.

### Step 3: Change the backup job (explorer repo)

- Cover `prices`. The script lists tables, writes the schema and writes the UUID
  map for one database, so it needs a second pass or a second job.
- It freezes a marker table first and fails without it. `ingest_cursor` looks
  right: the ledger processor writes it last, so a frozen cursor is never ahead
  of the candles. Check the other writers.
- Check that the job's ClickHouse user may read and freeze `prices`.

### Step 4: Prove it, then fix the docs

- Restore `prices` tables from one archive into a scratch ClickHouse.
- Correct ADR 0007, `docs/database-schema/database-schema-overview.md` and
  `docs/prices-api-general-overview.md`; add `prices` to the explorer's
  `docs/backups.md`.

## Acceptance Criteria

- [ ] Table sizes and Storage Box free space recorded; A or B chosen
- [ ] A scheduled run has produced an archive that contains the chosen tables
- [ ] `usd_rate` and `oracle_prices` restored from it, row counts checked
- [ ] No doc here claims a daily backup; the real schedule and scope are stated
- [ ] Our answer to explorer 0685 decision 2 is given with this in mind
