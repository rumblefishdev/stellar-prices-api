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
  - date: 2026-12-18
    status: active
    who: stkrolikiewicz
    note: >
      1a built: the `serve` binary. Its rows over 26 hours equal production's,
      also under 39 kills and four kinds of store failure. Next: 1b.
  - date: 2026-12-21
    status: active
    who: stkrolikiewicz
    note: >
      1a after the review of #465: the two-minute clock starts again only
      after a run the store served whole, and `serve` stops at the start on a
      bucket the store says it lacks.
  - date: 2026-12-21
    status: active
    who: stkrolikiewicz
    note: >
      1b built: the image, pushed to GHCR by deploy-production.yml after the
      deploy. The package is public, not private (stkrolikiewicz, accepted by okarcz on review of #467).
  - date: 2026-12-22
    status: active
    who: stkrolikiewicz
    note: >
      2, 3a and 1a are on production (release #470). 1b merged (#467); the
      next release builds the first image. 1c built: the IAM user, in Compute.
      Its key is made in 1d.
  - date: 2026-12-22
    status: active
    who: stkrolikiewicz
    note: >
      `IngestionLagSeconds` built, in the Lambda and in `serve`. To be released
      before 1e. The alarm on it comes one release later and is not agreed yet.
  - date: 2026-12-22
    status: active
    who: stkrolikiewicz
    note: >
      1e, first part: the rollback's schedule, disabled, in Compute, and its
      steps in the ledger-processor runbook. Not run yet. `IngestionLagSeconds`
      is on production since `prod-2026-12-22-3`, so the alarm on it can follow.
  - date: 2026-12-22
    status: active
    who: stkrolikiewicz
    note: >
      1e, second part: the alarms `ingestion-stall` and `lake-fallback`, replayed
      on 14.8 days of production metrics. The old five stay until 1f.
  - date: 2026-12-23
    status: active
    who: stkrolikiewicz
    note: >
      1e done: the service on ch-prod-01 is production's processor since 10:16 UTC.
      The rollback was run once and undone. Next: 1f with 3b.
  - date: 2026-12-23
    status: active
    who: stkrolikiewicz
    note: >
      1f and 3b built: the Lambda, its queue, topic subscription, rule and five
      alarms are out of the code. Not deployed: the next release removes them.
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
explorer's bucket. The image will be on GHCR, public (changed on 2026-12-21,
agreed 3 in the note); the service has its own IAM user. A store that does
not answer for two minutes is a miss. Reasons, what was not chosen, and the details agreed for 1a (client limits, the store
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
- [x] **1a.** A store that answers 403, 5xx or not at all fails the run; after
      two minutes of that the lake is read. Only a run the store served whole
      resets the clock (tests; decision 7 of 1a).
- [x] **1a.** Over a range the Lambda has written, the service's rows in a
      scratch database equal production's, by count and hash per table.
- [x] **1a.** Killed mid-run, the service resumes from the cursor without a gap.
- [x] **1b.** The image reaches GHCR only through `deploy-production.yml`,
      with its approval; the package is public (changed from private on
      2026-12-21). Proven by `prod-2026-12-22-2`: pulled with no login.
- [x] **1c.** The box's keys can do `PutMetricData` on `Prices/Ingest` and
      nothing else. The policy is simulated, and the key was used from the box
      on 2026-12-22.
- [x] **1d.** The container runs by digest, with a memory limit counted in
      the box's budget, and reaches the store on its Docker network. Installed
      on 2026-12-22 (`notes/S-installed-on-the-box.md`), running since 2026-12-23.
- [ ] **1e.** Every alarm that read Lambda or SQS metrics has a replacement
      or a recorded reason to go; none fires or goes dark unnoticed. Both new
      alarms fired in the cutover, as they should; the old five go when 1f is
      deployed.
- [x] **1e.** The rollback was run once: the schedule starts the Lambda, and
      it keeps the tip from the lake (2026-12-23, § Step 1e).
- [ ] **1f / 3b.** No template declares a `/platform/{env}/*` parameter;
      deployed before the explorer's 0696 removes its topic or the bucket.
      Built 2026-12-23, checked on the synthesized templates; not deployed.
- [x] ADR 0007 § Amendment (2026-12-15) updated: the bucket is no longer
      needed (§ Amendment (2026-12-23)).
- [x] The deploy path of the service is in our deploy docs
      (`infra/README.md` § Releasing to production).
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

## Step 1a, as built (2026-12-18)

- **The binary:** `src/bin/serve.rs` reads the environment and builds the parts,
  `src/serve.rs` is the loop. What it does, its limits and its environment:
  `packages/prices-ledger-processor/README.md` § The service on the box.
- **The two-minute rule** is a fetcher of its own around the store
  (`object_fetcher/two_minute_rule.rs`), inside the unchanged `FallbackFetcher`.
- **The features:** `aws` (S3 and CloudWatch) is split out of `lambda`. The
  Lambda's behaviour is unchanged; the metrics of a run and the CloudWatch client
  moved to `metrics.rs`, so both send the same.
- **Tests:** `tests/serve_loop.rs` (the loop, on paused time),
  `tests/store_answers.rs` (403, 503, a silent store, 404, and the start's bucket
  check, on a local HTTP stub) and the rule's own. CI runs them in a new step with `--features aws`.
- **Evidence:** `notes/R-serve-against-production.md`.

### Design decisions

From the plan: agreed 5 and 9-11, and the list from #814 in
`G-service-on-the-box.md`. There is no background task, so "the process ends if
one does" holds by itself.

Emerged:

1. **At most 20 s between attempts** (5, 10, then 20 s), and **the registries are
   loaded again every 2 h**: points 4 and 3 of `G-alarms-on-the-box.md`, which is
   proposed, not agreed. The reload is done inside the process, not by the clean
   exit that note calls the smallest fix: an exit would need the restart policy
   to be right and would reset the two-minute clock.
2. **`IngestionLagSeconds` is not in it** (added on 2026-12-22, below). That note
   puts it in the Lambda first, in a PR of its own. Until then nothing watches the
   service for a stall but `rollup-freshness-1m`, so it must be there before 1e.
   It also replaces the Lambda's `Errors` alarm: a failed run publishes no metric,
   so ClickHouse down or a stalled store shows only in the logs (review of #465).
3. **A missing bucket is an answer** (404), like a missing key: the lake is read at
   once, with no two minutes. It comes from Step 2. **At the start it stops the
   service** (review of #465): a wrong `BUCKET_NAME` would otherwise read the lake
   for ever, and an alarm on `LakeFallbackReads` would ring every run until 0691,
   because the box's bucket stays empty until Galexie writes to it. A store that
   gives no answer at the start is not a stop: that is the two-minute rule's case.
4. **The store's region is a required setting** (`LEDGER_S3_REGION`): versitygw
   refuses a signature for any region but its own.
5. **The service never seeds a cursor.** With an empty `prices.ingest_cursor` it
   does not start.
6. **5 s after a run that moved nothing.** Each run reads the open minute again.
7. **The clock starts again after a run the store served whole**, not on any
   answer (review of #465). A failed run commits nothing, so the next asks for
   the same files, and their answers held the clock at zero while a later file
   never answered: one bad object stalled the service with no lake. Not on any
   successful run: a run read from the lake would restart it, and a store down as
   a whole would cost two minutes before every lake run. Not by an answer for the
   key that started it: once the lake has served that key, it is never asked
   again. Runs that fail for another reason (ClickHouse) leave the clock as it
   is, so the store's next silence can go to the lake at once.

For 1d: `stop_grace_period` over 70 s, and never beside the Lambda.

## Step 1b, as built (2026-12-21)

- **The image:** `packages/prices-ledger-processor/Dockerfile`, the explorer's
  model (its `crates/Dockerfile`): `rust:1.97.1-slim-trixie` builds `serve`
  with `--features aws`, `debian:trixie-slim` with ca-certificates runs it.
- **The job:** `box-image` in `deploy-production.yml`, `needs: deploy`. It runs
  only after the `production` approval and a deploy that succeeded, so the image
  of a `prod-*` tag is the code that tag deployed. Tags: the release tag and the
  commit. The run's summary prints the digest, which the box pins (1d). It
  then asks for the image with no login and fails if the package is not
  public.
- **In CI:** job `box-image` of `ci.yml` builds the image on every PR that
  runs the Rust job, never pushes it, and starts it: uid 65534, the CA roots,
  and a refusal to run with no environment.
- **The package:** `ghcr.io/rumblefishdev/stellar-prices-api/prices-ledger-processor`,
  public.
- **Evidence:** built locally for linux/amd64 and run against a scratch
  ClickHouse, a store that answers 404 and a stand-in for CloudWatch: 170
  ledgers from the public lake over HTTPS in 90 s, rows and metrics written,
  uid 65534, SIGTERM exit 0 in 3 s. Not verified: the release job itself,
  which runs on the next release.

### Design decisions

From the plan: x86_64, built and pushed by `deploy-production.yml` behind its
approval (agreed 8).

Emerged:

1. **The package is public, not private** (stkrolikiewicz, accepted by okarcz on review of #467, 2026-12-21). The
   repository is public, so anyone can build the same image; the box needs no
   GitHub token. The explorer's packages are public for the same reason. A
   public package cannot be made private again, only deleted: no secret and no
   setting goes into the image.
2. **After the deploy, not beside it.** The explorer builds beside its deploy,
   because its tag is the approval. Here the approval sits on `deploy`; a job
   with its own `environment` would ask for a second one. `needs: deploy` keeps
   one approval and adds the image's build time after the promote. The next
   release waits for it: the workflow's concurrency group holds a run until
   its last job ends, so a release merged meanwhile stays pending for the
   build, 30 min at most. If the job fails, the release is deployed and tagged
   with no image; "Re-run failed jobs" on that run builds it again
   (`infra/README.md`).
3. **No way to build an image without a release.** The explorer can dispatch a
   build from `develop`; here the first image for 1d comes from the first
   release after this PR. Add a dispatch if 1d cannot wait for one.
4. **Runs as an unprivileged user** (65534). It reads no file and writes none.
   The explorer's image runs as root for a key file this one does not have.
5. **CI builds the image** (review of #467). The release job runs after the
   deploy, the push to `master` and the tag, so a broken image must fail a PR
   first. Behind the `rust` filter, not a list of the crates the image builds:
   the review's list named three of the nine, and any list goes stale with the
   next dependency. It runs beside the longer Rust job, so a PR waits no longer.
6. **The release job checks the package is public** (review of #467). GitHub's
   docs say a new package starts private, yet the explorer's first push made
   its package public; the job does not rely on either.

## Step 1c, as built (2026-12-22)

- **The user:** `prices-production-ledger-processor-box`, in the Compute stack
  (`infra/src/lib/ingest-metrics.ts`). One inline statement: the Lambda's grant,
  from the same function, plus the box's address.
- **Before the next release:** the seed `/prices/production/box-ip`
  (`infra/README.md` §5). Without it the release fails on Compute.
- **Test:** `tools/scripts/ingest-metrics.test.mjs`: the template holds the
  user and that one statement and nothing else, and the namespace equals
  `METRIC_NAMESPACE` in `metrics.rs`.
- **Evidence:** the synthesized Compute template against the live one: the user
  and its policy are the only new resources, and the Lambda's grant is
  unchanged. The policy in IAM's simulator: `PutMetricData` allowed for
  `Prices/Ingest`, denied for `Prices/Oracle`, and ten other actions denied
  (S3, Secrets Manager, SSM, Lambda, IAM, STS, logs, alarms).
- **How to rotate the key or remove the user:** `infra/README.md` § The box's
  metrics user.

### Design decisions

From the plan: our own IAM user (agreed 4), in our CDK.

Emerged:

1. **CDK makes no access key.** The key is made by hand in 1d, straight into
   the box's secrets. A key in CDK would pass through CloudFormation, and one
   made now would lie unused until 1d.
2. **In Compute, not in a stack of its own.** It is two resources, and Compute
   already holds the grant they share. When 1f removes the Lambda, the user
   stays.
3. **The account's first IAM user** (checked 2026-12-22; everyone signs in
   through SSO, and the explorer's box services use Roles Anywhere). Its key
   does not expire, so the policy is the limit: whoever holds it can write
   false `Prices/Ingest` metrics, and with them hide an alarm, but read or
   change nothing.
4. **The key works only from the box's address** (review of #471), as the
   explorer's box roles do. The address is a seed of our own, not in the repo.

## `IngestionLagSeconds`, as built (2026-12-22)

The metric of `notes/G-alarms-on-the-box.md`. The alarm on it comes one release
after it, because missing data fires it.

- **What it says:** now, minus the close time of the newest ledger read by the
  last run that succeeded. "Read" includes the ledgers of the open minute, which
  a run holds back; counted from the cursor, the lag would swing by a minute.
- **`serve`** sends it after every turn of its loop, also after a failed run, at
  most every 30 s, and sends nothing before a run has succeeded. No background
  task.
- **The Lambda** sends it in the call that goes out anyway, for a run that wrote
  candles.
- **No change in `infra/`:** the namespace is `Prices/Ingest`, which both the
  Lambda's role and the box's user may write to.
- **Tests:** `tests/serve_loop.rs` (it grows over failed runs, nothing before the
  first success, the 30 s limit) and the Lambda's rule in `metrics.rs`.
- **On production:** the Lambda's datapoints, since `prod-2026-12-22-3`. The
  service's come with 1e.

### Design decisions

From the plan: all of the above.

Emerged:

1. **A run that succeeds but finds no file does not reset the lag.** It read no
   ledger, so the newest one stays the newest, and an upstream stall shows. If no
   run has read a ledger yet, nothing is sent.
2. **Between successes the lag grows by the process's own clock**, not by the wall
   clock: a clock corrected in the middle of a stall does not move it, and the
   tests can run on paused time.
3. **Never below 0**, as in the explorer's metric of the same name: a validator's
   clock can be a little ahead of ours.

## Step 1e, as run (2026-12-23)

In the explorer's window (its 0691). Times in UTC.

- **The cutover.** Galexie stopped at 10:07:50. The SQS mapping was disabled at
  10:11, with the queue empty. The service started at 10:16:31 on cursor 66145801
  and was at the tip at 10:17:08, through the public lake, because Galexie's first
  file came at 10:17:54. So 10 minutes without new candles.
- **From the store:** no lake read after 10:22; the lag was 3-7 s.
- **The rollback, by the runbook.** The service was removed on cursor 66146185 and
  the rule enabled at 10:40:41. The Lambda ran 8 times by 10:47:49, 12 ledgers a
  run, without an error, at a lag of 9-23 s and 18-21 lake reads a run. The rule was
  disabled at 10:47:54 on cursor 66146281, and at 10:53:28 the service went on from
  there. In the 25 minutes after that: a lag of 3-7 s and no lake read.
- **Not tested:** how fast the Lambda closes a long gap. It started 1-2 minutes
  behind.
- **The alarms:** `notes/G-alarms-on-the-box.md` § In the cutover.

## Step 1f and 3b, as built (2026-12-23)

**Not deployed.** The next release after this merges deploys it.

- **Compute loses** the function, its role, log group and async settings, the SQS
  mapping, `prices-ingest-production` and its DLQ, the topic subscription, the
  rollback rule and its permission, and five SSM reads: the three
  `/platform/production/*`, `initial-cursor` and the network passphrase. The
  api-handler and the box's metrics user do not change.
- **Observability loses** `ledger-processor-lag`, `-errors`, `-dlq`, `-dlq-10` and
  `-dlq-50`. The dashboard shows the lag and the lake reads where the queue, the DLQ
  and the Lambda were. Six alarm texts no longer send the reader to the Lambda.
- **The crate loses** `src/main.rs`, the features `lambda` and `aws-mtls`, and what
  only they used. `serve` changes in comments and one log text, so the image on the box needs no
  update.
- **Evidence:** all five templates synthesized before and after and compared by
  resource: nothing else differs, and no template declares a `/platform/*` parameter.

Before the release: the explorer's rollback of Galexie must leave the service
running. It removed it and then sent the operator to the Lambda
([soroban-block-explorer#860](https://github.com/rumblefishdev/soroban-block-explorer/pull/860)).

After the deploy, by hand: delete the seeds nothing reads any more,
`/prices/production/ledger-processor/initial-cursor` and
`/prices/production/stellar-network-passphrase`. A rollback of that release must
not revert #483: `infra/README.md` § Rollback.

### Design decisions

From the plan: all of the above.

Emerged:

1. **The Lambda's logs go too.** Its log group has the removal policy DESTROY, as
   every group of ours: 30 days, about 412 MB. What the cutover needs is in this
   task.
2. **After it there is no rollback to a Lambda.** What is left: the previous digest
   on the box, and the public lake when the store is down or lacks a file. A file
   written bad, or a store that takes 5 to 8 s a file, needs a hand: the runbook,
   § Rollback. If the server is lost, so is ClickHouse, and the Lambda could write
   nothing either.
3. **The roles may still read `/platform/{env}/*`** (`lambda-baseline.ts`,
   `cicd-stack.ts`). Harmless, and removing it would touch every worker's role and
   the CI/CD stack, which is deployed by hand.
4. **A new environment writes its first cursor by hand** (`infra/README.md` §8): only
   the Lambda seeded one.
5. **The runbook said two Lambdas decode ledgers.** `asset-discovery` has read none
   since 0256; now only the processor does.
6. **The explorer's playbook keeps working.** Its check of our SQS mapping asks AWS
   for the mappings of a function; for one that does not exist the answer is an empty
   list, not an error (checked 2026-12-23). Its docs still name our Lambda.
