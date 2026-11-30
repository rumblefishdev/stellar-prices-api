---
id: "0356"
title: "Sell three data routes per request through x402 (testnet sandbox)"
type: FEATURE
status: completed
assignee: akot
related_adr: []
related_tasks: []
tags: [layer-backend, priority-medium, effort-medium, api, x402, infra]
links:
  - "https://github.com/rumblefishdev/stellar-x402/blob/develop/lore/1-tasks/active/0041_FEATURE_example-integrations.md"
  - "https://github.com/rumblefishdev/stellar-x402/tree/develop/packages/sdk/rust"
history:
  - date: "2026-11-30"
    status: completed
    who: akot
    note: >
      Merged as #437 (0cb6f497) after stkrolikiewicz's review: 14 decisions, stage 2 and the
      crate's open points in Future Work. Tests 9 + 5 (ClickHouse). Not deployed yet; #440 (0357)
      must reach production first. The live paid run is stellar-x402 0041's.
  - date: "2026-11-27"
    status: active
    who: akot
    note: >
      Created and started. One of the two example integrations of stellar-x402's task 0041:
      a caller with no API key pays USDC for one request. Stage 1 takes testnet USDC for a
      narrowed scope; pubnet is a later task, by settings.
---

# Sell three data routes per request through x402 (testnet sandbox)

## Summary

A caller with no account pays USDC for one request and gets the answer: `price`, `ohlcv` and
`prices/batch` get paid twins under `/x402/v1/`, settled by the stellar-x402 facilitator and
listed in its catalog. The keyed routes, API keys, plans and quotas do not change.

## Context

- stellar-x402 task 0041 (design and plan in its `notes/`): the RFP's two example integrations
  are this API and SorobanScan. The seller side is the Rust crate `stellar-x402`
  (`packages/sdk/rust` there), pinned by `rev`.
- This API has pubnet data only. While payments are in testnet USDC, which is free, the paid
  routes sell a sandbox: an asset allow-list, `ohlcv` for `1h` and `24h` only, a batch of at
  most 5.
- A paid route must not charge for an answer with nothing in it, must not be served from the
  gateway's cache, and a facilitator outage must not touch the keyed routes.

## Implementation Plan

- `packages/prices-api/src/x402/`: settings from the environment, the payment gate (asked on
  the first paid request, never at cold start), the three routes as wrappers over the keyed
  handlers, the sandbox scope.
- Gateway: three keyless methods with caching off and a throttle; the Lambda's settings; its
  timeout from 15 s to 29 s, since a settlement takes about 6 s.

## Acceptance Criteria

- [x] Without `X402_PAY_TO` the paid paths do not exist
- [x] An unpaid request to a paid route answers 402 with the terms and the catalog listing,
      with no API key, and the keyed routes still require theirs
- [x] A paid request is answered with `PAYMENT-RESPONSE`; an answer with nothing in it, an
      off-scope request and any 4xx are not charged
- [x] On testnet the sandbox scope holds for every way to name an asset
- [x] The gateway serves the paid routes without a key, uncached and throttled; no keyed
      method changes

## Implementation Notes

- `packages/prices-api/src/x402.rs`: settings, the gate, the three wrappers, the sandbox. The
  crate `stellar-x402` is pinned to `ff5933c2` of its `develop`.
- The keyed handlers gained one thing each: a response extension (`x402::Nothing`) on a `200`
  with nothing in it. It is never sent, so a key holder's answer is the same bytes.
- Tests: `tests/x402.rs` (9, no ClickHouse, a facilitator mocked on loopback) and
  `tests/x402_it.rs` (5, ClickHouse: the `200`, and each empty answer as an unsettled `404`).
- Gateway: `/x402/{proxy+}` with `GET` and `POST`, keyless, caching off, 10 requests a second
  with a burst of 20 per verb. `envs/production.json` gains `x402` and the handler's timeout
  goes from 15 s to 29 s.
- Run locally against the testnet facilitator on 2026-11-27: the terms carry
  `areFeesSponsored`, the route's template and the request's asset. No paid request was made:
  that needs ClickHouse behind the handler, so it is the evidence run after the deploy.

## Design Decisions

### From Plan

1. **Wrappers over the keyed handlers**, behind the crate's payment layer, with the gate asked
   on the first paid request (`PaymentGate::lazy`).
2. **No data, no charge**: `404 unpriced` for an unpriced asset, `404 no_data` for an empty
   `ohlcv` or a batch with no priced asset (unknown and `unpriced` ones only).
3. **The sandbox applies exactly when the network is testnet**, before any query, and only to
   an asset named as the list writes it.
4. **The handler's timeout is 29 s**, for every route: a settlement takes about 6 s.

### Emerged

5. **The routes are added after `auth::apply`, one by one, and `AppConfig` has no new field.**
   The plan put the settings in `AppConfig` (46 literals to edit in the tests) and an exemption
   in `auth::is_exempt`. Adding the routes outside the key gate needs neither. `Router::merge`
   was the first attempt and was measured to replace the fallback with one the key gate does
   not wrap: an unknown path answered `404` where it answers `401` today.
6. **A response extension marks an empty answer.** The keyed handlers return a built
   `Response`, and splitting `get_ohlcv` into a typed core would have touched 270 lines that
   key holders depend on.
7. **A paid answer is `Cache-Control: no-store`.** The keyed answer says `public, max-age=10`,
   and the crate would only have added `private` to it.
8. **One greedy gateway resource, not three.** The plan had three resources. One
   `/x402/{proxy+}` gives the prefix one limit per verb, as the design asks, and a later paid
   route needs no gateway change. An unknown path under it reaches the Lambda, throttled, and
   gets an empty-body `404` (no key gate without `API_KEYS`, so no envelope), and
   `GET /x402/v1/prices/batch` a `405`. Nothing is charged for either.
9. **The paid routes are not in the OpenAPI document**, and `verify-openapi-routes.mjs` skips
   the prefix on the gateway side only. A buyer reads the terms from the `402` and the catalog.
10. **No facilitator API key setting.** Our facilitator asks for one on pubnet only.
11. **A malformed setting leaves the API running without paid routes**, logged as an error,
    where a panic at cold start would take the keyed routes down with it. Malformed means an
    address, a price, a network or a URL that does not parse. A well-formed wrong value (a
    mistyped facilitator host) leaves the routes in place, and each request to them is a
    `5xx`.
12. **`prices-production-api-5xx` counts the paid routes too, and sees an outage only on cold
    instances.** Before an instance's first `/supported` read, an outage makes each request to
    a paid route a `5xx`. After it the crate keeps the answer: unpaid requests get `402` terms,
    and a `/verify` or `/settle` that cannot reach the facilitator gets `402` (as
    `@x402/express`); only a timeout or an unreadable answer is a `502`. The facilitator's own
    uptime checks and alarms (stellar-x402) watch its outages; this alarm does not page the
    Prices on-call for them. A cold `5xx` carries no `Retry-After`: that is the crate's
    answer, for stellar-x402.
13. **One deadline per call, not per request.** The crate bounds each facilitator call (25 s)
    and nothing bounds their sum: `/supported` (5 s, once), `/verify`, the handler, `/settle`
    and a second `/settle` after `settlement_pending` can pass API Gateway's 29 s. The buyer
    then gets `504` while the payment may land, and cannot fetch the answer with it again.
    Accepted on testnet (stellar-x402 0041's decision 14); a still-pending settlement logs an
    `error`. Synth refuses `stellar:pubnet` until stage 2 (Future Work) has one deadline.
14. **The sandbox is checked in the handler, behind the payment layer**, so a request outside
    it first gets `402` terms, and a paid one costs a `/verify` before the `403 sandbox_scope`.
    Nothing is charged; a layer in front of the payment one would spare a buyer the signature.
    Stage 2 lifts the sandbox, so it is not worth a layer now.

## Future Work

Stage 2, pubnet. Synth refuses `stellar:pubnet` until it is done. It waits for the
facilitator to serve pubnet (stellar-x402 0126). It needs:

- **One deadline for the whole paid request**, in the stellar-x402 crate: settle gets what is
  left, and an answer that was paid for is never lost (decision 13). The facilitator's own
  settle budget (30 s) has to fit inside it too.
- The facilitator's API key (a setting, a secret, `Facilitator::with_api_key`), and a receiving
  account on pubnet with an owner.
- The sandbox lifted (decision 14 goes with it), and the paid routes in the OpenAPI document
  with `verify-openapi-routes.mjs` comparing them.
- Monitoring that tells a facilitator outage from ours (decision 12).

For the stellar-x402 crate, besides the deadline:

- A cold instance that cannot read `/supported` answers `500`/`502` with no `Retry-After`;
  `503` with `Retry-After` would say the seller is down for now.
- `PaymentGate::lazy` keeps the first successful `/supported` for the instance's life, even
  one that does not list the network (`{}` parses): a facilitator fixed in place leaves warm
  instances answering `500` until they are recycled.
- A `/settle` that fails in transport after the facilitator received it answers `402
  settlement_failed` with no transaction, while the transfer may land.
