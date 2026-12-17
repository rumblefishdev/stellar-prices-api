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
  - https://github.com/rumblefishdev/soroban-block-explorer/pull/814
history:
  - date: 2026-12-15
    status: backlog
    who: stkrolikiewicz
    note: >
      Spawned from 0366 after #458's review: with the lake fallback the
      processor needs no kept files, but it still needs the bucket to exist.
  - date: 2026-12-17
    status: backlog
    who: stkrolikiewicz
    note: >
      Decided: the processor moves to the box (ch-prod-01) as a service,
      with Galexie, in the explorer's cutover step 3. Step 1 rewritten; the
      schedule and box-doorbell options are dropped. Also decided: the
      image goes to GHCR, and an unreachable box store is an error first, a
      miss after two minutes without an answer. Converted to a directory;
      the reasons and the sub-steps are in notes/.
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

## Decision (2026-12-17)

The processor moves to ch-prod-01 and runs there as a service, reading the box
store (versitygw) with the public lake as its fallback, in the same window as
Galexie (the explorer's cutover step 3). The image goes to GHCR. A box store
that does not answer is an error first and a miss once it has not answered
for two minutes. Reasons, what was not chosen and what the code already allows:
`notes/S-processor-on-the-box.md`.

## Implementation Plan

Step 2 does not depend on the box and goes first, deployed to the Lambda.
Step 3 removes what the Lambda still runs on (its trigger, `BUCKET_NAME`), so
it lands with 1f, and before the explorer removes its topic (its 0696).

### Step 1: The processor as a service on the box

Each sub-step in full: `notes/G-service-on-the-box.md`.

- **1a.** A `serve` binary in `prices-ledger-processor`.
- **1b.** An x86_64 image on GHCR.
- **1c.** Credentials on the box for `cloudwatch:PutMetricData`.
- **1d.** The container in the explorer's Ansible role `ingestion`.
- **1e.** Cutover in the explorer's step-3 window, with its rollback.
- **1f.** Retire the Lambda path after a week without rollback.

### Step 2: A missing primary source is a miss

Read `NoSuchBucket` as `Ok(None)`, so the lake is asked. The Lambda then stays
usable as the rollback of 1e after the bucket is gone. The rule for a box
store that does not answer is built in 1a.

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

- [ ] On the box, the service keeps the tip from the box store with the
      bucket's events gone; over one range its rows equal the Lambda's.
- [ ] Killed mid-run, the service resumes from the cursor without a gap.
- [ ] The alarms that read the processor's metrics see the same series.
- [ ] With the bucket gone, a run reads from the lake instead of failing (test).
- [ ] A box store that does not answer fails the run; after two minutes
      without an answer the lake is read instead (test).
- [ ] ADR 0007 § Amendment (2026-12-15) updated: the bucket is no longer needed.
- [ ] No synthesized template declares a `/platform/{env}/*` SSM parameter, so
      Compute and EventBridge deploy with none of the explorer's (checked on
      `infra/cdk.out` after `infra:synth:production`).
- [ ] Deployed before the explorer removes its topic or the bucket (its 0696).
