---
id: "0362"
title: "Flaky portal test: the landing-to-dashboard redirect case in web/portal/src/app/app.spec.tsx"
type: BUG
status: backlog
related_adr: []
related_tasks: []
tags: [layer-frontend, priority-low, effort-small, tests, ci]
links:
  - "../../../web/portal/src/app/app.spec.tsx"
history:
  - date: 2026-12-10
    status: backlog
    who: okarcz
    note: >
      Noted as flaky in the 2026-12-09 session; recorded on
      the operator's decision so it is not lost.
---

# Flaky portal test: landing-to-dashboard redirect

## Summary

`web/portal/src/app/app.spec.tsx:221` (around the case "sends a signed-in
visitor from the landing to the dashboard") fails intermittently and passes
on a re-run. A flaky test costs CI re-runs and hides real failures.

## Implementation

- Reproduce: run the portal tests repeatedly through nx and record the
  failure message and rate.
- Find the race (`waitFor` on the redirect, the mocked sign-in, shared
  `lastPath` state between cases) and fix the test, not the timeout.

## Acceptance Criteria

- [ ] Failure message and rate recorded here
- [ ] Cause fixed; the spec passes in a loop of at least 50 runs
