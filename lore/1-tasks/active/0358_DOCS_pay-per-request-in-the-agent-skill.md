---
id: "0358"
title: "Teach the agent skill to pay per request (x402, testnet preview)"
type: DOCS
status: active
assignee: akot
related_adr: []
related_tasks: ["0356", "0318"]
tags: [docs, agents, x402, priority-medium, effort-small]
links:
  - "https://skills.stellar.org"
  - "https://github.com/stellar/stellar-dev-skill/blob/main/site/src/data/skills.ts"
  - "https://github.com/rumblefishdev/stellar-x402/tree/develop/apps/mcp-local"
history:
  - date: "2026-12-01"
    status: active
    who: akot
    note: >
      Created and started. Item 4 of the M1/M2 polish list: the skill on skills.stellar.org
      offers 0356's pay-per-request routes beside the free key.
---

# Teach the agent skill to pay per request (x402, testnet preview)

## Summary

`skills/stellar-prices-api/SKILL.md` knows only the free API key. Since 0356 three routes have
keyless twins under `/x402/v1/` that an agent pays per request in USDC through x402. The skill
gets that second path, the way akot's Claude Desktop run paid (stellar-x402 task 0042): with the
stellar-x402 MCP server's tools when the agent has them, else with a short script on the upstream
`@x402/fetch`. The docs that say every request needs a key are corrected.

## Context

- Paid twins (0356): `GET /x402/v1/assets/{id}/price` for 0.001 USDC, `GET …/ohlcv` and
  `POST /x402/v1/prices/batch` for 0.005. They take testnet USDC, so they sell a sandbox: `native`
  and USDC, `ohlcv` for `1h` or `24h` without `start` or `end`, a batch of at most 5. Anything else
  is `403 sandbox_scope` and is not settled.
- The card on skills.stellar.org (stellar/stellar-dev-skill#141, task 0318) serves this file raw
  from `master`, so the change reaches agents with the next release.
- akot's decisions (2026-12-01): pay per request is described as a testnet preview; the skill
  uses the MCP tools first and a script on the upstream `@x402/fetch` + `@x402/stellar` as the
  fallback (our MCP server and SDK are not on npm); the card's description changes in a separate
  PR to stellar/stellar-dev-skill, from akot's account.
- Spike 2026-12-01, upstream `@x402/fetch` 2.32.0 with `spendControls.maxAmountPerPayment:
  "$0.01"`, buyer `GDARC6Q2…57VZ`: `price` and `batch` paid (testnet transactions
  `d446c4ea964562261d350a65e62469876f561267a075baa0b6b2b171d047717b` and
  `572a15dc641357bf9c46533b405976a898c519d837435f7e93f1bf940a7cb011`); a cap below the price is
  refused before anything is signed; AQUA answers `403 sandbox_scope` with no settlement.

## Implementation Plan

1. `SKILL.md`: the description, a "Pay per request" section (what is sold, the MCP tools, the
   script, the sandbox, what a refusal costs), Step 1 offering both paths, the paid routes' rows in
   the errors table, a link to the official agentic-payments skill, the hub's current docs link.
2. `docs/prices-api-general-overview.md` §4 and §7: the key is required on `/v1`, not on the
   `/x402/v1/` twins.
3. Check: every new recipe run verbatim against production on testnet; fresh agents with the
   skill and no API key, one with the MCP server and one without.

## Acceptance Criteria

- [ ] `SKILL.md` offers both paths; every pay-per-request recipe in it ran verbatim against
      production (transaction hashes recorded here)
- [ ] A fresh agent with the skill, no API key and a testnet buyer key buys XLM's price, once with
      the stellar-x402 MCP tools and once with the script
- [ ] The overview no longer says every public request needs a key
- [ ] Released to `master`: the raw URL skills.stellar.org copies serves the new text
