---
id: "0374"
title: "The coverage-sweep-unclassified alarm description still says swap/trade-shaped; the sweep matches exchange since 0360"
type: CHORE
status: backlog
assignee: okarcz
related_adr: []
related_tasks: ["0360", "0100"]
tags: [layer-infra, priority-low, effort-small, coverage-sweep, alarms]
links:
  - "../archive/0360_BUG_coverage-sweep-three-new-emitters-since-2026-12-07.md"
  - "../../../infra/src/lib/stacks/observability-stack.ts"
history:
  - date: 2026-12-22
    status: backlog
    who: okarcz
    note: >
      Spawned from 0360 future work. #466 updated the code comments but not
      this description, so prod-2026-12-22 shipped Observability without it;
      the ALARM -> OK Slack message of 2026-12-22 still read "swap/trade-shaped".
---

# Coverage-sweep alarm description names `exchange`

## Summary

Since [[0360]] (#466) the coverage sweep matches topics with `swap`, `trade`
or `exchange`. The alarm `prices-production-coverage-sweep-unclassified`
still describes the contracts as "swap/trade-shaped"
(`infra/src/lib/stacks/observability-stack.ts`, `CoverageSweepUnclassifiedAlarm`).
Name `exchange` too, so whoever triages from Slack knows Curve-style
`exchange` emitters count.

## Implementation

- Change "swap/trade-shaped" to "swap/trade/exchange-shaped" in the
  description. Keep it under CloudWatch's 1,024 characters.
- Ships with the next Observability deploy (any release does it).

## Acceptance Criteria

- [ ] Description updated and released; `aws cloudwatch describe-alarms`
      shows the new text
