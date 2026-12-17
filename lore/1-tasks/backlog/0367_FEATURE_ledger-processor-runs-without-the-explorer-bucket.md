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
      Spawned from 0366 after #458's review: with the lake fallback the
      processor needs no kept files, but it still needs the bucket to exist.
---

# The ledger processor runs without the explorer's bucket

## Summary

Since 0366 a file missing from the explorer's `stellar-ledger-data` bucket is
read from the public lake. The bucket itself is still needed, in three ways, and
the explorer plans to remove it (its 0685 stage 2, ingestion on Hetzner). Make
the processor run, and our stacks deploy, without it before that happens.

## Context

- **Trigger.** Runs start from the bucket's PutObject events: S3 → SNS →
  `prices-ingest` SQS (`infra/src/lib/stacks/compute-stack.ts`). The message
  body is ignored; any doorbell starts a run from the cursor. Without the
  bucket nothing invokes the Lambda.
- **Missing bucket.** `S3Fetcher` maps only `NoSuchKey` to `Ok(None)`. A deleted
  bucket answers `NoSuchBucket`, an `Err`, and `FallbackFetcher` fails the run
  on a primary error before it asks the lake.
- **Deploy.** Compute reads five `/platform/{env}/*` SSM parameters at deploy
  (`compute-stack.ts`, "Deploy-time SSM reads"): the bucket's name and ARN
  (`BUCKET_NAME`, the `grantRead`), the topic's ARN (the queue's
  subscription), `ch-domain` and the network passphrase. EventBridge reads
  `ch-domain` too (`eventbridge-stack.ts`). All five belong to the explorer's
  Compute stack, which creates them only while it has a bucket; the topic's
  goes with the topic (its 0696 step 1). Synth still passes, but
  CloudFormation resolves the parameters when it creates the change set, so
  our next deploy fails.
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

### Step 3: Our stacks deploy without the explorer's parameters

- Remove the topic import and the queue's subscription (with Step 1), the
  bucket import, its `grantRead` and the explorer's `BUCKET_NAME` (with
  Step 2), and the three SSM reads behind them.
- `ch-domain` and the passphrase: from our own `/prices/{env}/*`, seeded by
  the operator as `initial-cursor` is, or from `envs/production.json`; or the
  explorer keeps publishing those two without a bucket.
- Deploy this before the explorer removes its topic, so CloudFormation deletes
  our subscription while the topic still exists.

## Acceptance Criteria

- [ ] With the bucket's events gone, runs still start and keep the tip.
- [ ] With the bucket gone, a run reads from the lake instead of failing (test).
- [ ] ADR 0007 § Amendment (2026-12-15) updated: the bucket is no longer needed.
- [ ] No synthesized template declares a `/platform/{env}/*` SSM parameter, so
      Compute and EventBridge deploy with none of the explorer's (checked on
      `infra/cdk.out` after `infra:synth:production`).
- [ ] Deployed before the explorer removes its topic or the bucket (its 0696).
