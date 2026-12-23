---
id: "0368"
title: "FEATURE: the paid routes send the x402 facilitator an API key"
type: FEATURE
status: completed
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
  - date: 2026-12-23
    status: completed
    who: karolkow
    note: "The facilitator requires a key on testnet since 2026-12-23, and a payment through production settled with ours."
---

# The paid routes send the x402 facilitator an API key

## Summary

The paid routes (0356) settle payments through the x402 facilitator, which refuses a payment without
an API key on testnet since 2026-12-23. The API sends one since #461.

## Status: Completed

**Current state:** production reads its key at cold start and sends it. The same key serves
both networks, so it stays when the paid routes move to mainnet (0375).

## Context

The facilitator ignored a key on testnet until 2026-12-23, so one sent early was harmless. It turned
the requirement on only after this API and the explorer's API both sent a key.

## Implementation Plan

1. The handler reads the secret at cold start. A failed read is logged as an error and payments go
   without a key.
2. A person creates the secret `prices/production/x402/api-key` with an API key as plain
   text.
3. The deploy, before or after the secret. A new value takes effect at the next cold start.
4. A test payment right after the facilitator starts to require a key. Before that, a payment settles
   with a wrong key too, so it proves nothing.

## Acceptance Criteria

- [x] With a key, the facilitator gets it as `Authorization: Bearer`; without one the API still
      starts
- [x] The key shows in no log, template or commit
- [x] Production sends a key, and a payment settles once the facilitator requires a key

## Implementation Notes

- #461 is in production. `the_facilitator_gets_the_api_key_only_when_one_is_set` in
  `packages/prices-api/tests/x402.rs` pins the header, `debug_output_does_not_show_the_api_key` that
  a log line hides the key.
- Testnet transaction `3c3f18e6b4c4f21c1b810a41e81db6003e490ec2d2ed7fd743ec010c409e0f59` paid
  production on 2026-12-23, after the facilitator began to require a key.

## Design Decisions

### Emerged

1. **A key that cannot be read does not stop the handler**: it logs an error and payments go without
   a key, so the keyed routes never depend on the secret.
