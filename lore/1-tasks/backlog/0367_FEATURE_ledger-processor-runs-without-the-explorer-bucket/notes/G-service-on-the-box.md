---
title: 'Step 1 in full: the processor as a service on the box'
type: generation
status: developing
spawned_from: notes/S-processor-on-the-box.md
tags: [ledger-processor, hetzner]
links:
  - https://github.com/rumblefishdev/soroban-block-explorer/pull/814
history:
  - date: 2026-12-17
    status: developing
    who: stkrolikiewicz
    note: 'Sub-steps 1a-1f as planned on 2026-12-17.'
---

# Step 1 in full

## 1a. A `serve` binary in `prices-ledger-processor`

- `reconciler.run` in a loop: at once after a run that stored ledgers, a short
  wait after one that found nothing.
- The box store as primary, through an S3 endpoint from the environment;
  ClickHouse over plain HTTP (`ClickHouseSink::plaintext`).
- The rule for a store that does not answer: an error first, a miss once it
  has not answered for two minutes (`S-processor-on-the-box.md`). The primary
  client gets time limits; today only the lake's has them.
- From the review of the explorer's `serve` (#814), what a service needs that
  the Lambda got for free:
  - a time limit on each run and on each metric send (the Lambda's function
    timeout did both);
  - a growing wait after failures in a row;
  - required configuration, with no local defaults;
  - the process ends if a background task does.

## 1b. An x86_64 image on GHCR

The box is x86_64, the Lambdas arm64.

## 1c. Credentials on the box

For `cloudwatch:PutMetricData`: the explorer's box role (its 0692) or one of
ours. To settle with that task.

## 1d. The container

In the explorer's Ansible role `ingestion` (its 0694 plans for "indexer and
processor containers"), with a memory limit inside the box's budget. The
processor is not yet counted in that budget.

## 1e. Cutover

In the explorer's step-3 window:

1. Galexie moves to the box store.
2. Disable the Lambda's SQS event source mapping.
3. Start the service; it continues from the ClickHouse cursor.

Never both at once. _Rollback:_ stop the service, re-enable the mapping; the
Lambda reads the lake (0366), never the box.

## 1f. Retire the Lambda path

After a week without rollback: the function, the `prices-ingest` queue and its
subscription (with Step 3).
