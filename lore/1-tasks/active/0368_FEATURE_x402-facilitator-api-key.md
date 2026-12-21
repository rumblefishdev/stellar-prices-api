---
id: "0368"
title: "FEATURE: the paid routes send the x402 facilitator an API key"
type: FEATURE
status: active
assignee: karolkow
related_adr: []
related_tasks: ["0356"]
tags: ["x402", "api-key", "effort-small"]
links: []
history:
  - date: 2026-12-17
    status: active
    who: karolkow
    note: "The x402 facilitator will require an API key on testnet, as it does on mainnet."
  - date: 2026-12-21
    status: active
    who: karolkow
    note: "A failed read of the key stops the handler's start, so the secret comes before the deploy."
---

# The paid routes send the x402 facilitator an API key

## Summary

The paid routes (0356) settle payments through the x402 facilitator. It will soon refuse a payment
without an API key on testnet. The API must send one before that day, or every payment fails.

## Status: Active

**Current state:** the code is ready. The key and its secret don't exist yet.

## Context

The facilitator takes no key on testnet today and ignores one it gets, so a key sent early is
harmless. It turns the requirement on only after this API and the explorer's API both send a key.

## Implementation Plan

1. The handler reads the secret at cold start and does not start without it, as with its mTLS
   bundle. The secrets extension answers a missing secret and a throttled read with the same status,
   so the two cannot be told apart.
2. A person creates the secret `prices/production/x402-facilitator-api-key` with an API key as plain
   text.
3. The deploy, after the secret: without it every route of the API would be down.

## Acceptance Criteria

- [ ] With a key, the facilitator gets it as `Authorization: Bearer`; a failed read stops the
      handler's start
- [ ] The key shows in no log, template or commit
- [ ] Production sends a key, and a payment with it settles
