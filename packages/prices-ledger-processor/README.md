# prices-ledger-processor

Live ingestion of Stellar ledgers into `prices.price_ohlcv_1m` (task 0038).

A service on ch-prod-01, the `serve` binary
([below](#the-service-on-the-box-serve), task 0367), runs a **reconcile loop**:
read cursor → derive the next Galexie key → fetch → decode → extract + bucket →
write OHLCV candles to ClickHouse → advance the cursor **last**. Until 2026-12-23
a Lambda ran the same loop.

## What it reuses (no drift)

The decode → extract → canonicalise → bucket → write pipeline is **not**
reimplemented here — it is [`prices-ingest-core`](../prices-ingest-core), the
same tested code the SDEX backfill (`sdex-backfill`) runs. Live and backfill
therefore emit byte-identical `prices.price_ohlcv_1m` rows: same surrogate
`asset_id`s (via the shared `AssetRegistry`, with SAC→classic collapse), same
preferred-quote orientation, same `Decimal(38,14)` scaling, same `version`.

This crate owns only the **transport seams**:

| Seam | Local (default) | Service (`aws` feature) |
|------|-----------------|-------------------------|
| `object_fetcher` | `LocalDiskFetcher` (fixtures) | `S3Fetcher` on the box store with the two-minute rule, then the public lake (task 0366) |
| `sink` | `ClickHouseSink::plaintext` / `CountingSink` | `ClickHouseSink::plaintext_as` (plain HTTP on the box) |
| `cursor` | `StubFileCursor` | `ClickHouseCursor` |

## Cargo features

- `default` — lean: the local fixture runner only, no AWS SDK.
- `aws` — the S3 fetcher and the CloudWatch publish: what `serve` needs.

## Run it locally

```bash
# parse + bucket only, no DB (uses bundled fixtures)
cargo run -p prices-ledger-processor --bin prices-cli -- --cursor 62460539 --dry-run

# write into a local Docker ClickHouse (apply the prices schema first via
# `prices-clickhouse-init`)
CLICKHOUSE_URL=http://localhost:8123 \
  cargo run -p prices-ledger-processor --bin prices-cli -- --cursor 62460539
```

Fixtures live under `fixtures/ledgers/<derived-key>` and are **gitignored**
(large binary Galexie objects copied locally); the integration test self-skips
when they are absent.

## The service on the box (`serve`)

```bash
cargo build --release -p prices-ledger-processor --features aws --bin serve
```

One process, one runner: two would race the cursor.

- **A run** is up to 32 ledgers, whole minutes only, cursor last.
  After a run that moved the cursor the next starts at once, otherwise after 5 s.
- **The store is asked first, the public lake second.** A file the store does not
  have is read from the lake at once. A store that gives no answer (403, 5xx,
  timeout, connection error) fails the run; after two minutes of that it counts
  as a miss, and runs read the lake until the store serves a whole run again.
  Such a run asks the store for its first file only. The clock starts again only
  after such a run, so one bad file after good ones reaches the lake too. It is
  in memory: a restart starts it again.
- **Limits:** 60 s a run, 10 s a metric send, 8 s a file read (1 s to connect,
  3 s an attempt, 6 s a call, 2 attempts). After failed runs the wait grows:
  5, 10, then 20 s. A store that answers but does not help never reaches the
  lake: a file that was already bad when it was written fails every run as a
  decode error, and a store that takes 5 to 8 s to send a file cannot deliver a
  minute's 12 files in one run. Both stall the service, and only the alarm on the
  lag sees it. What to do then:
  [the runbook](../../docs/runbooks/deploy-ledger-processor.md#when-the-store-answers-and-ingestion-stands-still).
- **The lag.** `IngestionLagSeconds`, in `Prices/Ingest`: now, minus the close
  time of the newest ledger read by the last run that succeeded. It is sent after
  every turn of the loop, also after a failed run, at most every 30 s, so a
  service that keeps failing shows as a growing lag. Before a run has read a
  ledger and succeeded nothing is sent. The alarm
  `prices-{env}-ingestion-stall` reads it.
- **Every 2 h** it loads the assets, the pools, the decimals and the `is_sac` set
  again: a row added by hand is picked up then, or at a restart.
- **Stop:** SIGTERM ends it after the run it is on, 70 s at most. Give the
  container more than that (`stop_grace_period: 75s`). A kill is safe too: the
  next start repeats the run from the cursor.
- **The cursor must exist.** It is the row `ledger-processor` in
  `prices.ingest_cursor`; the service never seeds one
  ([a new environment](../../infra/README.md#8-after-the-deploy)).

Its environment, all required. A missing or empty value stops the start, and so
does a bucket the store says it does not have (a store that gives no answer
does not):

| Var | Meaning |
|-----|---------|
| `ENV_NAME` | the `Environment` dimension of every metric |
| `LEDGER_S3_ENDPOINT`, `BUCKET_NAME` | the box store and its bucket of ledger files |
| `LEDGER_S3_REGION` | the region the **store** runs as, not AWS's. versitygw's default is `us-east-1`, and it answers 400 to a request signed for another |
| `LEDGER_S3_ACCESS_KEY_ID`, `LEDGER_S3_SECRET_ACCESS_KEY` | keys for the store only |
| `CLICKHOUSE_URL`, `CLICKHOUSE_USER`, `CLICKHOUSE_PASSWORD` | ClickHouse over plain HTTP |
| `AWS_REGION`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` | CloudWatch only (`PutMetricData`): a key of the user in [`infra/README.md`](../../infra/README.md#the-boxs-metrics-user) |

Optional: `SOROBAN_RPC_URL`, by default the public RPC, and `RUST_LOG`.

**The image.** [`Dockerfile`](Dockerfile), linux/amd64, runs as an unprivileged
user. A release builds it after its deploy (`deploy-production.yml`, job
`box-image`) and pushes it to the public package
`ghcr.io/rumblefishdev/stellar-prices-api/prices-ledger-processor`, tagged with
the release tag and the commit. The box pins the digest the job prints, never a
tag; how a new version ships:
[the runbook](../../docs/runbooks/deploy-ledger-processor.md). Public: no secret and no setting goes into the image. CI builds it on
every PR that runs the Rust job, without pushing it. To build it by hand,
from the repository root:

```bash
docker build --platform linux/amd64 -f packages/prices-ledger-processor/Dockerfile .
```

## Known follow-ups

- **Cross-invocation intra-minute aggregation.** Candles aggregate across one
  contiguous run; a minute split across two separate runs lands as two
  `version`-keyed rows (ReplacingMergeTree keeps the latest). Same characteristic
  the backfill has across partition boundaries; a periodic re-aggregation /
  AggregatingMergeTree is the fix.
- **rustls dedup** — `aws-sdk-s3` pulls an older rustls 0.21 alongside our
  0.23.40.
