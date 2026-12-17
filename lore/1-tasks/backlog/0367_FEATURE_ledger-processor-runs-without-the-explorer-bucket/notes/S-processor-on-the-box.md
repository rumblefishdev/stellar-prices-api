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
    note: 'Decisions of 2026-12-17; the number of failures before the lake is open.'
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
   is retried. Only after failures in a row is it a miss, and the lake is
   asked.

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
- A store that stays down stops Galexie too, so no new file appears on the
  box. The lake is then the only source of new ledgers, which is what 0366
  is for.
- Not tested in 0690: a full disk, wrong keys after a deploy.
- How late the lake is behind the tip has not been measured.

## Open: how many failures before the lake

The explorer gives no number to copy. Its `serve` (#814) has no lake fallback:
it refuses the lake at start, and its lake path is `backfill-runner` run by
hand. What it has instead:

| Layer | The explorer's `serve` |
| --- | --- |
| One S3 call | the SDK's default retries, no timeout of its own |
| A failed reconcile | retried after 5 s, doubling with each failure in a row, up to 60 s, with no end |
| A reconcile that does not finish | abandoned after 600 s, retried the same way |
| One ledger's ClickHouse write | retried after 50, 200 and 800 ms |

So the number is ours to set in 1a. It is better stated as time than as a
count, since the waits between failures grow: with the explorer's 5, 10, 20 s
the third failure in a row comes about 35 s after the first, well past a
restart. Not decided.
