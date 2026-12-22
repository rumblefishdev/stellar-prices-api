---
id: "0373"
title: "Re-check the allow-listed launchpad CB3NZHYF and order book CC3UY463 by 2027-03-31: spot trading on either becomes a venue task"
type: CHORE
status: backlog
assignee: okarcz
related_adr: []
related_tasks: ["0360", "0353", "0100"]
tags: [layer-backend, priority-low, effort-small, coverage-sweep]
links:
  - "../archive/0360_BUG_coverage-sweep-three-new-emitters-since-2026-12-07.md"
  - "../../../packages/coverage-sweep-probe/allowlist.toml"
  - "../../../docs/runbooks/0100-coverage-sweep-triage.md"
history:
  - date: 2026-12-22
    status: backlog
    who: okarcz
    note: >
      Spawned from 0360 future work (Stan's point on #466, the operator's
      decision): a [[contract]] entry skips a contract whatever it does, so
      these two would never page if they start real spot trading.
---

# Re-check the allow-listed launchpad and order book by 2027-03-31

## Summary

[[0360]] allow-listed two contracts by `[[contract]]` that could become real
spot markets: the launchpad `CB3NZHYFSDHB7NBXFVNQLU52SEQB222GSFX4ZY62HJWKCRT4E3N4M2TD`
(bonding curves, plus a built-in pair DEX unused so far) and the permissioned
AMA1/XUSDT order book `CC3UY463ZNXWUL73G5AXBVJY7EUX4GGWA4MPUI5I6MQIQBTYSIHBOM3X`
(two trades, 2026-12-10). A `[[contract]]` entry hides them from the alarm
whatever they do. Look at both again, at the latest by 2027-03-31.

## Context

Allow-listed in #466, released in `prod-2026-12-22`. Each weekly sweep logs
an INFO `allow-listed swap emitter` line per allow-listed row, with
`top_action`, events and txs (added in 659c862f), which is how activity shows.

## Implementation

- Read the weekly runs' `allow-listed swap emitter` lines for both contracts
  in `/aws/lambda/prices-production-coverage-sweep-probe`.
- Launchpad: does the pair DEX (`create_pair`, `swap`, `Swap` event) carry
  trades, i.e. has a launched token graduated to spot trading?
- Order book: does it trade again, and at what size?
- Real spot trading on either: open a venue task (as [[0369]] for Curve) and
  keep the entry until it lands. Neither: record it and close.

## Acceptance Criteria

- [ ] Both contracts' activity since 2026-12-22 recorded here, with the
      sweep log lines or BE `soroban_events` counts
- [ ] Each one kept as allow-listed, or a venue task opened for it
