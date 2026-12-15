---
title: 'The processor emits the same rows from lake files as from the bucket'
type: research
status: mature
tags: [ledger-processor, galexie, s3, lake]
history:
  - date: 2026-12-14
    status: mature
    who: stkrolikiewicz
    note: 'Measured 2026-12-14 with tests/lake_equivalence_it.rs'
---

# Lake files vs bucket files: processor output

**Answer:** in all 8 windows (80,000 ledgers, protocols 26–30, every venue) the
processor emitted the same rows from the public lake's files as from the
explorer's bucket: 2,282,272 rows, none only on one side.

## How

`tests/lake_equivalence_it.rs`: one `Reconciler` per source over the same range,
`run_terminal`, an empty asset registry, the pool registry from production
(`prices.pool_registry FINAL`, 1,012 pools, as the Lambda loads it at a cold
start), the default decimals resolver (public RPC). A sink records every row
the Lambda would write; the two recordings are compared as multisets. Files:
our bucket by `aws s3 sync`, the lake (`us-east-2`) by `curl`; every file passed
`zstd -t` (48 lake files cut short by a restarted download were fetched again).

## Windows (10,000 ledgers each, chosen on purpose)

| Window start | Why                                  | Candles   | Oracle | Assets | Decimals | Equal |
| ------------ | ------------------------------------ | --------- | ------ | ------ | -------- | ----- |
| 62,530,000   | oldest in our bucket, protocol 26    | 218,958   | 1,048  | 3,189  | 3        | yes   |
| 62,790,000   | busiest (5.3 M transactions)         | 682,973   | 2,349  | 4,576  | 4        | yes   |
| 63,380,000   | protocol 27 upgrade (63,386,819)     | 345,139   | 1,286  | 3,365  | 4        | yes   |
| 64,450,000   | protocol 28 upgrade (64,458,446)     | 119,791   | 3,069  | 2,412  | 7        | yes   |
| 64,710,000   | protocol 29 upgrade (64,717,645)     | 196,721   | 3,213  | 3,574  | 6        | yes   |
| 65,630,000   | protocol 30 upgrade (65,633,432)     | 207,043   | 4,714  | 3,940  | 13       | yes   |
| 65,840,000   | most Comet and Phoenix candles       | 329,252   | 4,586  | 3,918  | 8        | yes   |
| 65,980,000   | newest; written by the box's Galexie | 131,308   | 3,369  | 2,430  | 4        | yes   |
| **Total**    |                                      | 2,231,185 | 23,634 | 27,404 | 49       |       |

Every window had candles of all six venues (sdex, aquarius, soroswap,
sushiswap, phoenix, comet).

**Order.** The rows of a window come out in another order in every run: the
per-venue candle batches and new assets follow `HashMap` iteration order. A
control run of our files against themselves (62,530,000) differs in order the
same way, so this is the process, not the source.

## What this sample cannot show

- 80,000 of ~3.46 M ledgers in our bucket (2.3%).
- Pool discovery from factory events: the pool registry was preloaded, so no
  window learned a pool (0 pool rows on both sides).
- The Lambda's SAC proof from the explorer's `is_sac` set (not used locally).
- The lake as a service: how late SDF writes a file (ledger 65,990,000: 2 s
  after ours), and that the lake keeps old files.
