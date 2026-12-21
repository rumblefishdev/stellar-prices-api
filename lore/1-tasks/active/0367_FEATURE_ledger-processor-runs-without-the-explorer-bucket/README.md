---
id: "0367"
title: "FEATURE: the ledger processor runs without the explorer's bucket"
type: FEATURE
status: active
related_adr: ["0007"]
related_tasks: ["0366", "0365"]
tags: ["ledger-processor", "galexie", "s3", "lake", "effort-medium", "priority-medium"]
links:
  - https://github.com/rumblefishdev/soroban-block-explorer/tree/develop/lore/1-tasks/backlog/0685_RESEARCH_mainnet-ingestion-off-aws
  - https://github.com/rumblefishdev/stellar-prices-api/pull/458
  - https://github.com/rumblefishdev/soroban-block-explorer/pull/814
  - https://github.com/rumblefishdev/soroban-block-explorer/tree/develop/lore/1-tasks/blocked/0691_FEATURE_galexie-to-the-box-store.md
  - https://github.com/rumblefishdev/soroban-block-explorer/tree/develop/lore/1-tasks/backlog/0694_FEATURE_ansible-ingestion-role-and-indexer-cutover.md
  - https://github.com/rumblefishdev/soroban-block-explorer/tree/develop/lore/1-tasks/backlog/0696_OPS_retire-aws-ingestion.md
  - https://github.com/rumblefishdev/stellar-prices-api/pull/460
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
      Agreed with Oskar (review of #460): the processor moves to the box
      (ch-prod-01) as a service, with Galexie, in the explorer's cutover
      step 3; GHCR; our own IAM user; the lake after two minutes without the
      store. The review's findings are in: a rollback that can start the
      Lambda, Step 3 split, the alarms, the release path. Converted to a
      directory.
  - date: 2026-12-18
    status: active
    who: stkrolikiewicz
    note: >
      Activated for Step 2 and Step 3a, on the Lambda. 1a-1f and 3b follow
      after this PR merges.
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

## Agreed (2026-12-17, review of #460)

The processor moves to ch-prod-01 and runs there as a service, reading the box
store (versitygw) with the public lake as its fallback, in the same window as
Galexie (the explorer's cutover step 3). On the box it never reads the
explorer's bucket. The image is private on GHCR; the service has its own IAM
user. A store that does not answer for two minutes is a miss. Reasons, what
was not chosen, and the details agreed for 1a (client limits, the store
asked once a run, the clock in memory): `notes/S-processor-on-the-box.md`.

**Depends on the explorer:** its 0691 (Galexie to the box store) and 0694 (the
Ansible role that runs our container). Its 0696 (retire AWS ingestion) waits
for our 1f; that is to be written into 0696 too.

## Implementation Plan

Order: Step 2 and Step 3a (on the Lambda, now) → 1a–1d → 1e → 1f with 3b.

### Step 1: The processor as a service on the box

Each sub-step in full: `notes/G-service-on-the-box.md`.

- **1a.** A `serve` binary in `prices-ledger-processor` (needs a feature
  split: the S3 fetcher and the metric publish sit behind `lambda`).
- **1b.** An x86_64 image, built and pushed to GHCR by our release workflow.
- **1c.** Our own IAM user on the box, `PutMetricData` on `Prices/Ingest` only.
- **1d.** The container in the explorer's Ansible role, pinned by digest.
- **1e.** Cutover, with a rollback that can start the Lambda without the
  bucket: a temporary EventBridge schedule.
- **1f.** Retire the Lambda path right after 1e, with Step 3b: no week of
  waiting (decided 2026-12-21).

### Step 2: A missing primary source is a miss

Read `NoSuchBucket` as `Ok(None)`, so the lake is asked. With the schedule of
1e, the Lambda is then a rollback that works after the bucket is gone.

### Step 3: Our stacks deploy without the explorer's parameters

- **3a, with Step 2.** `ch-domain` and the network passphrase come from our
  own `/prices/{env}/*`, seeded by the operator as `initial-cursor` is. Two of
  the five `/platform/{env}/*` reads go.
- **3b, with 1f.** Remove the topic import and the queue's subscription, the
  bucket import, its `grantRead` and `BUCKET_NAME`, and the three SSM reads
  behind them. The Lambda runs on these until 1f.
- The explorer's 0696 must not remove its topic or those parameters before
  3b is deployed: our Compute and EventBridge deploys would fail, and
  CloudFormation must delete our subscription while the topic exists.

## Acceptance Criteria

- [x] **Step 2.** With the bucket gone, a run reads from the lake instead of
      failing (test).
- [x] **3a.** No template reads `ch-domain` or the passphrase from
      `/platform/{env}/*` (checked on `infra/cdk.out`).
- [ ] **1a.** A store that answers 403, 5xx or not at all fails the run; after
      two minutes of that the lake is read. A success or a 404 resets the
      clock (tests).
- [ ] **1a.** Over a range the Lambda has written, the service's rows in a
      scratch database equal production's, by count and hash per table.
- [ ] **1a.** Killed mid-run, the service resumes from the cursor without a gap.
- [ ] **1b.** The image reaches GHCR only through `deploy-production.yml`,
      with its approval; the package is private.
- [ ] **1c.** The box's keys can do `PutMetricData` on `Prices/Ingest` and
      nothing else.
- [ ] **1d.** The container runs by digest, with a memory limit counted in
      the box's budget, and reaches the store on its Docker network.
- [ ] **1e.** Every alarm that read Lambda or SQS metrics has a replacement
      or a recorded reason to go; none fires or goes dark unnoticed.
- [ ] **1e.** The rollback was run once: the schedule starts the Lambda, and
      it keeps the tip from the lake.
- [ ] **1f / 3b.** No template declares a `/platform/{env}/*` parameter;
      deployed before the explorer's 0696 removes its topic or the bucket.
- [ ] ADR 0007 § Amendment (2026-12-15) updated: the bucket is no longer
      needed.
- [ ] The deploy path of the service is in our deploy docs.
- [x] The explorer's 0696 says it waits for our 1f.

## Step 2 and Step 3a, as built (2026-12-18)

- **Step 2.** `S3Fetcher` maps the `NoSuchBucket` code to `Ok(None)`;
  `GetObjectError` has no variant for it. Real S3 answers 404 `NoSuchBucket`
  for a missing bucket, signed or anonymous (checked with curl and
  `soroban-admin`). Without the change the fetch fails with
  `unhandled error (NoSuchBucket)`.
- **Test:** `a_deleted_bucket_is_a_miss_and_the_lake_is_read` in
  `tests/public_lake_it.rs`, against real S3 and the real lake. The bucket is
  named `xn--…`, a prefix S3 refuses to create, so it never exists. It is a
  NET test, like 0366's lake test: CI's `cargo test --workspace` builds no
  `lambda` feature, so an offline S3 test would not run there either. 1a, which
  reworks this fetcher, needs offline S3 tests anyway (403, 5xx, timeouts).
- **3a.** `/prices/{env}/ch-domain` (Compute and EventBridge) and
  `/prices/{env}/stellar-network-passphrase` (Compute), the leaf names of the
  `/platform` ones. Synth: three `/platform` reads remain, all in Compute
  (bucket name, bucket ARN, topic ARN).
- **Release step:** `infra/README.md` § A release gains a step before the
  merge, creating any seed a release reads for the first time; §5 seeds both;
  the ledger-processor runbook checks them in preflight. The release that
  carries this change needs both parameters in production first.
