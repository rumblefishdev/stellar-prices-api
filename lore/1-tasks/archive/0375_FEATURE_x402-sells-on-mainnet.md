---
id: "0375"
title: "FEATURE: the paid routes sell for mainnet USDC"
type: FEATURE
status: completed
assignee: karolkow
related_adr: []
related_tasks: ["0356", "0368"]
tags: ["x402", "mainnet", "effort-small"]
links: []
history:
  - date: 2026-12-22
    status: active
    who: karolkow
    note: >
      Stage 2 of 0356: the paid routes sell the whole product for mainnet USDC. It starts without
      one deadline for the whole paid request, which 0356 required first.
  - date: 2026-12-30
    status: completed
    who: karolkow
    note: >
      The code is on develop (#480), not released yet: the next release starts the mainnet sale.
      Closed before that release, so the two checks on production are still open below.
---

# The paid routes sell for mainnet USDC

## Summary

The API's data is mainnet's, but its paid routes (0356) take testnet USDC, which is free. So they
sell only a sandbox. This task moves the payments to mainnet, where the routes sell every asset.

## Status: Completed

**Current state:** merged in #480 on 2026-12-28 and not released yet. On 2026-12-30 production still
asks for testnet USDC. The next release of this API, whatever else it carries, starts the sale on
mainnet, to the account testnet paid: one key serves both networks. That account exists on mainnet
with a USDC trustline since 2026-12-22. Before that release:

- the facilitator's alarms and channels for mainnet should be ready (stellar-x402 0195, still open
  on 2026-12-30; 0191 and 0194 are closed). With one channel payments wait in line, and a buyer at
  its end can pay and get no data;
- mainnet's facilitator has to know the API key this API already sends, and its owner has to be on
  the `basic` plan there. On `free` the sales stop after 1,000 payments a month, which one buyer can
  use up for 1 USDC.

## Context

0356 made mainnet wait for one deadline for the whole paid request. Without it a very slow
settlement can pass API Gateway's 29 s: the buyer pays 0.001 or 0.005 USDC and gets no data. That
loss is accepted at the start; the deadline can follow in the `stellar-x402` crate.

0356 also asked for two things that this task leaves for later:

- monitoring that tells a facilitator outage from ours. A refused key or a stopped facilitator
  answers `402`, which the 5xx alarm doesn't count, so until then only the log tells;
- the paid routes in the OpenAPI document.

The account's own key guards real USDC now, though its secret keeps a testnet name:
`prices/production/x402/testnet-pay-to`.

## Implementation Plan

1. `infra/src/lib/types.ts`: `x402.network` may be `stellar:pubnet`.
2. `infra/envs/production.json`: the network. The account and the prices stay. The sandbox
   ends with it, as it applies to testnet only.
3. A person deploys. The secret `prices/production/x402/api-key` doesn't change: one key serves both
   networks (stellar-x402 0196). A rollback to testnet needs no change of the key either.
4. One paid request on each of the three routes, checked on chain, right after the deploy. It is the
   only proof of the key, and the catalog lists a route only after a payment.

## Acceptance Criteria

- [x] The config check takes `stellar:pubnet` and still refuses any other name
- [x] On mainnet a paid request outside the testnet sandbox reaches the keyed handler
- [ ] `/x402/v1/...` answers `402` with `stellar:pubnet` (to check right after the next release)
- [ ] One payment settles on mainnet and the buyer gets the data (to check right after the next
      release)
- [x] The docs and the agent skill say mainnet
