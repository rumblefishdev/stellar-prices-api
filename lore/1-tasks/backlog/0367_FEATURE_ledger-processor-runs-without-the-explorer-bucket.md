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
      miss only after failures in a row.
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
store (versitygw) with the public lake as its fallback. It moves in the same
window as Galexie (the explorer's cutover step 3, its 0691), not before: on
the box it must never read S3, because it reads each file 6–7 times (~50–58 USD
a month of egress, the explorer's stage-2 plan). Not chosen: an EventBridge
schedule or doorbells from the box, both of which keep the Lambda and make the
lake the source of every new file.

What the code already allows (read on `efa2bfe5`):

- `Reconciler<Fetcher, Cursor, Sink>` is generic and the Lambda only wraps
  `reconciler.run(max_iterations)`; `bin/cli.rs` already drives the same loop
  outside Lambda. No move-only PR is needed first.
- `ClickHouseSink::plaintext(url)` exists beside `from_lambda_env()` (mTLS).
- Metrics go out with `PutMetricData` already (`metrics::publish`), not EMF.
- `FallbackFetcher<primary, lake>` takes any primary: the box store replaces
  the explorer's bucket.

The explorer's indexer made the same move in its 0693 (#814); its review
found what a service needs that a Lambda got for free.

## Implementation Plan

Step 2 does not depend on the box and goes first, deployed to the Lambda.
Step 3 removes what the Lambda still runs on (its trigger, `BUCKET_NAME`), so
it lands with 1f, and before the explorer removes its topic (its 0696).

### Step 1: The processor as a service on the box

- **1a. A `serve` binary** in `prices-ledger-processor`: `reconciler.run` in a
  loop (at once after a run that stored ledgers, a short wait after one that
  found nothing), the box store as primary through an S3 endpoint from the
  environment, ClickHouse over plain HTTP. From #814's review: a time limit
  on each run and on each metric send (the Lambda's timeout did both),
  a growing wait after failures in a row, required configuration with no
  local defaults, and the process ends if a background task does.
- **1b. An x86_64 image on GHCR.** The box is x86_64, the Lambdas arm64. The
  explorer's plan still lists the registry as open for its own image (its
  0693 PR c).
- **1c. Credentials on the box** for `cloudwatch:PutMetricData`: the
  explorer's box role (its 0692) or one of ours; to settle with that task.
- **1d. The container** in the explorer's Ansible role `ingestion` (its 0694
  plans for "indexer and processor containers"), with a memory limit inside
  the box's budget. The processor is not yet counted in that budget.
- **1e. Cutover**, in the explorer's step-3 window: Galexie moves to the box
  store; disable the Lambda's SQS event source mapping; start the service,
  which continues from the ClickHouse cursor. Never both at once.
  _Rollback:_ stop the service, re-enable the mapping; the Lambda reads the
  lake (0366), never the box.
- **1f. Retire the Lambda path** after a week without rollback: the function,
  the `prices-ingest` queue and its subscription (with Step 3).

### Step 2: A missing primary source is a miss

Read `NoSuchBucket` as `Ok(None)`, so the lake is asked. The Lambda then stays
usable as the rollback of 1e after the bucket is gone.

On the box, a store that does not answer is an error first: the run fails and
is retried, as the explorer's `serve` does. Only after failures in a row (the
number is set in 1a) is it a miss, and the lake is asked. A restart of
versitygw takes seconds (the explorer's 0690 box tests) and must not switch
the processor to the lake, or `LakeFallbackReads` stops meaning that something
is wrong. A store that stays down stops Galexie too, so the lake is then the
only source of new ledgers. How late the lake is has not been measured.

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
- [ ] A box store that fails once fails the run; one that keeps failing is
      read from the lake (test).
- [ ] ADR 0007 § Amendment (2026-12-15) updated: the bucket is no longer needed.
- [ ] No synthesized template declares a `/platform/{env}/*` SSM parameter, so
      Compute and EventBridge deploy with none of the explorer's (checked on
      `infra/cdk.out` after `infra:synth:production`).
- [ ] Deployed before the explorer removes its topic or the bucket (its 0696).
