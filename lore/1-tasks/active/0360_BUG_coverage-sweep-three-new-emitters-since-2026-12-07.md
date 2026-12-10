---
id: "0360"
title: "coverage-sweep-unclassified: three swap emitters new since the 2026-12-07 run (an lx_swap router deployed twice, an OTC offer book)"
type: BUG
status: active
assignee: okarcz
related_adr: []
related_tasks: ["0353", "0345"]
tags: [layer-backend, priority-medium, effort-small, coverage-sweep, alarms]
links:
  - "../active/0353_BUG_coverage-sweep-residual-untriaged-since-2026-11-09.md"
  - "../active/0345_BUG_new-comet-pools-dropped-and-unregistered-pool-alarm-reads-ok.md"
  - "../../../docs/runbooks/0100-coverage-sweep-triage.md"
  - "../../../packages/coverage-sweep-probe/allowlist.toml"
history:
  - date: 2026-12-10
    status: backlog
    who: okarcz
    note: >
      Spawned from 0353 by the operator's decision: 0353 covers the 2026-12-07
      run's 16 emitters; these three appeared after it and are triaged here.
  - date: 2026-12-10
    status: active
    who: okarcz
    note: >
      Activated: the coverage-sweep alarm stays in ALARM (and in the daily
      stuck-alarm digest) until these three are listed.
---

# Three new swap emitters since the 2026-12-07 sweep

## Summary

The probe invoke after release #451 (2026-12-09 19:35 UTC, window
65,689,559–65,910,737) reported `unclassified=3 unclassified_events=9`. None
is one of the 12-07 run's 16 ([[0353]]); all three are new. The
`prices-production-coverage-sweep-unclassified` alarm stays in ALARM until
they are classified and listed.

## Context

Preliminary classification from public RPC samples, recorded in [[0345]]
"Results (2026-12-09…)" step 3:

| contract | wasm | events | what it looks like | outcome |
|---|---|---|---|---|
| `CBX6KRT74ZPSIJFNTOX2RWKVIGMWYDUE6ZNMHRZVEYSUIGDCT2IM4KYA` | `b309d279…` | 5 | `lx_swap` router, only caller `GCVZ2EHC…`; the sampled tx carries the pools' own events (Aquarius-style `CD2O2B6P`, Soroswap `CBQDHNBF`) | (c) |
| `CD3GFAWOOD7H2I7HQYUSEVK4O57P2D4NP3FRWDXERJUNCTYL5LEX62RR` | `e54550f2…` | 2 | second deployment of the same router | (c) |
| `CBBVKTOTBDMGL4GBGI5W7KY6QJY6AK5UOB3H5U4MU2YQPY76VTGTCETA` | `9a6408db…` | 2 (1 tx) | OTC offer book, offer not filled | (c) |

## Implementation

- Confirm each outcome on chain per runbook 0100 §3 (more sample txs).
- Decide how to list the `lx_swap` router: one `[[contract]]` per instance,
  or a `not_a_venue` `[[wasm]]` entry. It already runs on two wasms, so a
  wasm entry may not catch the next deployment.
- Allow-list PR, release through `deploy-production.yml`, invoke the probe.

## Acceptance Criteria

- [ ] Each of the three has an outcome recorded here, confirmed on chain
- [ ] Allow-list PR merged and released
- [ ] Production invoke: `coverage sweep complete` with `unclassified=0`,
      alarm OK (or any newer emitter recorded and handled the same way)
