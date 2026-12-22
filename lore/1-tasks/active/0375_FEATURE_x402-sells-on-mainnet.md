---
id: "0375"
title: "FEATURE: the paid routes sell for mainnet USDC"
type: FEATURE
status: active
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
---

# The paid routes sell for mainnet USDC

## Summary

The API's data is mainnet's, but its paid routes (0356) take testnet USDC, which is free. So they
sell only a sandbox. This task moves the payments to mainnet, where the routes sell every asset.

## Status: Active

**Current state:** the code and `production.json` sell on mainnet, to the account testnet paid: one
key serves both networks. Merged only when that account exists on mainnet with a USDC trustline and
the mainnet key can go in the secret. The next release starts the sale.

## Context

0356 made mainnet wait for one deadline for the whole paid request. Without it a very slow
settlement can pass API Gateway's 29 s: the buyer pays 0.001 or 0.005 USDC and gets no data. That
loss is accepted at the start; the deadline can follow in the `stellar-x402` crate.

## Implementation Plan

1. `infra/src/lib/types.ts`: `x402.network` may be `stellar:pubnet`.
2. `infra/envs/production.json`: the network. The account and the prices stay. The sandbox
   ends with it, as it applies to testnet only.
3. A person puts a mainnet key in the secret `prices/production/x402/api-key`, then deploys. The
   secret holds a testnet key today, so step 2 is merged only when the mainnet key exists.
4. One paid request on `prices-api.sorobanscan.com`, checked on chain.

## Acceptance Criteria

- [x] The config check takes `stellar:pubnet` and still refuses any other name
- [x] On mainnet a paid request outside the testnet sandbox reaches the keyed handler
- [ ] `/x402/v1/...` answers `402` with `stellar:pubnet`
- [ ] One payment settles on mainnet and the buyer gets the data
- [x] The docs and the agent skill say mainnet
