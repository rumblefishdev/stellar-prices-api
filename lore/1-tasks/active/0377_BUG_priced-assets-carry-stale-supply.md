---
id: "0377"
title: "BUG: assets with a price carry a token supply up to 10 days old"
type: BUG
status: active
assignee: karolkow
related_adr: []
related_tasks: ["0039", "0084"]
tags: ["supply", "market-cap", "effort-small", "priority-medium"]
links: []
history:
  - date: 2026-12-28
    status: active
    who: karolkow
    note: >
      Raised from a review of the alarms and data of 2026-12-24 to 2026-12-28.
---

# Assets with a price carry a token supply up to 10 days old

## Summary

A user sees a market cap computed from a supply that can be 10 days old. The supply worker
refreshes every classic asset in turn and gives no priority to the ones we show a price for.

## Status: Active

**Current state:** not started.

## Context

- `load_stalest_credit_assets` (`packages/supply-worker/src/lib.rs`) takes the assets with the
  oldest `fetched_at` first (0084). A run takes about 850 of about 218,700 assets, once an hour.
- Measured on production, 2026-12-28: the oldest supply is 10.7 days old, and 97% of the assets
  with a price have a supply older than 48 hours.

## Implementation Plan

1. Count the classic assets with a price in production. At about 850 an hour, 12 hours cover about
   10,000 assets. If there are more, 12 hours is too short: the other assets would never have
   their turn.
2. Order the worker's queue: first the assets with a price whose supply is older than the chosen
   age, then all the others, oldest first, as today.

## Acceptance Criteria

- [ ] The number of classic assets with a price is recorded here, and the chosen age leaves room
      for the other assets in every day
- [ ] An asset with a price and an old supply is loaded before an older asset without a price
- [ ] An asset with a price and a fresh supply does not go first, so the others still get refreshed
- [ ] After the release, the share of assets with a price and a supply older than 48 hours is
      recorded here
