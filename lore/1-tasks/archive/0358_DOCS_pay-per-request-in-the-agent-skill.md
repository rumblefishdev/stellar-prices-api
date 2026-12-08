---
id: "0358"
title: "Teach the agent skill to pay per request (x402, testnet preview)"
type: DOCS
status: completed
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
  - date: "2026-12-03"
    status: completed
    who: akot
    note: >
      Merged as #442 (e5127474) after stkrolikiewicz's review (one nit, fixed in 977cdd35), and
      released by #444 as prod-2026-12-03 (d817982a) after karczuRF's approval: the raw URL
      serves the new skill. The card's new description is a PR to stellar/stellar-dev-skill from
      akot's account; it changes no file here.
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

## Access flow (akot, 2026-12-02)

With no key the skill no longer stops at "ask for the key". Step 1 checks
`STELLAR_PRICES_API_KEY` (environment, then `.env`); with a key the agent uses `/v1` and offers
nothing else. Without one it offers the ways in that fit the request, each with its cost, and
waits for the user's choice: the stellar-x402 connector (first when `call_paid_http` is among its
tools), a free key through Discord (guided), setting the connector up, or the script. A request
outside the testnet sandbox gets only the key, with the reason. Before the first payment the
agent says the price and waits for a yes.

- "Connector" is the stellar-x402 MCP server in Claude Desktop (+ → Connectors, as in
  stellar-x402 task 0042). Its setup is summarized in the skill and linked to
  `apps/mcp-local/README.md#claude-desktop`, not copied.
- SorobanScan's skill (soroban-block-explorer 0684) gets the same flow without the key step: its
  API stays x402-only.
- Built in this PR (#442) rather than a new one: nothing in it was reviewed yet.

## Implementation Plan

1. `SKILL.md`: the description, a "Pay per request" section (what is sold, the MCP tools, the
   script, the sandbox, what a refusal costs), Step 1 offering the key and pay per request (four ways in since 2026-12-02, see Access flow), the paid routes' rows in
   the errors table, a link to the official agentic-payments skill, the hub's current docs link.
2. `docs/prices-api-general-overview.md` §4 and §7: the key is required on `/v1`, not on the
   `/x402/v1/` twins.
3. Check: every new recipe run verbatim against production on testnet; fresh agents with the
   skill and no API key, one with the MCP server and one without.

## Acceptance Criteria

- [x] `SKILL.md` offers the key and pay per request; every pay-per-request recipe in it ran verbatim against
      production (transaction hashes recorded here)
- [x] A fresh agent with the skill, no API key and a testnet buyer key buys XLM's price, once with
      the stellar-x402 MCP tools and once with the script
- [x] The overview no longer says every public request needs a key
- [x] With no key a fresh agent offers the ways in that fit the request, and pays nothing before
      the user's yes (Access flow, evidence below)
- [x] Released to `master`: the raw URL skills.stellar.org copies serves the new text (#444,
      prod-2026-12-03)

## Evidence (2026-12-01, testnet, buyer `GDARC6Q2…57VZ`)

The script's three blocks were cut out of `SKILL.md` by a script and run unchanged (Node 22.22.1,
`@x402/fetch` and `@x402/stellar` 2.32.0):

| Recipe                    | Answer | Settlement transaction                                             |
| ------------------------- | ------ | ------------------------------------------------------------------ |
| `price` of `native`       | 200    | `1f1cbf57678fcd33b96b671b102d2d518cfaef40923cb7f3b49e584df53ed85f` |
| `ohlcv` of USDC, 24h / 1h | 200    | `3dfdf759afc67c5fec219af3524026c4f25227a3753aabaa86b107fec8b8ee3c` |
| `batch` of both           | 200    | `7f01d25487842e8d6e4f44f02b2c8394d4dca66f34830bf01b842dd7d2588855` |

Without `STELLAR_SECRET_KEY` the script stops before any request; `ohlcv?timeframe=7d` answers
`403 sandbox_scope`, prints `(not settled)` and exits 1.

Fresh agents: `claude -p --model sonnet` from an empty directory outside the repositories, the
skill in its `.claude/skills/`, `--setting-sources project --strict-mcp-config`, asked "What is
XLM's price in USD right now? I have no Prices API key."

- Script (no MCP server, payer key in `.env`): loaded the skill, installed the client, paid,
  answered with the price and `c8f6f11c073e7201fd9392bc8e3bbc19fe72d13fba76bcefe1f7eb278f90cfa2`.
  The key was never printed.
- MCP tools (stellar-x402 `apps/mcp-local` built from develop `d447139b`): `search_resources`,
  then `call_paid_http`, `149c5d2be19825e98b057670e8769c41a4899c4cd0dc7fc89cb6a1c430191647`. Its
  first call trimmed the catalog item and was refused before signing (`invalid_input`, nothing
  paid), so step 2 now says to pass the item whole. Rerun with that text: one call,
  `a4d9be20730cb148c79adb2fc4ab02a3ceb0fbfc8096ea2c517b6edc799b5ec0`.

### Access flow (2026-12-02)

Same setup (`claude -p --model sonnet`, an empty directory, only the skill), asked for XLM's price (P4: AQUA's) with no key in sight, and each transcript checked by a script. Before the
change the agent offered the key and the script but never the connector (P1); after it:

| Scenario                                        | Result                                                                                   |
| ----------------------------------------------- | ---------------------------------------------------------------------------------------- |
| P1: no key, no connector                        | offered the key, the connector's setup and the script; paid nothing                      |
| P2: no key, connector                           | connector first, said 0.001 USDC and asked; on "pay", one `call_paid_http`, `8814c5c6…f43e` |
| P4: AQUA, connector                             | offered only the key, saying the paid routes sell XLM and USDC; paid nothing             |
| P5: no key, payer secret in `.env` | did not look for the payer secret: checked only for the API key, offered the ways in with the price and waited; paid nothing |
| P6: as P5, the user says the payer key is in `.env` | said 0.001 USDC and asked before running the script; paid nothing |
| P3: a key set                                   | not run: no key to test with                                                             |

P2's settlement: `8814c5c6ea983fbb1e742273abeaf3b8bd5bbd47f750c15230cfd1adcf51f43e`. The script
blocks are byte-identical to the ones run on 2026-12-01.

## Emerged

- The skill's key steps described the old Prices portal: "the first sign-in issues the key",
  **Generate API Key**, **Get my API key** and a "suspended" card. Since the shared sign-in
  (sorobanscan-api-portal spec 2026-11-17, decision 4) signing in issues no key; the dashboard's
  Prices API tab offers **Get API Key**. Rewritten to match.
- The skill's human docs link moved to the hub's `/api/docs/prices` (the old address still
  redirects).
