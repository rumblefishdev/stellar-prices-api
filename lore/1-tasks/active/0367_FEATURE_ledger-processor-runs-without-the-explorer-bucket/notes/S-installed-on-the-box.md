---
title: 'Step 1d: the container is installed on the box, off'
type: synthesis
status: mature
spawned_from: notes/G-service-on-the-box.md
tags: [ledger-processor, hetzner]
links:
  - https://github.com/rumblefishdev/soroban-block-explorer/pull/852
  - https://github.com/rumblefishdev/stellar-prices-api/releases/tag/prod-2026-12-22-2
history:
  - date: 2026-12-22
    status: mature
    who: stkrolikiewicz
    note: 'Installed and checked on ch-prod-01. It starts in 1e.'
  - date: 2026-12-23
    status: mature
    who: stkrolikiewicz
    note: "versitygw's answers for a missing bucket and a missing file, checked on the box."
  - date: 2026-12-23
    status: mature
    who: stkrolikiewicz
    note: 'Started in 1e, on the image of prod-2026-12-22-3.'
---

# Step 1d: installed on the box, off

**It runs since 2026-12-23** (`README.md` § Step 1e), on the image of
`prod-2026-12-22-3` (`sha256:d8e00300…`), which replaced the one below. The rest is
the state before that.

## What is there (2026-12-22)

- **The container** is `docker-compose.prices.yml` in the explorer's repository,
  installed by its Ansible role `ingestion`. How to prepare, start and remove
  it: that repository's `infra-hetzner/README.md`, "Prices' processor on the
  box".
- **The image** is the one of our release `prod-2026-12-22-2` (`019d3ce6`),
  pinned by digest (`sha256:9e4f0926…`). It is pulled on the box.
- **Off** means no container exists. `prices_box_running=true` in the operator's
  inventory starts it, and the role then refuses while our Lambda's queue mapping
  is on or the metrics key is missing.
- **Memory:** a cap of 512 MiB, the Lambda's size. The Lambda used at most
  190 MiB in 517,357 runs over 30 days. The container limits on the box add up
  to 116.1 GiB of 125.7 with it.
- **Keys**, both in files only root reads, in `/etc/prices-box`: the store's
  (copied from versitygw's by the role) and the access key of our IAM user (made
  by stkrolikiewicz on 2026-12-22, sent straight to the box).

## Checked on the box

- From the image, on both Docker networks: ClickHouse and versitygw answer.
- The store's keys list its bucket (200).
- The metrics key: one datapoint to `Prices/Ingest` was accepted (200) and shows
  in CloudWatch as `BoxKeyCheck`, a name nothing reads. The same call to
  `Prices/Oracle` got `AccessDenied`.
- Every variable `serve` requires is set in the container.
- **A missing bucket (2026-12-23).** versitygw answers as `S3Fetcher` expects.
  Asked with curl from the host, signed with the store's keys, reads only:

  | Request | Answer | What `serve` does with it (from the code) |
  | --- | --- | --- |
  | HEAD, its bucket | 200 | starts |
  | HEAD, a bucket that does not exist | 404 | stops at the start |
  | GET, a file in a bucket that does not exist | 404 `NoSuchBucket` | a miss, the lake is read |
  | GET, a file that does not exist | 404 `NoSuchKey` | a miss, the lake is read |
  | HEAD, its bucket, signed for `us-east-1` | 400 | warns at the start and goes on |

  So a wrong `BUCKET_NAME` stops the service, but a wrong `LEDGER_S3_REGION`
  does not. Both sides are set to `eu-central-1` today.

## Not checked

`serve` itself has not run on the box, because it would race the Lambda. The
pinned image ran from the same compose file on a laptop, against a scratch
ClickHouse and an empty versitygw, with the files from the public lake. So this
image has not yet read a ledger file from versitygw.

## For 1e

- `IngestionLagSeconds` must be released before it, and the image above replaced
  by that release's: it does not send the metric (`G-service-on-the-box.md`, 1e,
  "Before it"). Otherwise only `rollup-freshness-1m` notices a stall on the box.
- **Check that the public lake is live before the switch.** It is the service's
  fallback and what the Lambda reads after a rollback, and it stops at times: no
  new file from 12:22 UTC on 2026-12-22, still none at 13:12; over 84 minutes on
  2026-12-18 (`R-serve-against-production.md`).
- The first image push failed in the release job (GHCR, `unknown blob`), and
  "Re-run failed jobs" pushed it. If it comes back, add a retry to the push.
