---
title: 'Alarms for the processor on the box'
type: generation
status: mature
spawned_from: notes/G-service-on-the-box.md
tags: [ledger-processor, observability, cloudwatch]
links:
  - https://github.com/rumblefishdev/soroban-block-explorer/blob/develop/infra/src/lib/stacks/ingestion-alarms.ts
  - https://github.com/rumblefishdev/soroban-block-explorer/blob/develop/lore/1-tasks/archive/0674_OPS_ingestion-stall-alarm-in-production-and-galexie-memory/notes/R-drill-2026-12-07.md
history:
  - date: 2026-12-18
    status: developing
    who: stkrolikiewicz
    note: 'Proposed for 1e, measured on production. Not reviewed yet.'
  - date: 2026-12-22
    status: mature
    who: stkrolikiewicz
    note: 'Built as proposed: infra/src/lib/ingestion-alarms.ts. Replayed on 14.8 days.'
  - date: 2026-12-23
    status: mature
    who: stkrolikiewicz
    note: 'Both fired in the cutover. lake-fallback counts old datapoints too.'
---

# Alarms for the processor on the box

**Built on 2026-12-22**, as proposed here on 2026-12-18
(`infra/src/lib/ingestion-alarms.ts`). Two new alarms replace five. Both read
metrics the processor sends itself, so they work for the Lambda and for the
service, and the rollback changes no alarm.

## The two new alarms

| Alarm | Fires when | Missing data |
| --- | --- | --- |
| `prices-production-ingestion-stall` | `IngestionLagSeconds` is over 60 in 3 one-minute periods in a row | fires |
| `prices-production-lake-fallback` | `LakeFallbackReads` is 10 or more in each of three 5-minute periods in a row | does not fire |

- **`IngestionLagSeconds`** (new, `Prices/Ingest`): now, minus the close time
  of the newest ledger read by the last run that succeeded. A run that fails
  does not move it, so a failing write shows as a growing lag. The name, the
  threshold and the missing-data rule are the explorer's
  (`production-ingestion-stall`, its 0674).
- **`LakeFallbackReads`** exists and has no alarm. With a store that is gone or
  refuses our keys the lake keeps the lag low, so the first alarm stays quiet
  and only this one says the store is not being read. It also fires during a
  refill and during the rollback: both do read the lake.

## What happens to today's alarms

| Today | Now | Why |
| --- | --- | --- |
| `ledger-processor-lag` (SQS) | replaced by `ingestion-stall` | No queue on the box. It also never saw a stall before our queue (12-11, 11-22 below) |
| `ledger-processor-errors` (Lambda) | replaced by `ingestion-stall` | A crash loop or a failing run stops the lag from resetting. One failed run that then succeeds pages no one, as today |
| `ledger-processor-dlq` | goes | A doorbell in the DLQ is not a lost ledger: every run starts from the cursor. On the box a ledger that cannot be stored holds the cursor, and the lag grows |
| `ledger-processor-dlq-10`, `-50` | go | They said "still broken, and growing" (0204). `rollup-freshness-1m`, `-15m`, `-1h`, `-4h` and `-1d` do the same for a long stall: 15 min, 1 h, 3 h, 12 h, 2 days |
| `ledger-processor-no-invocations` | already gone | Removed by 0346, deleted by the deploy of 2026-12-08 |
| `rollup-freshness-1m` | stays | The only check from outside the processor: another Lambda reads ClickHouse. It catches runs that succeed and write nothing |
| The five others on `Prices/Ingest` | stay | The service sends the same metrics with `Environment=production` |

The old five are deleted with 1f, not at the cutover: `errors` still serves the
rollback. The others stay OK in between, on one condition. **The queue must be
empty when the SQS mapping is disabled.** A doorbell left in it ages for up to
14 days, and `ledger-processor-lag` fires after about 7 minutes.

## What the processor must do

1. **The service sends the lag after every turn of its loop, also after a
   failed one**, at most every 30 s. No background task: each run and each send
   has a time limit (1a), and a loop that hangs is missing data, which fires.
   Before the first successful run it sends nothing.
2. **The Lambda sends it with the metrics of a run that wrote candles.** That
   call goes out already, once a minute, so it costs no extra request.
3. **The service must re-read what the Lambda reads at a cold start**: the
   `is_sac` set, the assets and the pools. The Lambda starts cold every ~2 h
   (93 times in 7.6 days, longest gap 2.4 h), which keeps them fresh by
   accident. A service runs for weeks: a token flagged after its start and traded
   without a SAC proof would be minted as a second identity (0242), and
   `SacCandidatesUnavailable` would stay on until a restart. The smallest fix is to exit cleanly every ~2 h and
   let Docker restart it.
4. **While the store does not answer, wait at most 20 s between attempts.**
   With waits doubling to 60 s the lake is asked after ~3 minutes instead of
   two, and `ingestion-stall` may page first. Computed, not tested.

## Order

1. The Lambda sends `IngestionLagSeconds`: a small PR before 1a, after #464.
2. The two alarms, one release later. A missing metric fires, so an alarm
   deployed together with its metric can page at once.
3. 1e changes no alarm. 1f deletes the old five, puts the lag and the lake
   reads on the dashboard in place of the queue, DLQ and Lambda widgets, and
   rewords `rollup-freshness-1m`, which still sends the reader to the queue.

Two alarms and one metric in, five alarms out: no change in cost, plus under
1 USD a month for the service's sends.

## Measured (2026-12-18, read-only)

**The lag on production runs**, from the processor's log and the ledgers' close
times (Horizon), 5743 runs in 8 hours around three stalls and in a normal hour:

- A normal hour: 2.8 s median, 4.5 s p99, 5.6 s at most.
- No minute outside the three stalls was over 60 s.

| Stall (UTC) | `ingestion-stall` would fire | What fired |
| --- | --- | --- |
| 11-22, upstream, 63 min | 22:36 | `rollup-freshness-1m` 22:51 |
| 12-07, planned reboot of the box, 14 min | 11:04 | `ledger-processor-lag` 11:09 |
| 12-11, upstream, 16 min | 02:24 | `rollup-freshness-1m` 02:36, with the lag back to normal at 02:37 |

The times are for a service that keeps sending a growing lag. From the Lambda,
which falls silent, CloudWatch needs about 10 minutes (the explorer's drill).
An upstream stall also pages the explorer's alarm, on its own topic.

**One datapoint a minute from the Lambda is enough:** in 10 days (14,400
minutes) the only minutes without a candle write were the 15 of 12-11.

**The lake is 3-5 s behind the tip**, against 2-3 s for the explorer's bucket:
median 3-4 s, p99 5 s, at most 8 s, over 4 × 1000 ledgers from 12-13 to 12-18
(`LastModified` minus close time). So 60 s holds when the lake is the source, as
long as the lake itself does not stop, as it did later that day for over 84 minutes
(`R-serve-against-production.md`).
Older files cannot be measured this way: the lake re-uploads them every Sunday.

**Nothing to learn from yet:** in 30 days no Lambda error, no failed run and an
empty DLQ. `LakeFallbackReads` has sent no datapoint since its release on 12-17,
so 10 in 5 minutes is reasoned, not measured: a run on the lake reads every file
of the open minute, about 90 in 5 minutes at one run a minute, and a file that
only came late is 1.

## Replayed on production (2026-12-22, read-only)

- **`IngestionLagSeconds`** since its release (`prod-2026-12-22-3`): a datapoint in
  each of 111 minutes, at most 5.1 s. Under two hours, with no stall in them.
- **The missing-data half** over all CloudWatch keeps at one minute, 14.8 days or
  21,360 minutes. The Lambda sends the lag with a run that wrote candles, so a
  minute without `ClickHouseWriteLatencyMs` is a minute without the lag. There is
  one such gap, the 15 minutes of 12-11: one alarm, for a real stall.
- **`LakeFallbackReads`**: no datapoint in 6 days, so no false alarm, and no test of
  the threshold either.

## In the cutover (2026-12-23, UTC)

- **`ingestion-stall`** fired at 10:16:07, 8 minutes after the last ledger, and
  cleared at 10:18:07. It stayed OK through the rollback.
- **`lake-fallback`** fired three times:

  | Alarm | OK | Reads in the three periods it counted |
  | --- | --- | --- |
  | 10:27:06 | 10:43:06 | 142, 363, 45 |
  | 10:46:06 | 10:48:06 | 110, 20, 97, with two empty periods between the first two |
  | 10:51:06 | 11:06:06 | 20, 97, 40 |

- **Three periods are not always 15 minutes of reads.** 7 minutes over three
  periods were enough for the first. For the second, CloudWatch skipped the periods
  without data and counted one from before them, so it fired 5 minutes into the
  rollback. It clears about 20 minutes after the last read.
- No change proposed: each time the lake was being read.
- The old five stayed OK.
