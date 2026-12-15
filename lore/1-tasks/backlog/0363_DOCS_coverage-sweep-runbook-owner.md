---
id: "0363"
title: "Agree an owner for the weekly coverage sweep with the team and write it into runbook 0100 §1"
type: DOCS
status: backlog
related_adr: []
related_tasks: ["0353", "0100", "0214", "0360"]
tags: [docs, observability, coverage, alarms, priority-medium, effort-small]
links:
  - "../../../docs/runbooks/0100-coverage-sweep-triage.md"
  - "../archive/0353_BUG_coverage-sweep-residual-untriaged-since-2026-11-09.md"
history:
  - date: 2026-12-10
    status: backlog
    who: okarcz
    note: >
      Spawned from 0353's last acceptance criterion, on the operator's
      decision, so 0353 can close. Documentation and a team agreement only, no
      code.
---

# Agree an owner for the weekly coverage sweep

## Summary

Runbook 0100 §1 still reads `OWNER: TBD — to be agreed with the team (AC8
open)`. `prices-production-coverage-sweep-unclassified` went to ALARM on
2026-11-09 and nobody acted on it for three Monday runs: [[0353]] names the
missing owner as the reason. Agree an owner with the team and write it in.

## Context

- The sweep runs every Monday 05:17 UTC; the runbook's service level is to
  triage a non-zero residual before the next Monday run.
- While the alarm stays in ALARM, the daily stuck-alarm digest ([[0214]],
  10:16 UTC) re-lists it on the ops channel.
- Triage itself: runbook 0100 §3. Recent examples: [[0353]], [[0360]].

## Implementation

- Ask the team who owns the weekly result (a person, or a rota with a named
  backup), and how a handover is recorded.
- Replace the TBD line in `docs/runbooks/0100-coverage-sweep-triage.md` §1 with
  the owner (by role, per the no-personal-names rule for docs, or as the team
  decides) and where the agreement was made.

## Acceptance Criteria

- [ ] Owner agreed with the team; where and when recorded here
- [ ] Runbook 0100 §1 names the owner; no `TBD` left in §1
