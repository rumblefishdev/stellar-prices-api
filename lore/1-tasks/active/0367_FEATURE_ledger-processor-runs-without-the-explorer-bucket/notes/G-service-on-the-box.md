---
title: 'Step 1 in full: the processor as a service on the box'
type: generation
status: developing
spawned_from: notes/S-processor-on-the-box.md
tags: [ledger-processor, hetzner]
links:
  - https://github.com/rumblefishdev/soroban-block-explorer/pull/814
  - https://github.com/rumblefishdev/stellar-prices-api/pull/460
history:
  - date: 2026-12-17
    status: developing
    who: stkrolikiewicz
    note: 'Sub-steps 1a-1f, with the findings of the review of #460.'
  - date: 2026-12-21
    status: developing
    who: stkrolikiewicz
    note: '1b: the package is public (stkrolikiewicz, accepted by okarcz on review of #467).'
  - date: 2026-12-22
    status: developing
    who: stkrolikiewicz
    note: '1e: a new image on the box before the cutover, one that sends the lag.'
---

# Step 1 in full

## 1a. A `serve` binary in `prices-ledger-processor`

- **A feature split first.** `S3Fetcher`, `metrics::publish` and the main
  binary sit behind `lambda`, which pulls in `lambda_runtime`. The fetcher and
  the publish move to a feature both binaries use.
- `reconciler.run()` in a loop, never `run_terminal()` (that one flushes the
  open minute as PARTIAL; `bin/cli.rs` uses it): at once after a run that
  stored ledgers, a short wait after one that found nothing.
- The box store as primary, through an S3 endpoint from the environment;
  ClickHouse over plain HTTP (`ClickHouseSink::plaintext`).
- The two-minute rule and what resets it (`S-processor-on-the-box.md`,
  agreed 5, with the client's limits and the rest in agreed 9-11).
- From the review of the explorer's `serve` (#814), what a service needs that
  the Lambda got for free:
  - a time limit on each run and on each metric send;
  - a growing wait after failures in a row;
  - required configuration, with no local defaults;
  - the process ends if a background task does.
- **Rows equal the Lambda's.** The two never run at once, so: the service
  against a scratch database, over a range the Lambda has already written,
  compared with production by count and hash per table. The explorer did
  this for #814.

## 1b. An x86_64 image on GHCR

- The box is x86_64, the Lambdas arm64.
- Built and pushed by our `deploy-production.yml`, behind its approval, so a
  new version reaches production only through our release.
- The package is public (changed from private on 2026-12-21). The box pulls
  with no token. No secret and no setting goes into the image.

## 1c. Credentials on the box

Our own IAM user, in our CDK: `cloudwatch:PutMetricData`, limited to the
`Prices/Ingest` namespace. Its keys go to the box's secrets. Not the
explorer's box role (its 0692).

## 1d. The container

- In the explorer's Ansible role `ingestion` (its 0694), which pins the
  image by digest. A new digest is a change in that repository: the release
  ends there, and our deploy docs say so.
- A memory limit inside the box's budget. The processor is not yet counted
  in that budget.
- **Required:** the container reaches the store. versitygw listens on
  `127.0.0.1:7070` and on its own Docker network (`versitygw`,
  172.31.201.16/28), so the container joins that network.

## 1e. Cutover

In the explorer's step-3 window.

Before it:

- Create the rollback's trigger, disabled: an EventBridge schedule that
  invokes the Lambda every minute. After Galexie leaves the bucket there are
  no doorbells, so re-enabling the SQS mapping would start nothing.
  The schedule's target sends a constant input with one record,
  `{"Records":[{}]}`: the handler takes only an `SqsEvent` and runs the
  reconciler once per record, so a plain scheduled event fails to parse and
  an empty `Records` starts no run.
  **Built on 2026-12-22**: `infra/src/lib/rollback-schedule.ts`, the rule
  `prices-production-ledger-processor-rollback`. It must be released before the
  window. The three inputs were parsed with the handler's `SqsEvent`
  (`aws_lambda_events` 0.16.1): one record, no records, an error.
- Release the two alarms (below). **Built on 2026-12-22.**
- **Put an image that sends `IngestionLagSeconds` on the box.** The one pinned
  on 2026-12-22, of `prod-2026-12-22-2`, does not: the metric (#473) was merged
  after that release. Releasing it is not enough, because a release does not
  change the box.
  1. Release #473. The run's summary prints the digest, job `box-image`.
  2. Put that digest, and the release's name in the comment above it, in the
     explorer's `docker-compose.prices.yml`, by pull request.
  3. Run its role with `--tags ingestion` and pull the image on the box (its
     `infra-hetzner/README.md`, "Prices' processor on the box", Prepare).

  Nothing fails if this is skipped. The service runs, but its lag is never sent:
  an alarm on it would fire on missing data, and without one only
  `rollup-freshness-1m` notices a stall.

Then:

1. Galexie moves to the box store.
2. Once the queue is empty, disable the Lambda's SQS event source mapping. A
   doorbell left in it fires `ledger-processor-lag`.
3. Wait out the function timeout (60 s): disabling the mapping does not stop
   an invocation in flight. Only then is "never both at once" true.
4. Start the service; it continues from the ClickHouse cursor.
5. Check that the cursor reaches the newest file in the store. Between 1 and
   4 nothing ingests; how long that is, is read off at the cutover.

_Rollback:_ stop the service, enable the schedule. The Lambda reads the lake
(0366), never the box. It works whether Galexie or only our service broke.
The steps, and what to watch for: `docs/runbooks/deploy-ledger-processor.md`
§ Back from the box to this Lambda.

### Alarms at the cutover

`G-alarms-on-the-box.md` (built): two alarms on metrics the processor sends
itself replace the five that read Lambda and SQS.

## 1f. Retire the Lambda path

**Built on 2026-12-23, not deployed** (README § Step 1f and 3b).

Right after 1e, with no week of waiting (decided 2026-12-21), with Step 3b:
the function, the `prices-ingest` queue and its subscription, the temporary
schedule, and the old alarms (`G-alarms-on-the-box.md`). The explorer's 0696
waits for this. `README.md`, `docs/prices-api-general-overview.md` and the
ledger-processor runbook describe the Lambda as the live processor; they change
here too.
