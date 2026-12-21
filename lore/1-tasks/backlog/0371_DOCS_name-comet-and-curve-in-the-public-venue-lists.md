---
id: "0371"
title: "Name Comet and Curve in the public venue lists (API reference, agent skill, portal copy)"
type: DOCS
status: backlog
assignee: okarcz
related_adr: []
related_tasks: ["0369", "0300"]
tags: [layer-docs, priority-low, effort-small, portal, api-docs]
links:
  - "../active/0369_FEATURE_index-the-curve-stableswap-venue.md"
history:
  - date: 2026-12-21
    status: backlog
    who: okarcz
    note: >
      Spawned from 0369 by the operator's decision: the public venue lists
      name neither Comet (0300) nor Curve (0369); fixed in a separate docs
      change after #469 is live, so the docs match production when they ship.
---

# Name Comet and Curve in the public venue lists

## Summary

Comet (since [[0300]]) and Curve (2-coin pools, [[0369]]) are AMM venues the
API prices and returns as `sources` keys (`comet`, `curve`), but the public
lists of venues name five: SDEX, Soroswap, Aquarius, Phoenix, SushiSwap. Add
both where venues are listed.

## Context

Places found on 2026-12-21:

- `packages/prices-api/src/openapi/descriptions.rs:763`: `PriceResponse.sources`
  ("keyed by venue name (`aquarius`, `phoenix`, `sdex`, `soroswap`,
  `sushiswap`)").
- `skills/stellar-prices-api/SKILL.md:30`: "SDEX and the Soroban AMMs
  (Soroswap, Aquarius, Phoenix, SushiSwap)".
- `web/portal/src/landing/Features.tsx:47`, `Faq.tsx:81` ("five venues"),
  `UseCases.tsx:27`; check `Endpoints.tsx` (example keys) too.
- `docs/prices-api-general-overview.md`: venue lists in §2 and the source
  table; decide whether the overview is kept current or historical.
- Found in the #469 review: `web/portal/src/quickstart/QuickStart.tsx:417`
  and the repo `README.md:4-5`.

## Implementation

- Wait until #469 is released and Curve ticks are live (`source = 'curve'`).
- Update each list; say "2-coin Curve pools" only where the scope matters.
- Keep wording in the published API reference and the portal consistent.

## Acceptance Criteria

- [ ] The API reference `sources` description names `comet` and `curve`
- [ ] The agent skill names Comet and Curve
- [ ] The portal copy names every indexed venue (count updated)
- [ ] The overview doc either updated or marked as not tracking venues
