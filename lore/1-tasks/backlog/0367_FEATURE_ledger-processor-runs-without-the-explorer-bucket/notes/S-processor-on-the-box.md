---
title: 'The processor moves to the box: what was decided and why'
type: synthesis
status: developing
tags: [ledger-processor, galexie, hetzner, lake]
links:
  - https://github.com/rumblefishdev/soroban-block-explorer/pull/814
history:
  - date: 2026-12-17
    status: developing
    who: stkrolikiewicz
    note: 'Decisions of 2026-12-17, the threshold of two minutes included.'
---

# The processor moves to the box

## Decided

1. **Where it runs.** On ch-prod-01, as a service, reading the box store
   (versitygw) with the public lake as its fallback.
2. **When.** In the same window as Galexie (the explorer's cutover step 3, its
   0691), not before. On the box it must never read S3: it reads each file
   6–7 times, ~50–58 USD a month of egress (the explorer's stage-2 plan).
3. **Registry.** GHCR. The explorer's plan still lists the registry as open
   for its own image (its 0693 PR c).
4. **A box store that does not answer** is an error first: the run fails and
   is retried. Once it has not answered for two minutes it is a miss, and the
   lake is asked.

## Not chosen

An EventBridge schedule (every minute), or doorbells from the box when Galexie
writes a file. Both keep the Lambda and make the lake the source of every new
file once Galexie leaves S3.

## What the code already allows (read on `efa2bfe5`)

- `Reconciler<Fetcher, Cursor, Sink>` is generic and the Lambda only wraps
  `reconciler.run(max_iterations)`; `bin/cli.rs` already drives the same loop
  outside Lambda. No move-only PR is needed first.
- `ClickHouseSink::plaintext(url)` exists beside `from_lambda_env()` (mTLS).
- Metrics go out with `PutMetricData` already (`metrics::publish`), not EMF.
- `FallbackFetcher<primary, lake>` takes any primary: the box store replaces
  the explorer's bucket.
- The lake client is bounded (1 s connect, 3 s an attempt, 6 s a call, 2
  attempts; `S3Fetcher::public_lake`). The primary client, `S3Fetcher::new`,
  takes the SDK's defaults, which set no operation timeout.

## Why a down store is an error first

- A restart of versitygw takes seconds: `docker restart` serves again at
  once, and after `kill -9` Docker restarted it within 1 s (the explorer's
  0690 box tests). A switch to the lake on each of those would make
  `LakeFallbackReads` stop meaning that something is wrong.
- How late the lake is behind the tip has not been measured.

## When the store is down, and what else is

Everything is on one box: versitygw (its own Docker network, port 7070 on
`127.0.0.1`, files in `/var/lib/versitygw`, a 1 GiB memory limit), Galexie,
ClickHouse on the same disk, and after the move the processor.

| What happens | Store | ClickHouse | Does the lake help |
| --- | --- | --- | --- |
| Restart or deploy of versitygw | back in seconds | up | not needed |
| versitygw crashes | Docker restarts it in ~1 s | up | not needed |
| Docker daemon restart | keeps running (`live-restore`) | up | not needed |
| Container in a restart loop: bad image, keys or config after a deploy | down until fixed | up | **yes** |
| Data directory or bucket damaged or removed | down, or answers 404 | up | **yes** |
| A network or port change that hides the store from the processor | unreachable | up | **yes** |
| Disk full | reads work, writes fail | writes fail too | no |
| Box reboot, hardware, host network | down | down | no |

- The first three rows are measured (0690). The rest is reasoned from the
  layout, not tested; 0690 did not cover a full disk or wrong keys.
- The lake helps only in the three middle rows: mistakes of configuration and
  deploy, most likely while someone is working on the box.
- A full disk is not "the store does not answer": existing files are served
  and the next one is a plain 404, a miss, so the lake is asked with no
  threshold. ClickHouse shares the disk, so the write fails anyway.
- More frequent than a down store is a store that answers while Galexie does
  not write (stopped, credentials expired, waiting for core). That is a 404
  too, and the fallback works at once, as in the Lambda today. The rule
  above does not touch it.
- Assumed: the processor's container is on a network that reaches the
  store's port. The role that places it (the explorer's 0694) does not exist
  yet.

## The threshold: two minutes

Decided 2026-12-17. The store is a miss once it has not answered for two
minutes, counted from the first failure in a row and reset by any answer,
a 404 included. Time, not a count of failures, because the waits between
them grow.

- Far past a restart (seconds), so a restart never reaches the lake.
- It costs little to be careful: the rule covers only the three middle rows
  of the table, and the common path to the lake, a 404, has no threshold.
- The cost is two minutes without new prices in those rows, before the lake
  takes over.

The explorer gives no number to copy. Its `serve` (#814) has no lake fallback:
it refuses the lake at start, and its lake path is `backfill-runner` run by
hand. What it has instead:

| Layer | The explorer's `serve` |
| --- | --- |
| One S3 call | the SDK's default retries, no timeout of its own |
| A failed reconcile | retried after 5 s, doubling with each failure in a row, up to 60 s, with no end |
| A reconcile that does not finish | abandoned after 600 s, retried the same way |
| One ledger's ClickHouse write | retried after 50, 200 and 800 ms |
