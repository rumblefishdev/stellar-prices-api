# Runbook — Ship a new version of the live ledger processor

**Audience:** anyone shipping a new build of the live ledger processor to
production. No prior context assumed. Follow the steps top to bottom.

## What this does

The processor is one container on ch-prod-01, `prices-ledger-processor-1`
(binary `serve`, task 0367). It reads ledger files from the box store
(versitygw), or from SDF's public lake when the store has none, and writes
candles to ClickHouse on the same box. What it does on errors, its limits and
its environment: the
[crate's README](../../packages/prices-ledger-processor/README.md#the-service-on-the-box-serve).

🔴 **A release does not update it.** `deploy-production.yml` builds the image
and pushes it to GHCR; the box goes on running the digest pinned in
soroban-block-explorer, `infra-hetzner/docker-compose.prices.yml`. A new version
ships in two repositories: a release here, then a pull request and a playbook
run there.

🔴 **Never run a second one.** Two processors race the cursor in
`prices.ingest_cursor`.

## Steps

### 1. Release

[Releasing to production](../../infra/README.md#releasing-to-production). The
summary of the run's job `box-image` prints the image's digest.

Before a release that changes the decode, check that it can read mainnet's
ledgers ([below](#protocol-version-lag--the-standing-check)):

```bash
npm run xdr:verify-protocol-gap
```

### 2. Pin the digest and run the playbook

In soroban-block-explorer, by pull request, put the digest into
`infra-hetzner/docker-compose.prices.yml`. Then run its Ansible role
`ingestion`:
[`infra-hetzner/README.md`](https://github.com/rumblefishdev/soroban-block-explorer/blob/develop/infra-hetzner/README.md),
"Prices' processor on the box", **While it runs here**. The container finishes
its run before it stops, 70 s at most, and the new one goes on from the cursor.

### 3. Check that the new version runs

```bash
ssh -i ~/.ssh/sorban-prod_ed25519 deploy@168.119.73.161 \
  'docker inspect -f "{{.Config.Image}} {{.State.StartedAt}}" prices-ledger-processor-1 &&
   docker logs --since 5m prices-ledger-processor-1 2>&1 | grep -E "starting|resumed cursor|ERROR"'
```

The image is the new digest. The log has `starting`, then `resumed cursor from
ClickHouse`, and no `ERROR`.

### 4. Confirm ingestion is healthy (the real success signal)

`latest_candle` must climb toward now:

```bash
ssh -i ~/.ssh/sorban-prod_ed25519 deploy@168.119.73.161 \
  "docker exec -i app-clickhouse-1 clickhouse-client -q \
   \"SELECT source, max(timestamp) AS latest_candle, now() - max(timestamp) AS behind_sec \
     FROM prices.price_ohlcv_1m GROUP BY source ORDER BY source\""
```

`sdex` is 1-2 minutes behind when all is well: a minute is written once a ledger
of the next one is read. The other sources trade less often, so theirs can be
older.

Two alarms watch it from here: `prices-production-ingestion-stall` (the lag is
over 60 s, or nothing is sent) and `prices-production-lake-fallback` (the box
store is not being read).

## Rollback

Pin the previous digest and run the playbook again (step 2). The service goes on
from the same cursor, and rows it writes twice replace each other
(`ReplacingMergeTree(version)`).

There is no second place to run it: the Lambda it replaced was removed with step
1f of task 0367. A Galexie that stops or a store that is down needs none: the
processor reads from the public lake what the store does not have, at once, or
after two minutes when the store gives no answer. A store that answers but does
not help is different: [below](#when-the-store-answers-and-ingestion-stands-still).

If ch-prod-01 is lost, so is ClickHouse: restore the box first (the explorer's
[`docs/backups.md`](https://github.com/rumblefishdev/soroban-block-explorer/blob/develop/docs/backups.md)),
then start the service. It reads what is missing from the lake.

If the bad version wrote wrong candles, their range needs a replay:
[`running-ingestion-components.md`](running-ingestion-components.md).

### When the store answers and ingestion stands still

Three failures of the store stop the processor, and waiting does not help:

| `docker logs`, again and again                            | The store                                                                        | First rule out                                                                                                          |
| --------------------------------------------------------- | -------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------- |
| `reconcile failed` with `decode error`                    | has a file that was already bad when it was written                              | a protocol newer than the image's XDR: [the check](#protocol-version-lag--the-standing-check), and step 3 for the image |
| `reconcile cut`                                           | answers at once, but takes 5 to 8 s to send a file                               | a ClickHouse that hangs: does the query of step 4 answer?                                                               |
| `does not exist in the store`, and the container restarts | has lost its bucket: a processor that runs reads the lake, one that starts stops | a wrong `BUCKET_NAME`                                                                                                   |

Take the store away from the processor, and it reads every file from the lake. In
soroban-block-explorer, on an up-to-date `develop` (the same file pins the
image), set an address where nothing listens in `docker-compose.prices.yml`, at
the root, and run the playbook as in step 2:

```yaml
LEDGER_S3_ENDPOINT: http://127.0.0.1:9
```

Runs go on failing for two minutes, then `latest_candle` of step 4 climbs. About
10 minutes later `prices-production-lake-fallback` fires, as it should. If
`decode error` goes on, the file was not the cause: the protocol is. The lake is
now the only source, and it stands still at times (over 84 minutes on
2026-12-18): the processor waits and goes on from its cursor. If this must stay
for long, make it a pull request: a run from another checkout puts the old
address back.

Put the old address back the same way: after a bad file, once ingestion has
caught up; after a slow store, once it is fast again; after a lost bucket, once
it is back. The explorer's indexer reads the same store with no lake behind it,
so check it too.

## Protocol-version lag — the standing check

`stellar-xdr`'s major version tracks the Stellar protocol version: 27 decodes
protocol 27, 28 decodes 28. When mainnet advances past our pin, the processor
hits an XDR **decode wall** — and the failure is silent in every way that
matters.

Usually. Protocol 29 changed apply rules and no XDR, so `stellar-xdr` 28 kept
decoding and no 29 crate was published (task 0325). It still stalled us for 14
hours, through BE's Galexie, whose captive core must match every protocol. After
any vote, read the candle frontier (the `latest_candle` query in step 4)
whatever the protocol check says.

That is not hypothetical. Protocol 27 "Zipper" froze the live candle frontier
at ledger `~63,384,067` for **six days**. The processor, then a Lambda behind a
queue, logged no error, and the only lag alarm watched the queue, which drained
normally. It was found by reading `max(timestamp)` out of `price_ohlcv_1m` by
hand.

### The check

```bash
npm run xdr:verify-protocol-gap      # advisory — also a step in CI
npm run xdr:watch-protocol-gap       # strict — what the daily workflow runs
```

It compares our pinned major against Horizon's root document and has three
answers:

| result      | meaning                                               | do                                                                       |
| ----------- | ----------------------------------------------------- | ------------------------------------------------------------------------ |
| **current** | pin matches mainnet                                   | nothing                                                                  |
| **LAGGING** | `core_supported_protocol_version` is ahead of our pin | mainnet has not voted yet. **This is the lead time** — open the bump now |
| **BEHIND**  | `current_protocol_version` is ahead of our pin        | the wall is live or one ledger away. Bump **and deploy**, today          |

It also fails when two `stellar-xdr` majors resolve into the lockfile, which is
the skew described below.

### ⚠️ It reads the REPO, not the deployed binary

This is the check's one real limit, and it is the same trap as
[task 0141](../../lore/1-tasks/archive/) — merging a fix is not shipping one.
Task 0091 merged the proto27 bump on 2026-07-14 and **production stayed frozen**
until 0094 deployed the binary days later. A green protocol check means the
source is correct; only step 3 of this runbook establishes that the running
service is.

The deployed half is covered from the other side, by the
`prices-production-rollup-freshness-1m` alarm, which measures **data** rather
than exit status and whose own description names "upstream ingestion has
halted". Between the two, both halves are watched — neither alone is enough.

### ⚠️ `xdr-parser` must move with us

`packages/prices-ingest-core/src/decode.rs` takes `LedgerCloseMeta` across the
crate boundary from BE's `xdr-parser`, which we track on `branch="develop"`
rather than a rev pin — deliberately. So a `stellar-xdr` bump is never ours
alone: if the two sides disagree on the major, Cargo resolves **both** into the
graph and the types stop matching. Ask BE to bump `xdr-parser` first, then
re-pin to their merge rev.

### Where the check runs

| where                                     | mode     | catches                                                                                                           |
| ----------------------------------------- | -------- | ----------------------------------------------------------------------------------------------------------------- |
| `ci.yml`, job `XDR protocol lag`          | advisory | a PR opened while already BEHIND. Ungated by path filters — the condition produces no diff on our side            |
| `xdr-protocol-watch.yml`, daily 06:17 UTC | strict   | **mainnet moving while nothing in the repo changes** — the proto27 case, and the reason this is on a clock at all |
| this runbook, step 1                      | advisory | shipping a binary that cannot decode current ledgers                                                              |

### How a failure reaches a person

The daily watch opens **one tracking issue** and keeps it current. No secret,
no Slack app, no AWS — `GITHUB_TOKEN` with `issues: write` is the whole
mechanism.

| event                            | what happens                             |
| -------------------------------- | ---------------------------------------- |
| first detection                  | issue opened → notifies watchers         |
| still the same tier next day     | body refreshed, **no comment, silent**   |
| LAGGING → BEHIND (mainnet voted) | comment → notifies                       |
| check passes                     | comment + **issue closed automatically** |

It is deliberately not a daily comment. The condition persists for as long as
the bump takes, and a daily notification saying nothing new gets a thread
muted — at which point the guard is worse than absent, because it looks
present. The body is rewritten every run regardless, so the issue is never
stale even on the silent days.

GitHub's own scheduled-workflow failure email fires daily and separately. It
goes to _"the user who last modified the cron syntax in the workflow file"_ —
one inbox, subject to that person's notification settings, and silently
reassigned by an unrelated edit to the `cron:` line. The issue exists because
that is too thin on its own.

#### Why not Slack

All three routes are closed, recorded so they are not re-attempted:

- **Incoming webhook** — needs a Slack app, and the workspace is at its
  installed-app limit.
- **Slack GitHub app** — installed in the workspace, but not on the GitHub org;
  installing it needs an organisation owner.
- **SNS → AWS Chatbot** (the path every ops alarm uses, task 0056) — needs AWS
  credentials this workflow does not have and should not be handed for one
  notification.

Routing through Chatbot properly would mean a CloudWatch metric published by
something holding AWS credentials — an OIDC role, or a scheduled Lambda beside
the existing probes — plus a CDK change and a deploy. That is its own task.
