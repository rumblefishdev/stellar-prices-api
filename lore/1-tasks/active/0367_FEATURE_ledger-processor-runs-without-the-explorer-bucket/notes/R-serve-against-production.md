---
title: '`serve` writes the rows the Lambda wrote, through kills and store failures'
type: research
status: mature
spawned_from: notes/G-service-on-the-box.md
tags: [ledger-processor, hetzner, versitygw, lake]
history:
  - date: 2026-12-18
    status: mature
    who: stkrolikiewicz
    note: 'Evidence for the acceptance criteria of 1a.'
---

# `serve` against production

**Answer:** over 26 hours of ledgers the service wrote the same rows as the
production Lambda, table by table: uninterrupted, under 39 `kill -9`, and
through four kinds of store failure.

## How

- The release binary (`--features aws --bin serve`) on a Mac. Around it: a
  scratch ClickHouse of production's version (26.3.10.60) with
  `schema/init.sql` and a login with the processor's grants, a real versitygw
  (v1.11.0), and a stand-in for CloudWatch. Nothing
  was written to production.
- The start is production's state at 2026-12-17 13:30 UTC: its assets, pools and
  decimals, the `is_sac` set, and the cursor at 66044574. From then on every
  production row is from the Lambda of the last release.
- The store held the 18,719 files of ledgers 66044575-66063293, from the public
  lake. The rows compared are the minutes from 12-17 13:30 to 12-18 15:30,
  ledgers 66044575-66063289.
- Compared: every row of the range, read with `FINAL` on both sides, by count and
  by a hash over the columns.

## Rows over the range

| Table | Rows | Production's | Hash |
| --- | --- | --- | --- |
| `price_ohlcv_1m`, sdex | 563,858 | 563,858 | equal |
| `price_ohlcv_1m`, aquarius | 12,762 | 12,762 | equal |
| `price_ohlcv_1m`, soroswap | 1,511 | 1,511 | equal |
| `price_ohlcv_1m`, sushiswap | 798 | 798 | equal |
| `price_ohlcv_1m`, comet | 251 | 251 | equal |
| `price_ohlcv_1m`, phoenix | 147 | 147 | equal |
| `oracle_prices`, redstone | 6,477 | 6,477 | equal |
| `oracle_prices`, reflector | 624 | 624 | equal without `raw_data` |
| `assets`, new in the range | 143 | 143 | equal |
| `pool_registry`, new in the range | 2 | 2 | equal |

`asset_decimals` got no new row in production in the range, nor here.

**What is left out of the hashes, because another writer changes it in
production afterwards:**

- `volume_quote_usd` and `close_usd`: the enrichment fills them and writes the row
  again with `version + 1`. `version` is compared apart: production minus ours is
  0 or 1 in every row.
- `raw_data` of the reflector rows: `oracle-worker` writes the same key with the
  same price and its own text (`{"symbol":…}` over our `{"asset":…}`).
- `created_at`, `updated_at`: the time of the write.

**What this does not show:** one range, 26 hours. It has all six sources, but no
protocol change and no token whose decimals were read for the first time. The decode and the
extraction are the Lambda's own code; what is new is around them.

## Killed mid-run

The same range again with `kill -9` at random moments, 4 to 26 s after each
start: 39 kills, 25 of them inside a run. Each of the 780 runs that finished
started at the ledger where the one before it ended. The rows, the same table as
above: equal to production's.

## Store failures, on versitygw itself

| What was done | What the service saw | First read from the lake | Store back |
| --- | --- | --- | --- |
| `docker stop` | connection refused | after 141 s | the next run read from it |
| `docker pause`: accepts, never answers | timeout, 6 s a call | after 137 s | the next run read from it |
| A wrong secret | 403 `SignatureDoesNotMatch` | after 135 s | not tried |
| Signed for `eu-central-1` | 400 `AuthorizationHeaderMalformed` | stopped before | not tried |

- The lake comes in at the first attempt after two minutes. With up to 20 s
  between attempts, and up to 8 s for one, that is at most ~2.5 minutes.
- Until then every run failed and the cursor did not move.
- The rows written through these failures, 12-17 13:30 to 18:02: equal to
  production's (70,680 candles, 1,426 oracle rows, 20 assets).
- SIGTERM, four times: exit code 0 within 2 s.
- **versitygw has a region of its own.** Without `VGW_REGION` it is `us-east-1`,
  and it refuses a signature for another one. Hence the required
  `LEDGER_S3_REGION`, apart from `AWS_REGION`.
- A missing key, partition or bucket is a 404 there, as on S3.

## Cost

- **Memory: 174 MB at most**, built for linux/amd64 and run in a container, over
  the heaviest ledgers of the range read at full speed (files up to 713 KB, 32 to a
  run). The Lambda has 512 MB. On the Mac itself the same stretch showed 555 MiB, so
  a laptop's number says nothing about the box.
- **Catching up:** 18,715 ledgers in under 9 minutes.
- **At the tip:** about 1% of one core. A wait shorter than 5 s would mostly
  add requests for the next file to the public lake.

## At the tip

For 30 minutes (16:16 to 16:46 UTC) the service followed the live network, with
each new file copied from the explorer's bucket to the scratch store about as
Galexie will write it.

- The rows from 15:30 to 16:46, that stretch and the one before it read partly
  from the lake: equal to production's (30,437 candles, 415 oracle rows, 4
  assets).
- A minute's candles were written 9 s after the minute ended (median of 30, at
  most 12 s), the copying included.
- No run failed.

## The public lake stood still during the test

Its newest file was ledger 66063454, uploaded 2026-12-18 15:43:46 UTC, while
Horizon and the explorer's bucket went on. It was the newest
still at 17:08 UTC, 84 minutes later. So the 3-5 s in `G-alarms-on-the-box.md` is
a normal day, not a bound: with the box store down at such a moment, prices stop
until one of the two is back. The service behaved as
it should: it asked for the next file every 5 s, kept its cursor, and went on
from the same ledger when the file came.
