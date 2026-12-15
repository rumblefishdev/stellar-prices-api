---
id: "0367"
title: "FEATURE: the ledger processor runs without the explorer's bucket"
type: FEATURE
status: backlog
related_adr: ["0007"]
related_tasks: ["0366", "0365"]
tags: ["ledger-processor", "galexie", "s3", "lake", "effort-medium", "priority-medium"]
links:
  - https://github.com/rumblefishdev/soroban-block-explorer/tree/develop/lore/1-tasks/backlog/0685_RESEARCH_mainnet-ingestion-off-aws
  - https://github.com/rumblefishdev/stellar-prices-api/pull/458
history:
  - date: 2026-12-15
    status: backlog
    who: stkrolikiewicz
    note: >
      Spawned from 0366 after Oskar's review of #458: with the lake fallback the
      processor needs no kept files, but it still needs the bucket to exist.
---

# The ledger processor runs without the explorer's bucket

## Summary

Since 0366 a file missing from the explorer's `stellar-ledger-data` bucket is
read from the public lake. The bucket itself is still needed, in two ways, and
the explorer plans to remove it (its 0685 stage 2, ingestion on Hetzner). Make
the processor run without it before that happens.

## Context

- **Trigger.** Runs start from the bucket's PutObject events: S3 → SNS →
  `prices-ingest` SQS (`infra/src/lib/stacks/compute-stack.ts`). The message
  body is ignored; any doorbell starts a run from the cursor. Without the
  bucket nothing invokes the Lambda.
- **Missing bucket.** `S3Fetcher` maps only `NoSuchKey` to `Ok(None)`. A deleted
  bucket answers `NoSuchBucket`, an `Err`, and `FallbackFetcher` fails the run
  on a primary error before it asks the lake.
- What replaces the bucket is the explorer's choice in 0685 stage 2: an
  S3-compatible store on ch-prod-01 (versitygw), with the readers on the box.

## Implementation Plan

### Step 1: A trigger that does not need the bucket

Options, to choose with the explorer's stage-2 design:
- an EventBridge schedule (every minute; a run drains up to `maxIterations`);
- doorbells from the box when Galexie writes a file;
- the processor moving to the box with the other readers.

### Step 2: A missing primary source is a miss

Read `NoSuchBucket` (and an unreachable primary, if the primary moves to the
box) as `Ok(None)`, so the lake is asked; or drop the primary and read the box
store and the lake as the two sources.

## Acceptance Criteria

- [ ] With the bucket's events gone, runs still start and keep the tip.
- [ ] With the bucket gone, a run reads from the lake instead of failing (test).
- [ ] ADR 0007 § Amendment (2026-12-15) updated: the bucket is no longer needed.
- [ ] Done before the explorer removes the bucket (0685 stage 2).
