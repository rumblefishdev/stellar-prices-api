---
name: stellar-prices-api
description: Use when you need the USD or XLM price of a Stellar asset — XLM, USDC, any classic CODE:ISSUER asset or Soroban token — current prices, 24h change and volume, OHLCV candles / price history, oracle readings, or many prices in one call. Covers the Rumble Fish Stellar Prices API (prices across SDEX, Soroswap, Aquarius, Phoenix and SushiSwap, with a cross-venue 24h VWAP), its free API key, paying per request with no key through x402 in mainnet USDC, endpoints, curl recipes and error handling.
license: MIT
---

# Stellar Prices API

REST API with USD and XLM prices for the assets traded on SDEX and the supported
Soroban AMMs: classic assets, XLM and Soroban tokens. Rumble Fish runs it for
the Stellar ecosystem.

**Free: 100,000 requests/month per key. A key takes about a minute to get.**

**No key? An agent can pay per request** in mainnet USDC through x402, with no
account. See [Pay per request](#pay-per-request-x402).

## When to use this skill

Horizon and RPC are the source of raw chain data; this API aggregates prices on
top of it. Horizon's `/trade_aggregations` gives candles for one asset pair at a
time, built from classic (SDEX) trades, so swaps on Soroban AMMs are not in it.
RPC returns contract events for a limited window: about 7 days with the default
retention. Use this API when the task needs:

- **A USD price** for any asset, ready to use, without routing its pairs to a
  USD stablecoin yourself.
- **One view across venues**: SDEX and the Soroban AMMs (Soroswap, Aquarius,
  Phoenix, SushiSwap), with a 24h VWAP that filters out low-volume venues and
  outliers, plus a per-venue breakdown.
- **Price history**: OHLCV candles from 1 minute to 1 month, in USD or against
  XLM.
- **Many assets at once**: up to 100 prices in one request.
- **An oracle cross-check**: the latest Reflector reading, to compare with the
  traded price.

This API only reads prices.

## Related skills

The official Stellar skills cover what this API does not:

- Balances, transactions, contract events, ledgers →
  [Stellar data: RPC + Horizon](https://skills.stellar.org/skills/data/SKILL.md)
- Issuing assets, trustlines, the SAC bridge →
  [Stellar assets](https://skills.stellar.org/skills/assets/SKILL.md)
- A dApp or frontend that shows these prices (keep the key on its backend) →
  [Frontend & wallets](https://skills.stellar.org/skills/dapp/SKILL.md)
- x402 in general: paying other APIs, or selling your own →
  [Agentic payments](https://skills.stellar.org/skills/agentic-payments/SKILL.md)

## Step 1: choose how to get the data (do this first)

Every `/v1` endpoint needs an API key. Before the first call, look for it in
the `STELLAR_PRICES_API_KEY` environment variable, then in a
`STELLAR_PRICES_API_KEY=` line of the project's `.env`. This check reads that
one line without executing `.env` and without printing the key:

```bash
KEY=${STELLAR_PRICES_API_KEY:-$(sed -n 's/^\(export \)*STELLAR_PRICES_API_KEY=//p' .env 2>/dev/null | head -1 | tr -d "\"'\r")}
[ -n "$KEY" ] && echo "key set" || echo "key missing"
```

**Key set:** use `/v1` as the rest of this skill shows, and offer nothing else.

**Key missing:** do not call `/v1` without a key, and do not guess or invent
prices. Tell the user there is no key, offer the ways in that fit the request,
each with what it costs, and wait for their choice:

1. **The stellar-x402 connector**, when `call_paid_http` is among your tools and
   its description says it pays on Stellar mainnet: you pay per request while
   you chat, from 0.001 USDC a request, real money. Put it first. See [With the stellar-x402 MCP tools](#with-the-stellar-x402-mcp-tools).
2. **A free API key**: every asset and route, 100,000 requests a month, about a
   minute through Discord. See [Get a free API key](#get-a-free-api-key).
3. **Setting up the connector**, when no `call_paid_http` among your tools pays on
   mainnet (one on testnet cannot pay here; mainnet's is added beside it):
   the user adds the stellar-x402 MCP server to Claude Desktop once, then you
   pay per request while you chat. See
   [Setting the connector up](#with-the-stellar-x402-mcp-tools).
4. **A script**: you run a short Node script that pays from the account whose
   secret the user puts in `STELLAR_SECRET_KEY`. See [With a script](#with-a-script).

Options 1, 3 and 4 pay per request, in real money: 0.001 mainnet USDC for a
price, 0.005 for candles and batches. They sell the same data as the key, for
those three routes only; for any other route offer only the free key. A
payer secret already in the environment or in `.env` is not a choice: still
offer the ways in and wait.

### Get a free API key

Walk the user through it:

1. Open https://sorobanscan.com/api/prices-api/?utm_source=stellar-skill
2. Click **Sign in with Discord**. The account must be a member of the
   [Stellar Developers Discord](https://discord.gg/stellardev), must have passed
   the server's membership screening, and must be older than 5 minutes.
3. On the dashboard's **Prices API** tab, click **Get API Key**: the key is
   issued, free. Then click **Copy key**. Signing in alone issues no key.

Then have the user put it in the project's `.env` as
`STELLAR_PRICES_API_KEY=...`, and run the check above again once they say it is
set. An `export` in another terminal does not reach this session; it works
only if they start you again from that shell. They never paste the key into
the chat.

> **Never suggest Regenerate as a fix.** Each Discord account has one active
> key. **Regenerate** on the dashboard deactivates it within about 30 s and
> issues **no new key until the next quota period** (the 1st of the month,
> 00:00 UTC). It is allowed once per period and cannot be undone, so the user
> can be left without any key for weeks. It does not fix a 403, a 429 or any
> other error. Suggest it only when the key has leaked, and tell the user about
> the wait before they press it. After a regenerate, the dashboard shows the
> date a new key can be issued; from then on it offers **Get API Key** again.

Handle the key like a secret:

- Never print it, log it, or commit it.
- Never put it in client-side or browser code. Call the API from a backend and
  read the key from the environment there.

## Pay per request (x402)

Three routes have a keyless twin under `https://prices-api.sorobanscan.com/x402/v1`.
The caller pays each request in USDC through [x402](https://www.x402.org): the
first answer is `402` with the terms, the paid retry gets the data, and the
[stellar-x402 facilitator](https://sorobanscan.com/api/x402-facilitator/) settles the
payment on Stellar. No key, no account with us, no XLM for fees.

| Route                            | USDC  |
| -------------------------------- | ----- |
| `GET /x402/v1/assets/{id}/price` | 0.001 |
| `GET /x402/v1/assets/{id}/ohlcv` | 0.005 |
| `POST /x402/v1/prices/batch`     | 0.005 |

They answer the same JSON as their `/v1` twins, for every asset, and take
**mainnet USDC: real money**. A payment is settled only when the route answers below `400`, so a
refused request costs nothing. Once the payment was sent, though, a `402` that
carries a `PAYMENT-RESPONSE`, a `502` or a `504` may still settle: check the
payer's last transaction on a block explorer before paying again.

**Ask before paying.** Before the first payment, tell the user what the task costs: each paid request, and the total when there is more than one. Then wait for a yes. Later payments in the same conversation need no new yes.

**The payer** is a Stellar mainnet account with a USDC trustline and some USDC. A
user who has none makes one in a wallet, or in
[Stellar Lab](https://lab.stellar.org) set to mainnet: create a key pair, send
the account a few XLM (the network locks 1 XLM for the account and 0.5 for the
trustline), add a trustline to
`USDC:GA5ZSEJYB37JRC5AVCIA5MOP4RHTM335X2KGX3IHOJAPP5RE34K4KZVN`, then send it USDC
on Stellar. The setup in the
[agentic-payments skill](https://skills.stellar.org/skills/agentic-payments/SKILL.md)
makes a testnet account, which cannot pay here. The payer's secret key stays with the user: they put it in the MCP
server's config, or in `STELLAR_SECRET_KEY` for the script, themselves. Never
ask for it in the chat, and never print, log or commit it. Use one that holds
only what the user is willing to spend.

### With the stellar-x402 MCP tools

When the user chose the connector and said yes, and your tools include `call_paid_http` from the
[stellar-x402 MCP server](https://github.com/rumblefishdev/stellar-x402/tree/develop/apps/mcp-local)
(set up in Claude Desktop or another MCP client), pay with it:

1. `search_resources` with a query such as `price of a Stellar asset`. Take the
   item whose `resource` is `https://prices-api.sorobanscan.com/x402/v1/assets/:/price`
   (`:` stands for the asset), or the `ohlcv` or `prices/batch` one.
   The catalog lists a route only after its first payment on mainnet. When it is
   not there, do not take another seller's: check the price with `get_resource`
   on the address below, then pay with `call_paid_http` without `listing`.
2. `call_paid_http` with `url` set to the concrete address, e.g.
   `https://prices-api.sorobanscan.com/x402/v1/assets/native/price`, `method`
   `GET`, and that item as `listing`, whole and unchanged (a trimmed item is
   refused). The batch is `method` `POST` with `body`
   `{"assets": ["native", "USDC:GA5ZSEJYB37JRC5AVCIA5MOP4RHTM335X2KGX3IHOJAPP5RE34K4KZVN"]}`.
3. The result holds the route's `status` and `body`, and the settlement's
   `transaction`.

The server must be set to mainnet (`STELLAR_X402_NETWORK` `stellar:pubnet`); a
testnet one cannot pay here. It counts every payment it sends, so a request the
route refuses (nothing settled) still ends as `payment_unknown` and uses up the
server's daily budget. The same error also comes after a timeout or an answer over
the server's size limit, when the money may have moved: before you pay again, pass the
error's `payment` to `check_payment`, and pay only when it says `not_settled`. The `0.005` routes need `STELLAR_X402_MAX_PER_CALL` of at
least `50000`.

**Setting the connector up.** Without `call_paid_http`, the user sets the
connector up once, in Claude Desktop: clone its `develop` branch (`git clone -b develop https://github.com/rumblefishdev/stellar-x402`; the default branch pays on testnet only), build `apps/mcp-local`, and add
it to `claude_desktop_config.json` with `STELLAR_X402_DISCOVERY_URL` set to
`https://x402-facilitator.sorobanscan.com`, `STELLAR_X402_NETWORK` set to
`stellar:pubnet`, the `https` URL of a mainnet Soroban RPC in
`STELLAR_X402_RPC_URL`, the payer's secret in `STELLAR_X402_SECRET_KEY`, a `STELLAR_X402_MAX_PER_CALL` of at least `50000`,
a `STELLAR_X402_DAILY_BUDGET`, and `STELLAR_X402_MAX_RESPONSE_BYTES` set to `2000000`:
up to 5000 candles come in one answer, over the default 100 kB, and an answer refused
for its size is already paid for. Then they quit Claude Desktop fully and start it
again: the server shows under + → Connectors, and its tools are there in a new
conversation. The steps and a config to copy:
[the server's README, Claude Desktop](https://github.com/rumblefishdev/stellar-x402/blob/develop/apps/mcp-local/README.md#claude-desktop).
The connector reads `STELLAR_X402_SECRET_KEY`, not the script's
`STELLAR_SECRET_KEY`. If you have its `search_resources` but not
`call_paid_http`, it runs without a payer: the user adds
`STELLAR_X402_SECRET_KEY` and the two limits to its config and restarts Claude
Desktop.

### With a script

When the user chose the script, run the upstream x402 client from Node 22.12 or newer.
Install it once, in a directory of its own:

```bash
npm init -y >/dev/null && npm pkg set type=module
npm install @x402/fetch@2 @x402/stellar@2
```

```js
// pay.mjs: node pay.mjs <url> [JSON body, sent as a POST]
import {
  wrapFetchWithPaymentFromConfig,
  decodePaymentResponseHeader,
} from '@x402/fetch';
import { createEd25519Signer } from '@x402/stellar';
import { ExactStellarScheme } from '@x402/stellar/exact/client';

const secret = process.env.STELLAR_SECRET_KEY;
if (!secret) throw new Error('STELLAR_SECRET_KEY is not set');
// Mainnet has no default RPC: https://developers.stellar.org/docs/data/apis/rpc/providers
const rpcUrl = process.env.STELLAR_RPC_URL;
if (!rpcUrl) throw new Error('STELLAR_RPC_URL is not set');
const [url, body] = process.argv.slice(2);
const signer = createEd25519Signer(secret, 'stellar:pubnet');
const pay = wrapFetchWithPaymentFromConfig(fetch, {
  schemes: [
    {
      network: 'stellar:pubnet',
      client: new ExactStellarScheme(signer, { url: rpcUrl }),
    },
  ],
  spendControls: { maxAmountPerPayment: '$0.01' }, // a higher price is refused before signing
});
const res = await pay(
  url,
  body
    ? { method: 'POST', headers: { 'content-type': 'application/json' }, body }
    : {},
);
const receipt = res.headers.get('payment-response');
console.error(
  `HTTP ${res.status}`,
  receipt
    ? decodePaymentResponseHeader(receipt)
    : '(no settlement in the answer)',
);
console.log(await res.text());
if (!res.ok) process.exitCode = 1;
```

The user puts `STELLAR_SECRET_KEY` and `STELLAR_RPC_URL` in the project's `.env`, which
`--env-file-if-exists` reads without printing it (give it that file's path when
you run the script from its own directory). An `export` in another terminal does
not reach this session; it works only if they start you again from that shell.
The answer goes to stdout, the status and the settlement to stderr:

```bash
X402=https://prices-api.sorobanscan.com/x402/v1
USDC=USDC:GA5ZSEJYB37JRC5AVCIA5MOP4RHTM335X2KGX3IHOJAPP5RE34K4KZVN

node --env-file-if-exists=.env pay.mjs "$X402/assets/native/price" | jq '{price_usd, as_of}'
node --env-file-if-exists=.env pay.mjs "$X402/assets/$USDC/ohlcv?timeframe=24h&granularity=1h" | jq '.data[-3:]'
node --env-file-if-exists=.env pay.mjs "$X402/prices/batch" "{\"assets\": [\"native\", \"$USDC\"]}" | jq '[.prices[] | {asset, price_usd}]'
```

## Basics

|                      |                                                                   |
| -------------------- | ----------------------------------------------------------------- |
| Base URL             | `https://prices-api.sorobanscan.com/v1`                           |
| Auth header          | `x-api-key: <key>`. `Authorization: Bearer` is rejected with 403. |
| Spec (no key needed) | `https://prices-api.sorobanscan.com/api-docs-json` (OpenAPI 3.1)  |
| Human docs           | https://sorobanscan.com/api/docs/prices                           |

The spec describes every parameter and field in detail. Fetch it whenever
something is not covered here.

**Asset identifiers** (path parameter `{id}`):

- `native` for XLM.
- `CODE:ISSUER` for a classic asset, e.g.
  `USDC:GA5ZSEJYB37JRC5AVCIA5MOP4RHTM335X2KGX3IHOJAPP5RE34K4KZVN`. The code is
  case-sensitive: `yXLM` is not `YXLM`.
- A `C…` contract address for a Soroban token.

Do not pass the Stellar Asset Contract (SAC) address of a classic asset; it
usually returns 404. Use `CODE:ISSUER` for classic assets and `native` for XLM.
If you only know a code, find the issuer with `GET /v1/assets?search=CODE`.

## Endpoints

| Method and path                  | What it returns                                                                                  | Key params                                                  |
| -------------------------------- | ------------------------------------------------------------------------------------------------ | ----------------------------------------------------------- |
| `GET /v1/assets/{id}/price`      | Current price, 24h VWAP, change, volume, per-venue `sources`                                     | `min_volume_usd`                                            |
| `POST /v1/prices/batch`          | Current prices for 1–100 assets (`prices`), plus `not_found`                                     | body `{"assets": [...]}`                                    |
| `GET /v1/assets`                 | Paginated asset list with prices                                                                 | `type`, `search`, `sort`, `order`, `limit`, `cursor`        |
| `GET /v1/assets/{id}`            | Metadata: `asset_kind` (`native`/`credit`/`contract`), `code`, `issuer`, `contract`, `is_active` | —                                                           |
| `GET /v1/assets/{id}/ohlcv`      | Candles in ascending time order                                                                  | `timeframe`, `granularity`, `start`, `end`, `base_currency` |
| `GET /v1/oracles/{id}`           | Latest reading per oracle (Reflector); empty `oracles` if none covers the asset                  | —                                                           |
| `GET /v1/backfill/status`        | How far back the price history reaches: `earliest_data_available` (network-wide, not per asset)  | —                                                           |
| `GET /health` (no `/v1`, no key) | Liveness                                                                                         | —                                                           |

The list endpoint names the metadata fields differently: `asset_type`,
`asset_code`, `issuer_address`, `contract_address`.

Parameter values for `GET /v1/assets`:

- `type`: `classic`, `soroban` or `all` (default).
- `search`: case-sensitive prefix of a classic asset's code. It never matches
  Soroban tokens.
- `sort`: `price`, `volume_24h` (default), `change_24h` or `code`.
- `order`: `asc` or `desc` (default).
- `limit`: 1–200, default 50.

Parameter values for `GET /v1/assets/{id}/ohlcv`:

- `timeframe`: `1h`, `24h` (default), `7d`, `30d`, `1y` or `all`.
- `granularity`: `1m`, `15m`, `1h`, `4h`, `1d`, `1w` or `1M`. It is
  case-sensitive: `1m` is one minute, `1M` is one month. If you omit it, the API
  always picks one that fits the window.
- `start` replaces the start of `timeframe`. `end` alone shifts the `timeframe`
  window to end there. Both take `YYYY-MM-DD` (00:00 UTC), ISO 8601, or a Unix
  epoch in seconds (milliseconds if 13+ digits). Both ends are inclusive.
- With an explicit `granularity`, a window of more than 5000 candles returns
  400 `invalid_query`. Use a coarser granularity or a narrower window.
- `base_currency`: `USD` (default) or `XLM`. They are different series. `USD`
  converts every trade to USD. `XLM` returns only the asset's trades against
  XLM, not the USD series converted to XLM.

## Runbook

The first lines resolve the key the same way as the check above. Shell state
does not carry over between tool calls, so repeat them in every call. The curl
options send the `stellar-prices-skill/1` user agent and make an HTTP error
visible (`curl: (22) … 403`) instead of letting `jq` print nulls.

```bash
API=https://prices-api.sorobanscan.com/v1
KEY=${STELLAR_PRICES_API_KEY:-$(sed -n 's/^\(export \)*STELLAR_PRICES_API_KEY=//p' .env 2>/dev/null | head -1 | tr -d "\"'\r")}
H=(-sS --fail-with-body -H "x-api-key: $KEY" -A "stellar-prices-skill/1")
USDC=USDC:GA5ZSEJYB37JRC5AVCIA5MOP4RHTM335X2KGX3IHOJAPP5RE34K4KZVN

# Current XLM price
curl "${H[@]}" "$API/assets/native/price" | jq '{price_usd, change_24h_pct, as_of, price_status}'

# One classic asset
curl "${H[@]}" "$API/assets/$USDC/price"

# Find an asset's identifier from its code (case-sensitive prefix)
curl "${H[@]}" "$API/assets?search=AQUA&limit=5" | jq '.data[] | {asset_code, issuer_address, price_usd, volume_24h_usd}'

# Top 10 Soroban tokens by 24h volume
curl "${H[@]}" "$API/assets?type=soroban&sort=volume_24h&limit=10"

# Hourly USD candles for the last 7 days
curl "${H[@]}" "$API/assets/native/ohlcv?timeframe=7d&granularity=1h" | jq '.data[-3:]'

# Daily candles for a date range, from the asset's trades against XLM
curl "${H[@]}" "$API/assets/$USDC/ohlcv?start=2026-01-01&end=2026-03-31&granularity=1d&base_currency=XLM"

# Several prices in one request (max 100)
curl "${H[@]}" -X POST "$API/prices/batch" -H "content-type: application/json" \
  -d "{\"assets\": [\"native\", \"$USDC\"]}" | jq '{prices: [.prices[] | {asset, price_usd}], not_found}'

# Oracle readings only; fetch /price to compare with the traded price
curl "${H[@]}" "$API/oracles/native"
```

**Paginating `/v1/assets`.** Only this endpoint pages. Keep passing the returned
`cursor`, with the same `sort` and `order`, while `has_more` is true. The loop
below works in both bash and zsh:

```bash
cursor=""
while :; do
  args=(--data-urlencode limit=200)
  [ -n "$cursor" ] && args+=(--data-urlencode "cursor=$cursor")
  page=$(curl "${H[@]}" -G "$API/assets" "${args[@]}") || break
  echo "$page" | jq -c '.data[]'
  [ "$(echo "$page" | jq -r .has_more)" = true ] || break
  cursor=$(echo "$page" | jq -r .cursor)
  sleep 1   # 1 request/second per key
done
```

## Reading the response

- **Prices, volumes and percentages are decimal strings**, e.g.
  `"price_usd": "0.2209"`. Parse them with a decimal type. Some assets trade
  below 1e-7, where a float loses digits.
- **Counts are integers.** Candle price fields can be `null`. That happens when
  the bucket had no price-forming trade, or when the USD conversion has not yet
  caught up with the newest buckets.
- **`price_usd` is the latest traded close.** `vwap_24h` is the 24h VWAP across
  venues. `price_xlm` is `price_usd` divided by the XLM close.
- **`"0"` is a sentinel, not a zero price. It means different things in
  different fields:**
  - `price_usd: "0"` means there is no price; `price_status` is then
    `unpriced`.
  - `vwap_24h: "0"` means no venue qualified. This is always the case for
    USDC.
  - `change_24h_pct: "0"` can mean there is no baseline.

  In a batch, `not_found` lists every asset with no current price: an
  unknown identifier, or a tracked asset not priced yet. Check the identifier
  with `?search=` before assuming it is wrong.

- **Judge freshness by `as_of`, not `updated_at`.** `updated_at` is refreshed
  every minute whether or not the price moved. `as_of` is the trading minute
  the price was read from. For USDC it is the oracle reading's time.
- **`price_status`** is one of:
  - `priced`: the newest price available.
  - `carried`: a real price, but a newer trade has not been priced yet.
  - `unpriced`: no price.
  - `""`: transient, only while a schema change to the price snapshot is
    being rolled out. `price_usd` is still a real price, but `as_of` is `""`
    too, so the price's age is unknown. Use the price and say its age is
    unknown; do not refetch to get the age.

  "No price" means `price_status: unpriced`. An empty `as_of` on its own does
  not mean no price.

  USD values are recomputed hourly, so `carried` for up to about an hour is
  normal for an active asset. Do not treat it as an error or reject it with a
  tight freshness threshold.

- **`method`** is one of:
  - `traded`: from the asset's own trades.
  - `oracle`: a rate, currently used only for USDC.
  - `""`: there is no price.
- **`volume_24h_usd`** counts every trade the asset was in, as base or quote,
  unfiltered. `sources[*].volume_24h` counts only base-side trades on venues
  that passed the filters, so the sources sum to less.

## Errors and limits

| Status      | Body                                                                          | What to do                                                                                                                                                                         |
| ----------- | ----------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 400         | `{"code": "invalid_id" \| "invalid_query" \| "invalid_body", "message": ...}` | `message` names the bad parameter. Fix it; do not retry as-is.                                                                                                                     |
| 403         | `{"message": "Forbidden"}`                                                    | Missing, wrong or disabled key. Check the key is set and sent as `x-api-key`. Do not suggest Regenerate. No 401 in production.                                                     |
| 402         | Terms in the `PAYMENT-REQUIRED` header                                        | Only on `/x402/v1`: the request's price. An x402 client pays it and retries. One that carries a `PAYMENT-RESPONSE` may still settle; without one it was refused: read its `error`. |
| 404         | `{"code": "not_found", "message": ...}`                                       | Unknown asset, one not priced yet, or a wrong path (`"no such route"`). Try `?search=`.                                                                                            |
| 429         | `{"message": "Too Many Requests"}`                                            | Over 1 request/second. There is no `Retry-After` header: wait at least 1 s and retry.                                                                                              |
| 429         | `{"message": "Limit Exceeded"}`                                               | Monthly quota spent. Retrying does not help; it resets on the 1st at 00:00 UTC.                                                                                                    |
| 500/502/504 | `{"code": "db_error", ...}`, or a gateway `{"message": ...}`                  | Retry with exponential backoff. On `/x402/v1`, a `502` or `504` after the payment was sent may still settle: check the payer's last transaction before paying again.               |
| 503         | `{"code": "quote_unavailable", ...}` (ohlcv only)                             | The reference asset for that `base_currency` is not tracked. Do not retry: try the other `base_currency` or tell the user.                                                         |

Each key allows 100,000 requests per month and 1 request per second. The
monthly quota resets on the 1st at 00:00 UTC. If a project needs more, the user
can get in touch with Rumble Fish at https://www.rumblefish.dev/contact/.

Keep request volume down:

- Use the batch endpoint instead of looping over `/price`.
- Cache on your side. Prices refresh once a minute, so polling faster gains
  nothing. At the API, `/price` is cached for 10 s and the other GET routes for
  60 s; batch is not cached.
