---
title: 'The processor moves to the box: what is agreed, and why'
type: synthesis
status: developing
tags: [ledger-processor, galexie, hetzner, lake]
links:
  - https://github.com/rumblefishdev/soroban-block-explorer/pull/814
  - https://github.com/rumblefishdev/stellar-prices-api/pull/460
history:
  - date: 2026-12-17
    status: developing
    who: stkrolikiewicz
    note: 'After the review of #460: agreed and proposed are kept apart.'
  - date: 2026-12-18
    status: developing
    who: stkrolikiewicz
    note: 'Oskar accepted the three points proposed for 1a: agreed 9-11.'
  - date: 2026-12-21
    status: developing
    who: stkrolikiewicz
    note: 'Agreed 3 changed: the package is public (stkrolikiewicz, accepted by okarcz on review of #467).'
---

# The processor moves to the box

## Agreed (2026-12-17, with Oskar, review of #460)

1. **Where it runs.** On ch-prod-01, as a service, reading the box store
   (versitygw) with the public lake as its fallback.
2. **When.** In the same window as Galexie (the explorer's cutover step 3, its
   0691), not before. On the box it never reads the explorer's bucket: it
   reads each file 6–7 times, ~50–58 USD a month of egress (the explorer's
   stage-2 plan). The lake is S3 too, in its own region; that read stays.
3. **Registry.** GHCR, a public package (changed from private on 2026-12-21:
   stkrolikiewicz, accepted by okarcz on review of #467). The repository is public, as the explorer's is, and
   its packages are public too: the box pulls with no token.
4. **Credentials on the box.** Our own IAM user: `cloudwatch:PutMetricData`
   on the `Prices/Ingest` namespace and nothing else, as the Lambda's role has
   today. A change to the explorer's box role (its 0692) then cannot break our
   metrics. The cost is one more secret on the box.
5. **A store that does not answer for two minutes is a miss**, and the lake is
   asked. Only a success and `NoSuchKey` (404) reset the clock. A 403, a 5xx,
   a timeout and a connection error count as no answer: wrong keys after a
   deploy answer 403 for as long as they are wrong.
6. **The rollback of the cutover needs its own trigger**: a temporary
   EventBridge schedule (`G-service-on-the-box.md`, 1e).
7. **Step 3 is split**, and the explorer's 0696 waits for our 1f (README).
8. **A new version reaches the box only through our release**: our
   `deploy-production.yml` builds and pushes the image, the explorer's Ansible
   role pins its digest.

The review asked 1a to say the next three. They were proposed here and
Oskar accepted them afterwards (recorded 2026-12-18).

9. **The primary client's time limits** are the lake client's: 1 s to
   connect, 3 s an attempt, 6 s a call, 2 attempts, and 8 s for a whole read
   with its body. Today `S3Fetcher::new` takes the SDK's defaults, with no
   limit on a call.
10. **Once the store counts as a miss,** a run asks the store for its first
    key only. No answer again, and the rest of that run reads the lake
    without asking; a success or a 404 ends the state. Asking for every key
    would cost up to 8 s a key.
11. **The clock is in memory.** A restart of the service starts it again, so
    a store that is down gets two more minutes. Not worth a table.

## Not chosen

An EventBridge schedule or doorbells from the box as the lasting trigger.
Both keep the Lambda and make the lake the source of every new file once
Galexie leaves S3. The schedule is used only as the rollback's trigger.

## What the code allows, and what it does not (read on `efa2bfe5`)

- `Reconciler<Fetcher, Cursor, Sink>` is generic and the Lambda only wraps
  `reconciler.run(max_iterations)`. No move-only PR is needed first.
- `bin/cli.rs` is not a model for `serve`: it calls `run_terminal()` once,
  which flushes the open minute as PARTIAL, and has no loop. A service built
  on it would write partial candles in every run. `serve` calls `run()`.
- `S3Fetcher`, `metrics::publish` and the main binary sit behind the `lambda`
  feature, which pulls in `lambda_runtime`. 1a splits the feature.
- `ClickHouseSink::plaintext(url)` exists beside `from_lambda_env()` (mTLS).
- Metrics go out with `PutMetricData` already, not EMF.
- `FallbackFetcher<primary, lake>` takes any primary.

## When the store is down, and what else is

Everything is on one box: versitygw (its own Docker network, port 7070 on
`127.0.0.1`, files in `/var/lib/versitygw`, a 1 GiB memory limit), Galexie,
ClickHouse on the same disk, and after the move the processor.

| What happens | Store | ClickHouse | Does the lake help |
| --- | --- | --- | --- |
| Restart or deploy of versitygw | back in seconds | up | not needed |
| versitygw crashes | Docker restarts it in ~1 s | up | not needed |
| Docker daemon restart | keeps running (`live-restore`) | up | not needed |
| Container in a restart loop: bad image or config after a deploy | down until fixed | up | **yes** |
| Wrong keys after a deploy | answers 403 | up | **yes** |
| Data directory or bucket damaged or removed | down, or answers 404 | up | **yes** |
| A network or port change that hides the store from the processor | unreachable | up | **yes** |
| Disk full | reads work, writes fail | writes fail too | no |
| Box reboot, hardware, host network | down | down | no |

- The first three rows are measured (the explorer's 0690). The rest is
  reasoned from the layout, not tested.
- The lake helps only where the store alone fails: mistakes of configuration
  and deploy, most likely while someone is working on the box.
- A full disk is not "the store does not answer": existing files are served
  and the next one is a plain 404, a miss, so the lake is asked with no
  threshold. ClickHouse shares the disk, so the write fails anyway.
- More frequent than a down store is a store that answers while Galexie does
  not write. That is a 404 too, and the fallback works at once.
- The lake is 3-5 s behind the tip, at most 8 s (measured 2026-12-18,
  `G-alarms-on-the-box.md`). Later that day it stood still for over 84 minutes
  (`R-serve-against-production.md`): no second source for such a moment.

## Why two minutes

- Far past a restart (seconds), so a restart never reaches the lake and
  `LakeFallbackReads` keeps meaning that something is wrong.
- Time, not a count of failures, because the waits between them grow.
- The cost is two minutes without new prices in the rows marked **yes**.

The explorer gives no number to copy: its `serve` (#814) has no lake
fallback. It retries its own store without end (5 s doubling to 60 s), and
its lake path is `backfill-runner` run by hand.
