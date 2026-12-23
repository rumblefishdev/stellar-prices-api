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
  - date: 2026-12-22
    status: active
    who: karolkow
    note: "Reversed: the handler starts without the key and logs an error, so the keyed routes never depend on it."
---

# The paid routes send the x402 facilitator an API key

## Summary

The paid routes (0356) settle payments through the x402 facilitator. It will soon refuse a payment
without an API key on testnet. The API must send one before that day, or every payment fails.

## Status: Active

**Current state:** the code is ready and the secret holds the API's key. The
same key serves both networks, so it stays when the paid routes move to mainnet (0375).

## Context

The facilitator takes no key on testnet today and ignores one it gets, so a key sent early is
harmless. It turns the requirement on only after this API and the explorer's API both send a key.

## Implementation Plan

1. The handler reads the secret at cold start. A failed read is logged as an error and payments go
   without a key.
2. A person creates the secret `prices/production/x402/api-key` with an API key as plain
   text.
3. The deploy, before or after the secret. A new value takes effect at the next cold start.
4. A test payment right after the facilitator starts to require a key. Before that, a payment settles
   with a wrong key too, so it proves nothing.

## Acceptance Criteria

- [ ] With a key, the facilitator gets it as `Authorization: Bearer`; without one the API still
      starts
- [ ] The key shows in no log, template or commit
- [ ] Production sends a key, and a payment settles once the facilitator requires a key
