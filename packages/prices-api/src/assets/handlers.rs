//! Axum handlers for the `/v1/assets` resource.

use axum::Json;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use crate::assets::dto::{
    AssetDetail, AssetListItem, AssetListResponse, OhlcvResponse, PriceResponse,
};
use crate::assets::queries_ch::{
    self, BaseCurrency, Granularity, ListArgs, OhlcvArgs, Order, SortCol, Timeframe, TypeFilter,
};
use crate::common::errors::ErrorEnvelope;
use crate::common::extract::{ValidatedPath, ValidatedQuery};
use crate::common::{cache_control, cursor, errors};
use crate::identity::AssetIdentifier;
use crate::state::AppState;

/// Cap on candles returned per OHLCV request (bounds response size).
const OHLCV_MAX_POINTS: u64 = 5000;

/// Default / maximum page size for `GET /assets` (overview §4.1).
const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 200;

/// Query parameters for `GET /assets/{id}/price` (task 0118).
#[derive(Debug, Deserialize)]
pub struct PriceParams {
    pub min_volume_usd: Option<f64>,
}

/// Validate `?min_volume_usd=` (task 0118, coordinated with 0119's "every
/// invalid input is a 400 in the standard envelope"). serde already rejects
/// non-numeric text, but `f64::from_str` accepts `NaN`/`inf`, so finiteness is
/// checked here, along with the sign and a sanity ceiling. Returns the 400 to
/// send when the value is invalid, `None` when it is fine.
fn min_volume_error(v: Option<f64>) -> Option<Response> {
    match v {
        Some(x)
            if !(x.is_finite() && (0.0..=crate::assets::dto::MAX_MIN_VOLUME_USD).contains(&x)) =>
        {
            Some(errors::bad_request(
                errors::INVALID_QUERY,
                "min_volume_usd must be a finite number in 0..=1e15",
            ))
        }
        _ => None,
    }
}

/// `GET /assets/{asset_identifier}/price` — current price for one asset.
///
/// Parsing/validation runs before any DB call, so a malformed identifier 400s
/// without touching ClickHouse. `price_xlm`, `change_24h_pct` and `sources` are
/// materialized producer-side by `mv_current_prices` (task 0072) and pass
/// straight through, so this stays a point lookup.
///
/// `?min_volume_usd=` (task 0118) re-weights `vwap_24h` from the row's own
/// `sources` JSON in the handler — no extra ClickHouse round-trip, so the p95
/// SLO that motivated the producer-side design is untouched. An explicit value
/// always filters strictly at exactly that value: the MV's $100 default is
/// applied *conditionally*, so on an all-dust asset a below-$100 venue is
/// still in the JSON and a caller asking for 100 must not be handed it back.
/// Omit the param on the common path — it is part of the API Gateway cache
/// key (§6), and the cached entry is shared only when the param is absent.
#[utoipa::path(
    get,
    path = "/assets/{asset_identifier}/price",
    tag = "prices",
    summary = "`GET /assets/{asset_identifier}/price` — current price for one asset.",
    description = "The current price snapshot for one asset: the latest USD close, the same price in XLM, \
     the\n24-hour volume-weighted average, volume, change and a per-venue breakdown, all \
     computed\nover the trailing 24-hour window. `updated_at` is the time of the snapshot. \
     Identifier\nvalidation runs before any database access, so a malformed identifier is a 400 \
     and\nnever reaches storage.\n\n`min_volume_usd` re-weights `vwap_24h` from the response's \
     own `sources` and drops the\nvenues at or below the threshold; it never changes `price_usd` \
     or `volume_24h_usd`. The\nparameter is part of the cache key, so requests that omit it share \
     one cached response.",
    params(
        ("asset_identifier" = String, Path,
         description = "`native`, `CODE:ISSUER` (a classic asset's code and its issuer's `G…` public key) or \
          the `C…` address of a Soroban contract. The code is case-sensitive (`yXLM` is not `YXLM`). A classic \
          asset's Stellar Asset Contract address, XLM's included, is accepted as an alias, and the \
          answer names the asset by `CODE:ISSUER` (or `native`)"),
        ("min_volume_usd" = Option<f64>, Query, minimum = 0,
         description = "Drop every venue whose trailing 24-hour USD volume is at or below this value, then \
          recompute `vwap_24h` over the venues that remain. Applied exactly as given: it can \
          leave `sources` empty and `vwap_24h` at `\"0\"`. The default threshold (100 USD) is \
          conditional — it keeps a low-volume venue when no venue on the asset clears it — so an \
          explicit `100` can still remove venues the default kept. `price_usd` and \
          `volume_24h_usd` are unaffected. Between 0 and 1e15. Omit it unless needed: the \
          parameter is part of the cache key."),
    ),
    responses(
        (status = 200, description = "Current price", body = PriceResponse),
        (status = 400, description = "Invalid asset identifier or query parameter (`invalid_id`, `invalid_query`)", body = ErrorEnvelope),
        (status = 401, description = "Missing or invalid `x-api-key` (`unauthorized`), from the service's own key check. Not on the production host: there the gateway rejects the request first, with `403`", body = ErrorEnvelope),
        (status = 403, description = "Rejected at the API gateway: `x-api-key` missing, unknown, or not enabled for this API. The body is the gateway's `{\"message\": \"Forbidden\"}`, not an `ErrorEnvelope`", body = crate::common::errors::GatewayMessage),
        (status = 404, description = "No current price for the asset: unknown, or not priced yet (`not_found`)", body = ErrorEnvelope),
        (status = 429, description = "Per-key rate limit or monthly quota exceeded. The body is the gateway's `{\"message\": …}`, with no `Retry-After`", body = crate::common::errors::GatewayMessage),
        (status = 500, description = "Database or upstream failure (`db_error`)", body = ErrorEnvelope),
    )
)]
pub async fn get_price(
    State(state): State<AppState>,
    ValidatedPath(raw): ValidatedPath<String>,
    ValidatedQuery(q): ValidatedQuery<PriceParams>,
) -> Response {
    let id = match AssetIdentifier::parse(&raw) {
        Ok(id) => id,
        Err(e) => return errors::bad_request(errors::INVALID_ID, e.to_string()),
    };
    if let Some(resp) = min_volume_error(q.min_volume_usd) {
        return resp;
    }
    let id = match queries_ch::resolve_sac_alias(state.ch(), id).await {
        Ok(id) => id,
        Err(e) => return errors::db_error(&e, "asset lookup"),
    };

    match queries_ch::current_price(state.ch(), &id).await {
        Ok(Some(row)) => {
            let mut body = PriceResponse::from_row(id.to_canonical(), row);
            if let Some(t) = q.min_volume_usd {
                crate::assets::dto::apply_min_volume(&mut body.sources, &mut body.vwap_24h, t);
            }
            let unpriced = body.price_status == "unpriced";
            let mut resp = Json(body).into_response();
            cache_control::attach(&mut resp, cache_control::SHORT);
            // For the paid twin only (task 0356); never sent.
            if unpriced {
                resp.extensions_mut()
                    .insert(crate::x402::Nothing(errors::UNPRICED));
            }
            resp
        }
        Ok(None) => errors::not_found("no current price for the asset"),
        Err(e) => errors::db_error(&e, "price lookup"),
    }
}

/// `GET /assets/{asset_identifier}` — single-asset metadata.
#[utoipa::path(
    get,
    path = "/assets/{asset_identifier}",
    tag = "assets",
    summary = "`GET /assets/{asset_identifier}` — single-asset metadata.",
    description = "Metadata for one asset, looked up by its natural identifier. Fields that do not apply \
     to\nthe asset's kind are empty strings: `code` and `issuer` for a Soroban contract, \
     `contract`\nfor a classic asset.",
    params(
        ("asset_identifier" = String, Path,
         description = "`native`, `CODE:ISSUER` (a classic asset's code and its issuer's `G…` public key) or \
          the `C…` address of a Soroban contract. The code is case-sensitive (`yXLM` is not `YXLM`). A classic \
          asset's Stellar Asset Contract address, XLM's included, is accepted as an alias, and the \
          answer names the asset by `CODE:ISSUER` (or `native`)")
    ),
    responses(
        (status = 200, description = "Asset detail", body = AssetDetail),
        (status = 400, description = "Invalid asset identifier (`invalid_id`)", body = ErrorEnvelope),
        (status = 401, description = "Missing or invalid `x-api-key` (`unauthorized`), from the service's own key check. Not on the production host: there the gateway rejects the request first, with `403`", body = ErrorEnvelope),
        (status = 403, description = "Rejected at the API gateway: `x-api-key` missing, unknown, or not enabled for this API. The body is the gateway's `{\"message\": \"Forbidden\"}`, not an `ErrorEnvelope`", body = crate::common::errors::GatewayMessage),
        (status = 404, description = "Unknown asset (`not_found`)", body = ErrorEnvelope),
        (status = 429, description = "Per-key rate limit or monthly quota exceeded. The body is the gateway's `{\"message\": …}`, with no `Retry-After`", body = crate::common::errors::GatewayMessage),
        (status = 500, description = "Database or upstream failure (`db_error`)", body = ErrorEnvelope),
    )
)]
pub async fn get_asset(
    State(state): State<AppState>,
    ValidatedPath(raw): ValidatedPath<String>,
) -> Response {
    let id = match AssetIdentifier::parse(&raw) {
        Ok(id) => id,
        Err(e) => return errors::bad_request(errors::INVALID_ID, e.to_string()),
    };
    let id = match queries_ch::resolve_sac_alias(state.ch(), id).await {
        Ok(id) => id,
        Err(e) => return errors::db_error(&e, "asset lookup"),
    };

    match queries_ch::asset_detail(state.ch(), &id).await {
        Ok(Some(row)) => {
            let asset_kind = if !row.contract_address.is_empty() {
                "contract"
            } else if row.asset_code == "XLM" && row.issuer_address.is_empty() {
                "native"
            } else {
                "credit"
            };
            let body = AssetDetail {
                asset: id.to_canonical(),
                asset_kind: asset_kind.to_string(),
                code: row.asset_code,
                issuer: row.issuer_address,
                contract: row.contract_address,
                home_domain: row.home_domain,
                is_active: row.is_active != 0,
            };
            let mut resp = Json(body).into_response();
            cache_control::attach(&mut resp, cache_control::MEDIUM);
            resp
        }
        Ok(None) => errors::not_found("unknown asset"),
        Err(e) => errors::db_error(&e, "asset lookup"),
    }
}

/// Cap on the `?search` prefix — the shared "compared against `asset_code`"
/// rule (see its definition for why length-only).
const MAX_SEARCH_LEN: usize = cursor::MAX_STRING_PAYLOAD_LEN;

/// Query parameters for `GET /assets`. Enum params deserialize straight into
/// their typed forms — an unknown token fails serde and surfaces as a 400
/// through `ValidatedQuery`; unknown query *keys* are deliberately ignored
/// (forward-compatible, matches API Gateway cache-key behavior).
#[derive(Debug, Deserialize)]
pub struct ListParams {
    #[serde(rename = "type")]
    pub asset_type: Option<TypeFilter>,
    pub search: Option<String>,
    pub sort: Option<SortCol>,
    pub order: Option<Order>,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
    pub min_volume_usd: Option<f64>,
}

/// `GET /assets` — paginated, sortable, filterable list of tracked assets.
#[utoipa::path(
    get,
    path = "/assets",
    tag = "assets",
    summary = "`GET /assets` — paginated, sortable, filterable list of tracked assets.",
    description = "The tracked assets with their current-price snapshot, one page at a time. Sorted by\n`sort` \
     and `order`, filtered by `type` and `search`, and paginated with an opaque keyset\ncursor: \
     pass the previous page's `cursor` while `has_more` is `true`, with the same\n`sort` and \
     `order`. Unknown query parameters are ignored.",
    params(
        ("type" = Option<TypeFilter>, Query, description = "Which assets to list: `classic` (classic assets, including the native asset), `soroban` \
          (Soroban contracts) or `all` (default)"),
        ("search" = Option<String>, Query,
         description = "Case-sensitive prefix match on a classic asset's code, 1 to 64 bytes; an empty value is \
          treated as absent. Soroban tokens are never matched, even when `asset_code` shows their \
          symbol; list them with `type=soroban`",
         min_length = 1, max_length = 64),
        ("sort" = Option<SortCol>, Query,
         description = "Sort column (default `volume_24h`): `price`, `volume_24h`, `change_24h` or `code`. \
          `code` orders classic assets by their code, byte by byte; Soroban tokens sort as an empty \
          code, so they come first with `order=asc`, in no defined order among themselves"),
        ("order" = Option<Order>, Query, description = "Sort direction (default `desc`)"),
        ("cursor" = Option<String>, Query, description = "Opaque cursor from the previous page's `cursor` field; use it with the same `sort` and \
          `order`"),
        ("limit" = Option<u32>, Query, description = "Page size, 1 to 200 (default 50)",
         minimum = 1, maximum = 200),
        ("min_volume_usd" = Option<f64>, Query, minimum = 0,
         description = "Same as on `GET /assets/{asset_identifier}/price`: drop the venues at or below this \
          trailing 24-hour USD volume and recompute each row's `vwap_24h` and `sources`. Applied \
          exactly as given; between 0 and 1e15. Does not affect `price_usd`, `volume_24h_usd` or \
          the sort order, which are computed before the filter."),
    ),
    responses(
        (status = 200, description = "Asset list page", body = AssetListResponse),
        (status = 400, description = "Invalid query parameter or cursor (`invalid_query`)", body = ErrorEnvelope),
        (status = 401, description = "Missing or invalid `x-api-key` (`unauthorized`), from the service's own key check. Not on the production host: there the gateway rejects the request first, with `403`", body = ErrorEnvelope),
        (status = 403, description = "Rejected at the API gateway: `x-api-key` missing, unknown, or not enabled for this API. The body is the gateway's `{\"message\": \"Forbidden\"}`, not an `ErrorEnvelope`", body = crate::common::errors::GatewayMessage),
        (status = 429, description = "Per-key rate limit or monthly quota exceeded. The body is the gateway's `{\"message\": …}`, with no `Retry-After`", body = crate::common::errors::GatewayMessage),
        (status = 500, description = "Database or upstream failure (`db_error`)", body = ErrorEnvelope),
    )
)]
pub async fn get_assets(
    State(state): State<AppState>,
    ValidatedQuery(p): ValidatedQuery<ListParams>,
) -> Response {
    let sort = p.sort.unwrap_or(SortCol::Volume24h);
    let order = p.order.unwrap_or(Order::Desc);
    let type_filter = p.asset_type.unwrap_or(TypeFilter::All);
    let limit = p.limit.unwrap_or(DEFAULT_LIMIT);
    if limit == 0 || limit > MAX_LIMIT {
        return errors::bad_request(errors::INVALID_QUERY, "limit must be 1..=200");
    }
    // `valid_for` type-checks the payload against the active sort — a numeric
    // sort binds `v` into `toFloat64(?)`, where a corrupt value would make
    // ClickHouse throw (500) instead of this 400.
    let cursor = match p.cursor.as_deref() {
        Some(tok) => match cursor::decode(tok) {
            Some(c) if c.valid_for(sort.is_numeric()) => Some(c),
            _ => return errors::bad_request(errors::INVALID_QUERY, "invalid cursor"),
        },
        None => None,
    };
    // Empty search is treated as absent. Length-only cap, no charset: stored
    // codes include lossy-decoded on-chain bytes, so a charset rule would make
    // listed assets unsearchable (PR #217 review; same rule as the cursor).
    let search = p.search.filter(|s| !s.is_empty());
    if let Some(s) = &search
        && s.len() > MAX_SEARCH_LEN
    {
        return errors::bad_request(
            errors::INVALID_QUERY,
            format!("search must be at most {MAX_SEARCH_LEN} bytes"),
        );
    }
    if let Some(resp) = min_volume_error(p.min_volume_usd) {
        return resp;
    }
    let min_volume = p.min_volume_usd;

    let args = ListArgs {
        sort,
        order,
        type_filter,
        search,
        cursor,
        fetch_limit: limit as u64 + 1,
    };
    let mut rows = match queries_ch::list_assets(state.ch(), args).await {
        Ok(rows) => rows,
        Err(e) => return errors::db_error(&e, "asset list"),
    };

    let has_more = rows.len() as u64 > limit as u64;
    if has_more {
        rows.truncate(limit as usize);
    }
    let next_cursor = if has_more {
        rows.last().map(|r| cursor::encode(&r.sort_key, r.asset_id))
    } else {
        None
    };

    let data = rows
        .into_iter()
        .map(|r| {
            let mut sources = crate::assets::dto::parse_sources(&r.sources);
            let mut vwap_24h = r.vwap_24h;
            if let Some(t) = min_volume {
                // 0118 override — reweights vwap_24h/sources only; the sort
                // ran in ClickHouse on columns the threshold never touches.
                crate::assets::dto::apply_min_volume(&mut sources, &mut vwap_24h, t);
            }
            AssetListItem {
                asset_type: if r.contract_address.is_empty() {
                    "classic".to_string()
                } else {
                    "soroban".to_string()
                },
                asset_code: r.asset_code,
                issuer_address: r.issuer_address,
                contract_address: r.contract_address,
                home_domain: r.home_domain,
                price_usd: r.price_usd,
                change_24h_pct: r.change_24h_pct,
                change_7d_pct: r.change_7d_pct,
                volume_24h_usd: r.volume_24h_usd,
                vwap_24h,
                sources,
                updated_at: r.updated_at,
                method: r.method,
                as_of: r.as_of,
                price_status: r.price_status,
                price_basis: r.price_basis,
            }
        })
        .collect();

    let mut resp = Json(AssetListResponse {
        data,
        cursor: next_cursor,
        has_more,
    })
    .into_response();
    cache_control::attach(&mut resp, cache_control::MEDIUM);
    resp
}

/// Query parameters for `GET /assets/{id}/ohlcv`. Enum params deserialize
/// straight into their typed forms (see [`ListParams`] for the policy).
#[derive(Debug, Deserialize)]
pub struct OhlcvParams {
    pub timeframe: Option<Timeframe>,
    pub granularity: Option<Granularity>,
    pub start: Option<String>,
    pub end: Option<String>,
    pub base_currency: Option<BaseCurrency>,
}

/// The USD references for `/ohlcv`. A lookup ERROR fails: that is the
/// database misbehaving, not an absent asset.
///
/// USDC must be tracked (see `UsdRefs::usdc`). XLM and USDT are optional: an
/// untracked reference cannot be any candle's quote leg. A missing USDT only
/// loses the `traded` label. A missing XLM also drops XLM from the markets that
/// set USD prices, so the caller does not cache that result.
async fn resolve_usd_refs(
    state: &AppState,
) -> Result<queries_ch::UsdRefs, clickhouse::error::Error> {
    let (usdc_id, xlm_id, usdt_id) = (
        usdc_identifier(),
        AssetIdentifier::Native,
        usdt_identifier(),
    );
    let (usdc, xlm, usdt) = tokio::join!(
        queries_ch::resolve_asset_id(state.ch(), &usdc_id),
        queries_ch::resolve_asset_id(state.ch(), &xlm_id),
        queries_ch::resolve_asset_id(state.ch(), &usdt_id),
    );
    let xlm = xlm?;
    if xlm.is_none() {
        tracing::error!("ohlcv: XLM is untracked; USD prices come from USDC markets only");
    }
    let usdt = usdt?;
    if usdt.is_none() {
        tracing::warn!("ohlcv: USDT is untracked; its rows go unlabelled");
    }
    match usdc? {
        Some(usdc) => Ok(queries_ch::UsdRefs { usdc, xlm, usdt }),
        None => Err(clickhouse::error::Error::Custom(
            "canonical USDC is not tracked".to_string(),
        )),
    }
}

/// `GET /assets/{asset_identifier}/ohlcv` — candlestick history.
///
/// `base_currency` **denominates** the series; it does not select a quote leg
/// (ADR 0011). `USD` expresses every candle in USD whatever it traded against,
/// so an asset with no USDC market still returns its history — `close` is exact
/// and O/H/L/`vwap` are derived by scaling, flagged per candle. `XLM` still
/// filters to the native quote and returns candles as stored.
///
/// Price fields are **absent, not dropped**, on a bucket with no USD value.
/// Candles merge across sources — and, in USD mode, across quote legs — per
/// bucket; in USD mode the USDC/XLM legs set the prices and both means when one
/// formed a price.
/// `backfill_note` appears only for `timeframe=all` while the backfill is still
/// running.
#[utoipa::path(
    get,
    path = "/assets/{asset_identifier}/ohlcv",
    tag = "prices",
    summary = "`GET /assets/{asset_identifier}/ohlcv` — candlestick history.",
    description = "Candlestick history for one asset. `base_currency` sets the currency the candles \
     are\nexpressed in, not which market they come from. With `USD` (the default) every candle \
     is\nconverted to USD whatever it traded against, so an asset with no USD market still has \
     a\nhistory: `close` is exact, while `open`, `high`, `low` and `vwap` are scaled from \
     the\nquote-asset values with one rate per bucket and flagged with `derived`. With `XLM` \
     only\ntrades against the native asset are returned, as stored.\n\nA bucket that traded but \
     has no USD value yet is returned with its price fields `null`\nrather than omitted, so a \
     chart keeps its time axis. Trades from every venue — and, in\nUSD mode, against every quote \
     asset — are merged per bucket, in ascending time order,\nand all of them count toward the \
     volumes and trade counts. In USD mode `open`, `high`,\n`low`, `close`, `method`, `vwap` \
     and `pf_vwap` come only from markets quoted in USDC or\nXLM when one of them formed a \
     price in the bucket, and from every market otherwise. If\nsuch a market has no USD value \
     yet, those fields are `null`. Before 2021-02-01, candles\nquoted in XLM or in a \
     dollar token are converted with an imported, measured\nXLM/USD rate (`method` is \
     `external`); a dollar token is converted through its own XLM\nmarket and stays unpriced \
     without one.\n\nFor native XLM itself (`GET /assets/native/ohlcv`) before 2021-02-01, a bucket \
     covered by\nthe imported hourly XLM/USD rate is built from that rate instead: `method` is \
     `external`,\n`derived` is `true` and `source` is `third-party`. `open` and `close` are the \
     bucket's\nfirst and last hourly rate, and `high` and `low` are the extremes of the hourly \
     averages,\nnot of individual trades. The volumes and trade count are those of XLM traded \
     against\ndollar tokens (USD, USDT and USDC of any issuer, except four that lost their \
     peg) in\nevery hour of the bucket; an hour without a rate of its own is valued in USD at \
     the\nnewest rate of the previous 24 hours. From 2021-02-01 the volumes are those of \
     XLM's own\nmarkets against canonical USDC and USDT only. At\n`15m` and `1m` a bucket appears only where XLM traded, and takes the rate of its \
     hour. A\nbucket the rate does not cover is built as above.\n\n\
     The window is `timeframe`, ending \
     now, or `start`/`end`. A candle is returned when its bucket's start time falls inside \
     the\nwindow, both ends included: `start=2026-08-14&end=2026-08-19` at `1d` returns six \
     candles,\n08-14 through 08-19. A `start` inside a bucket leaves that bucket out; an `end` \
     inside a\nbucket keeps it. The newest candle can be the current bucket, still open. A candle \
     can also change\nafter its bucket ends: sizes above `1m` are rebuilt from the size below on \
     a schedule\n(`15m` every minute up to `1w` and `1M` once a day), and an hourly pass rewrites \
     them up to\n7 days back. A window that would exceed 5000\ncandles \
     at the chosen granularity is rejected with a 400. `backfill_note` is present only\nfor `timeframe=all` while the \
     historical backfill is still running.",
    params(
        ("asset_identifier" = String, Path, description = "`native`, `CODE:ISSUER` (a classic asset's code and its issuer's `G…` public key) or \
          the `C…` address of a Soroban contract. The code is case-sensitive (`yXLM` is not `YXLM`). A classic \
          asset's Stellar Asset Contract address, XLM's included, is accepted as an alias, and the \
          answer names the asset by `CODE:ISSUER` (or `native`)"),
        ("timeframe" = Option<Timeframe>, Query,
         description = "Window ending now: `1h`, `24h` (default), `7d`, `30d`, `1y` or `all` (from Stellar \
          genesis). `start` overrides its start"),
        ("granularity" = Option<Granularity>, Query,
         description = "Bucket size: `1m`, `15m`, `1h`, `4h`, `1d`, `1w` or `1M` (case-sensitive: `1m` is one \
          minute, `1M` one month). Default: the timeframe's own — `1h`→`1m`, `24h`→`15m`, \
          `7d`→`1h`, `30d`→`4h`, `1y`→`1d`; when `start` or `end` is given, and for `timeframe=all`, the \
          finest size that keeps the window within 5000 candles"),
        ("start" = Option<String>, Query,
         description = "Window start, inclusive (a bucket counts when its start time is at or after it): `YYYY-MM-DD`, an ISO 8601 date-time (a time without an offset \
          is UTC), or a Unix epoch in seconds (milliseconds when 13 or more digits). Overrides \
          the start of `timeframe`"),
        ("end" = Option<String>, Query,
         description = "Window end, inclusive (a bucket counts when its start time is at or before it), in the same forms (default: now). With `end` alone, the \
          `timeframe` window ends there"),
        ("base_currency" = Option<BaseCurrency>, Query,
         description = "`USD` (default) or `XLM`; all-lowercase `usd`/`xlm` are accepted as aliases"),
    ),
    responses(
        (status = 200, description = "Candlestick series", body = OhlcvResponse),
        (status = 400, description = "Invalid identifier or parameter, or a window over 5000 candles (`invalid_id`, \
          `invalid_query`)", body = ErrorEnvelope),
        (status = 401, description = "Missing or invalid `x-api-key` (`unauthorized`), from the service's own key check. Not on the production host: there the gateway rejects the request first, with `403`", body = ErrorEnvelope),
        (status = 403, description = "Rejected at the API gateway: `x-api-key` missing, unknown, or not enabled for this API. The body is the gateway's `{\"message\": \"Forbidden\"}`, not an `ErrorEnvelope`", body = crate::common::errors::GatewayMessage),
        (status = 404, description = "Unknown asset (`not_found`)", body = ErrorEnvelope),
        (status = 429, description = "Per-key rate limit or monthly quota exceeded. The body is the gateway's `{\"message\": …}`, with no `Retry-After`", body = crate::common::errors::GatewayMessage),
        (status = 500, description = "Database or upstream failure (`db_error`)", body = ErrorEnvelope),
        (status = 503, description = "A reference asset the conversion needs is not tracked — USDC for `USD`, the native \
          asset for `XLM` (`quote_unavailable`)", body = ErrorEnvelope),
    )
)]
pub async fn get_ohlcv(
    State(state): State<AppState>,
    ValidatedPath(raw): ValidatedPath<String>,
    ValidatedQuery(p): ValidatedQuery<OhlcvParams>,
) -> Response {
    let id = match AssetIdentifier::parse(&raw) {
        Ok(id) => id,
        Err(e) => return errors::bad_request(errors::INVALID_ID, e.to_string()),
    };
    let timeframe = p.timeframe.unwrap_or(Timeframe::H24);
    let base_currency = p.base_currency.unwrap_or(BaseCurrency::Usd);

    // Window rule (task 0119): parse ?start/?end to epochs, then bound-check the
    // whole window BEFORE the DB is touched. Explicit rejection replaces the old
    // silent truncation at OHLCV_MAX_POINTS, which looked like missing data.
    // Granularity is resolved AFTER the window (see below): when omitted, it
    // derives from what the caller actually asked for.
    let start = match p.start.as_deref() {
        Some(s) => match parse_time(s) {
            Some(t) => Some(t),
            None => {
                return errors::bad_request(
                    errors::INVALID_QUERY,
                    "invalid start (expected ISO-8601 or epoch)",
                );
            }
        },
        None => None,
    };
    let end = match p.end.as_deref() {
        Some(e) => match parse_time(e) {
            Some(t) => Some(t),
            None => {
                return errors::bad_request(
                    errors::INVALID_QUERY,
                    "invalid end (expected ISO-8601 or epoch)",
                );
            }
        },
        None => None,
    };
    let now = chrono::Utc::now().timestamp();
    let eff_end = end.unwrap_or(now);
    // The timeframe window anchors to eff_end (not now), so `?end=…&timeframe=7d`
    // means "the 7d window ending there". `all` starts at Stellar genesis. The
    // derived branch is clamped to epoch 0: it is the one bound `parse_time`'s
    // range check never saw, and a negative value would reach `toDateTime(?)`
    // (ClickHouse DateTime is unsigned — throw or wraparound, both wrong).
    let eff_start = start.unwrap_or_else(|| {
        match timeframe.seconds() {
            Some(tf) => eff_end - tf as i64,
            None => queries_ch::STELLAR_GENESIS_EPOCH,
        }
        .max(0)
    });
    // Strictly greater: `start == end` is a legitimate one-bucket window, since
    // the SQL bounds are inclusive on both ends.
    if eff_start > eff_end {
        // A future-only `start` trips this with an `end` the client never sent —
        // name the actual problem instead (review finding, PR #217).
        let message = if end.is_none() && start.is_some_and(|s| s > now) {
            "start is in the future"
        } else {
            "start must be before end"
        };
        return errors::bad_request(errors::INVALID_QUERY, message);
    }
    let span = (eff_end - eff_start) as u64;
    // Granularity, when omitted, follows what the caller asked for: a plain
    // timeframe keeps its documented default; an explicit window (and
    // `timeframe=all`, whose span grows with time) gets the finest granularity
    // that fits the point cap — so `?start=2020-01-01` alone is answerable
    // instead of 400ing at a granularity the caller never chose, and bare
    // `timeframe=all` self-coarsens instead of hitting a cliff around 2029.
    let explicit_window = start.is_some() || end.is_some();
    let granularity = resolve_granularity(p.granularity, explicit_window, timeframe, span);
    // `+ 1`: the SQL bounds are inclusive on both ends, so an aligned window
    // spanning exactly N buckets contains N + 1 bucket-start timestamps —
    // counting span/granularity alone would let a 5001-bucket request through
    // to be silently truncated by the LIMIT.
    let points = span.div_ceil(granularity.seconds()) + 1;
    if points > OHLCV_MAX_POINTS {
        return errors::bad_request(
            errors::INVALID_QUERY,
            format!(
                "window yields ~{points} candles at granularity {g} (max {OHLCV_MAX_POINTS}); \
                 use a coarser granularity or a narrower start/end",
                g = granularity.as_str()
            ),
        );
    }

    // Resolve the base asset.
    let id = match queries_ch::resolve_sac_alias(state.ch(), id).await {
        Ok(id) => id,
        Err(e) => return errors::db_error(&e, "asset lookup"),
    };
    let asset_id = match queries_ch::resolve_asset_id(state.ch(), &id).await {
        Ok(Some(a)) => a,
        Ok(None) => return errors::not_found("unknown asset"),
        Err(e) => return errors::db_error(&e, "asset lookup"),
    };

    // Resolve the denomination (ADR 0011 §1). In USD mode `base_currency` no
    // longer selects a quote leg — the reference ids are needed only to classify
    // each row's provenance, not to filter it. In XLM mode it is still the
    // pre-ADR pair filter; see Denomination::QuoteLeg.
    //
    // The three references are resolved by natural identity, mirroring the
    // enrichment worker's own resolve_reference_ids so read and write cannot
    // disagree about which USDC is canonical. Only USDC must be tracked; see
    // `resolve_usd_refs` for XLM and USDT.
    let denomination = match base_currency {
        BaseCurrency::Usd => {
            // Resolved once per AppState and shared thereafter — see
            // AppState::usd_refs. The three identities are constants and the
            // database derives their ids from them, so re-reading `assets
            // FINAL` on every request is pure waste on a p95-bounded path.
            let refs = match state.usd_refs().get() {
                Some(r) => Ok(r.clone()),
                // Cached only once XLM resolves: a missing XLM changes
                // prices, so it must not outlive the gap it came from.
                None => resolve_usd_refs(&state).await.inspect(|r| {
                    if r.xlm.is_some() {
                        let _ = state.usd_refs().set(r.clone());
                    }
                }),
            };
            match refs {
                Ok(r) => queries_ch::Denomination::Usd(r),
                Err(e) => {
                    tracing::error!(error = %e, "ohlcv reference resolution failed");
                    return errors::service_unavailable(
                        errors::QUOTE_UNAVAILABLE,
                        "pricing in the requested base_currency is unavailable",
                    );
                }
            }
        }
        BaseCurrency::Xlm => {
            match resolve_reference(state.ch(), AssetIdentifier::Native, base_currency).await {
                Ok(id) => queries_ch::Denomination::QuoteLeg(id),
                Err(resp) => return resp,
            }
        }
    };

    // The validated window is exactly what binds into SQL — the same eff_start
    // the point-count check measured, so there is one interpretation of the
    // window, not a parallel now() - INTERVAL path that could drift from it
    // (INTERVAL 1 YEAR is calendar-aware; seconds() isn't). The upper bound
    // binds only when the client supplied one: a derived `end = now` from this
    // process's clock could, under skew, cut a bucket ClickHouse already has —
    // an open top costs nothing (future buckets don't exist).
    let args = OhlcvArgs {
        asset_id,
        denomination,
        granularity,
        start: Some(eff_start),
        end,
        limit: OHLCV_MAX_POINTS,
    };
    // ADR 0011 §6: canonical USDC is only ever a quote leg, so a normal query
    // for it matches zero rows in EITHER denomination and no amount of
    // filter-dropping helps — its series is synthesized instead.
    //
    // Matched on the natural identity (case-insensitively: `AssetIdentifier`
    // preserves the code's case verbatim) OR on the resolved id. USDC's SAC
    // address already arrives here as the classic identity (task 0242 alias);
    // the id arm stays as a backstop.
    // ⚠️ [[0139]] means an `asset_id` can serve more than one identity, so the
    // id arm could in principle route a colliding asset here. Accepted: the
    // alternative is that a legitimate USDC identity silently falls back to the
    // known-empty path, which is the defect this task exists to remove.
    let (peg_usdc, peg_xlm) = match &args.denomination {
        queries_ch::Denomination::Usd(refs) => (Some(refs.usdc), refs.xlm),
        queries_ch::Denomination::QuoteLeg(x) => {
            match queries_ch::resolve_asset_id(state.ch(), &usdc_identifier()).await {
                Ok(Some(u)) => (Some(u), Some(*x)),
                Ok(None) => (None, Some(*x)),
                Err(e) => return errors::db_error(&e, "quote lookup"),
            }
        }
    };
    let is_peg_asset = peg_usdc.is_some_and(|u| {
        u == asset_id
            || id
                .to_canonical()
                .eq_ignore_ascii_case(&usdc_identifier().to_canonical())
    });

    // Native XLM in USD: its pre-2021 buckets come from the imported rate.
    let native_xlm = queries_ch::native_xlm_usd(&args.denomination, asset_id);
    let mut data = if is_peg_asset {
        // Both references anchor the series: USDC is the rate's identity, XLM is
        // the market the buckets come from (and, in XLM mode, the denominator).
        let (Some(usdc), Some(xlm)) = (peg_usdc, peg_xlm) else {
            tracing::error!("ohlcv peg series needs both USDC and native XLM tracked");
            return errors::service_unavailable(
                errors::QUOTE_UNAVAILABLE,
                "pricing in the requested base_currency is unavailable",
            );
        };
        let in_xlm = matches!(base_currency, BaseCurrency::Xlm);
        match queries_ch::ohlcv_peg_series(
            state.ch(),
            &args,
            usdc,
            xlm,
            prices_clickhouse::USDC_ISSUER,
            in_xlm,
        )
        .await
        {
            Ok(d) => d,
            Err(e) => return errors::db_error(&e, "ohlcv peg series"),
        }
    } else if let Some(xlm) = native_xlm {
        match queries_ch::ohlcv_native_usd(state.ch(), args, xlm).await {
            Ok(d) => d,
            Err(e) => return errors::db_error(&e, "ohlcv native usd"),
        }
    } else {
        match queries_ch::ohlcv(state.ch(), args).await {
            Ok(d) => d,
            Err(e) => return errors::db_error(&e, "ohlcv lookup"),
        }
    };

    // Task 0286: `close_divergent` compares two columns the query has already
    // projected, so it is filled over the decoded rows rather than spelled a
    // third time in SQL. Both paths pass through here, including the
    // synthesized peg series, whose `pf_vwap` is null and whose flag therefore
    // stays null.
    queries_ch::mark_close_divergence(&mut data);

    // backfill_note: only for timeframe=all, with data, while SDEX still running.
    let note = if timeframe.is_all() && !data.is_empty() && sdex_backfill_running(state.ch()).await
    {
        let from = data
            .first()
            .map(|c| {
                c.timestamp
                    .split('T')
                    .next()
                    .unwrap_or(&c.timestamp)
                    .to_string()
            })
            .unwrap_or_default();
        Some(format!(
            "Historical data available from {from}. Backfill in progress — see GET /backfill/status."
        ))
    } else {
        None
    };

    ohlcv_response(&id, granularity, base_currency, note, data)
}

/// Canonical USDC's natural identity — the same `(code, issuer)` pair the
/// enrichment peg tier and `views.sql` key on, so the three cannot drift.
///
/// The companion TIME boundary — the first instant `usd_rate` holds a measured
/// `oracle` row for this identity — is [`prices_clickhouse::USDC_ORACLE_EPOCH_S`],
/// beside `USDC_ISSUER` in the same crate rather than here, because the
/// enrichment worker's 0268 reset reads it too and cannot see a private fn in
/// this crate.
fn usdc_identifier() -> AssetIdentifier {
    AssetIdentifier::Classic {
        code: "USDC".to_string(),
        issuer: prices_clickhouse::USDC_ISSUER.to_string(),
    }
}

/// Canonical Stellar USDT's natural identity.
///
/// ⚠️ This is a *reference* leg, not a peg. It depegged in June 2022 and trades
/// at ~$0.13 (task 0172); candles quoted in it are priced by measurement through
/// the pivot, exactly like XLM. Naming it here is only how those rows get
/// classified `traded`.
fn usdt_identifier() -> AssetIdentifier {
    AssetIdentifier::Classic {
        code: "USDT".to_string(),
        issuer: prices_clickhouse::USDT_ISSUER.to_string(),
    }
}

/// Resolve one reference leg, mapping "not tracked" to a 503.
///
/// A missing reference is a server-side data gap. Returning an empty 200 would
/// render it as "this asset has no history", which is the exact confusion this
/// endpoint's whole fix is about.
async fn resolve_reference(
    ch: &clickhouse::Client,
    ident: AssetIdentifier,
    base_currency: BaseCurrency,
) -> Result<u64, Response> {
    match queries_ch::resolve_asset_id(ch, &ident).await {
        Ok(Some(id)) => Ok(id),
        Ok(None) => {
            tracing::error!(
                base_currency = base_currency.as_str(),
                asset = %ident.to_canonical(),
                "ohlcv reference asset not tracked"
            );
            Err(errors::service_unavailable(
                errors::QUOTE_UNAVAILABLE,
                "pricing in the requested base_currency is unavailable",
            ))
        }
        Err(e) => Err(errors::db_error(&e, "quote lookup")),
    }
}

/// Build the OHLCV 200 response with a MEDIUM cache header.
fn ohlcv_response(
    id: &AssetIdentifier,
    granularity: Granularity,
    base_currency: BaseCurrency,
    backfill_note: Option<String>,
    data: Vec<crate::assets::dto::Candle>,
) -> Response {
    let empty = data.is_empty();
    let mut resp = Json(OhlcvResponse {
        asset: id.to_canonical(),
        granularity: granularity.as_str().to_string(),
        base_currency: base_currency.as_str().to_string(),
        backfill_note,
        data,
    })
    .into_response();
    cache_control::attach(&mut resp, cache_control::MEDIUM);
    // For the paid twin only (task 0356); never sent.
    if empty {
        resp.extensions_mut()
            .insert(crate::x402::Nothing(errors::NO_DATA));
    }
    resp
}

/// True if the SDEX backfill stream is still running (best-effort; false on
/// error, so a status hiccup just omits the note).
async fn sdex_backfill_running(ch: &clickhouse::Client) -> bool {
    match crate::backfill::queries_ch::all_progress(ch).await {
        Ok(rows) => rows
            .iter()
            .any(|r| r.task_name == "sdex_archive" && r.status == "running"),
        Err(e) => {
            tracing::warn!(error = %e, "ohlcv backfill-status check failed; omitting note");
            false
        }
    }
}

/// Latest epoch we accept for `?start` / `?end`: 2100-01-01. Bounds what gets
/// bound into ClickHouse `toDateTime` (DateTime tops out in 2106) and rejects
/// nonsense like a 12-digit "epoch" that is really a typo.
const MAX_EPOCH: i64 = 4_102_444_800;

/// Parse a `?start` / `?end` value to epoch seconds (UTC). Accepts a bare
/// epoch (seconds; milliseconds when 13+ digits), `YYYY-MM-DD` (midnight
/// UTC), and `YYYY-MM-DD[T ]HH:MM[:SS[.fff]]` with an optional `Z` / `±HH:MM`
/// / `±HHMM` offset (naive times are UTC). Unlike its shape-only predecessor,
/// this rejects semantically impossible dates (`2026-02-30`, `T99:99:99`) —
/// and the parsed epoch (not the raw string) is what reaches SQL, so there is
/// exactly one interpretation of the window.
fn parse_time(s: &str) -> Option<i64> {
    use std::borrow::Cow;

    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let epoch = if s.bytes().all(|b| b.is_ascii_digit()) {
        // Digit count, not magnitude, decides seconds vs milliseconds — the
        // documented rule. (10-digit millis, i.e. instants in 1970, are
        // indistinguishable from valid seconds and read as seconds.)
        let millis = s.len() >= 13;
        let n: i64 = s.parse().ok()?;
        if millis { n / 1000 } else { n }
    } else if let Ok(d) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        d.and_hms_opt(0, 0, 0)?.and_utc().timestamp()
    } else {
        // Datetime forms. Two query-string realities to undo before parsing
        // (PR #217 review): the documented space separator sits exactly at
        // byte 10 (fix it positionally — replacing the FIRST space would
        // corrupt the next case), and a literal `+` percent-decodes to a
        // space, so a trailing " HH:MM" / " HHMM" after the time is a
        // `+HH:MM` offset that lost its sign in transit.
        let mut norm: Cow<str> = if s.len() > 10 && s.as_bytes()[10] == b' ' {
            Cow::Owned(format!("{}T{}", &s[..10], &s[11..]))
        } else {
            Cow::Borrowed(s)
        };
        if let Some(i) = norm.rfind(' ')
            && looks_like_utc_offset(&norm[i + 1..])
        {
            let mut owned = norm.into_owned();
            owned.replace_range(i..=i, "+");
            norm = Cow::Owned(owned);
        }
        // Offset-carrying forms: RFC 3339 (`T`, seconds, `Z`/`±HH:MM`), then
        // the shapes it rejects — minute precision with an offset, and `±HHMM`
        // without the colon (`%#z` takes both colon styles).
        let with_offset = chrono::DateTime::parse_from_rfc3339(&norm)
            .ok()
            .or_else(|| {
                ["%Y-%m-%dT%H:%M:%S%.f%#z", "%Y-%m-%dT%H:%M%#z"]
                    .iter()
                    .find_map(|fmt| chrono::DateTime::parse_from_str(&norm, fmt).ok())
            });
        match with_offset {
            Some(dt) => dt.timestamp(),
            None => {
                // Naive forms (UTC), seconds optional; a trailing `Z` marks
                // the same UTC instant, so accept it on minute precision too.
                let naive = norm.strip_suffix('Z').unwrap_or(&norm);
                ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M"]
                    .iter()
                    .find_map(|fmt| chrono::NaiveDateTime::parse_from_str(naive, fmt).ok())?
                    .and_utc()
                    .timestamp()
            }
        }
    };
    (0..=MAX_EPOCH).contains(&epoch).then_some(epoch)
}

/// `HH:MM` or `HHMM` — the tail of a `+HH:MM` offset whose `+` was
/// percent-decoded to a space in the query string.
fn looks_like_utc_offset(t: &str) -> bool {
    match t.len() {
        4 => t.bytes().all(|b| b.is_ascii_digit()),
        5 => {
            t.as_bytes()[2] == b':'
                && t.bytes()
                    .enumerate()
                    .all(|(i, b)| i == 2 || b.is_ascii_digit())
        }
        _ => false,
    }
}

/// The `/ohlcv` granularity: the caller's, else the timeframe's fixed default,
/// else (an explicit window, or `all`) the finest that fits the point cap.
fn resolve_granularity(
    requested: Option<Granularity>,
    explicit_window: bool,
    timeframe: queries_ch::Timeframe,
    span: u64,
) -> Granularity {
    match (requested, timeframe.default_granularity()) {
        (Some(g), _) => g,
        (None, Some(g)) if !explicit_window => g,
        (None, _) => Granularity::finest_for_span(span, OHLCV_MAX_POINTS),
    }
}

#[cfg(test)]
mod tests {
    use super::parse_time;

    mod granularity {
        use super::super::{Granularity, OHLCV_MAX_POINTS, resolve_granularity};
        use crate::assets::queries_ch::Timeframe;

        const DAY: u64 = 86_400;

        #[test]
        fn all_takes_the_computed_grain_not_a_fixed_default() {
            // Genesis → 2026-11: under 5000 days, so daily.
            assert!(matches!(
                resolve_granularity(None, false, Timeframe::All, 4_074 * DAY),
                Granularity::D1
            ));
            // Genesis + 5000 days (2029-06-08). `1d` holds only while the span
            // is ≤ 4999 days, so the step to weekly is 2029-06-07 00:00:01 UTC.
            // A fixed `all → 1d` default would 400 here; the computed grain
            // steps to weekly.
            assert!(matches!(
                resolve_granularity(None, false, Timeframe::All, OHLCV_MAX_POINTS * DAY),
                Granularity::W1
            ));
        }

        #[test]
        fn fixed_timeframes_keep_their_default_without_a_window() {
            assert!(matches!(
                resolve_granularity(None, false, Timeframe::Y1, 365 * DAY),
                Granularity::D1
            ));
            assert!(matches!(
                resolve_granularity(None, false, Timeframe::H24, DAY),
                Granularity::M15
            ));
        }

        #[test]
        fn an_explicit_window_or_request_wins() {
            // `?start=…` with the default `24h` timeframe: computed, not 15m.
            assert!(matches!(
                resolve_granularity(None, true, Timeframe::H24, DAY),
                Granularity::M1
            ));
            assert!(matches!(
                resolve_granularity(Some(Granularity::H4), false, Timeframe::All, 4_074 * DAY),
                Granularity::H4
            ));
        }
    }

    #[test]
    fn parse_time_accepts_common_forms() {
        for s in [
            "2026-06-15",
            "2026-06-15T11:30:00Z",
            "2026-06-15 11:30:00",
            "2026-06-15T11:30",
            "2026-06-15T11:30:00.123+02:00",
            "1718450000",
            // Offset shapes RFC 3339 alone rejects — accepted by the old
            // parseDateTimeBestEffort pipeline, so still part of the contract.
            "2026-06-15T11:30Z",
            "2026-06-15T11:30+02:00",
            "2026-06-15T11:30:00+0200",
            // What the handler actually receives when a client sends `+HH:MM`
            // raw in a query string: `+` percent-decodes to a space
            // (PR #217 review).
            "2026-06-15T11:30:00 02:00",
            "2026-06-15T11:30 0200",
            "2026-06-15 11:30:00 02:00",
        ] {
            assert!(parse_time(s).is_some(), "{s} should be valid");
        }
    }

    #[test]
    fn parse_time_agrees_on_equivalent_forms() {
        // The same instant in four spellings — all must produce one epoch,
        // since the parsed value (not the raw string) is what reaches SQL.
        let epoch = parse_time("2026-06-15T11:13:20Z").unwrap();
        assert_eq!(parse_time("2026-06-15 11:13:20"), Some(epoch));
        assert_eq!(parse_time(&epoch.to_string()), Some(epoch));
        assert_eq!(parse_time(&format!("{}000", epoch)), Some(epoch)); // millis
        // Offsets shift correctly — including with the `+` lost in transit.
        assert_eq!(parse_time("2026-06-15T13:13:20+02:00"), Some(epoch));
        assert_eq!(parse_time("2026-06-15T13:13:20 02:00"), Some(epoch));
        // Date-only is midnight UTC.
        assert_eq!(parse_time("1970-01-02"), Some(86_400));
    }

    #[test]
    fn parse_time_rejects_garbage_and_impossible_dates() {
        for s in [
            "notadate",
            "",
            "2026/06/15",
            "2026-13-01",
            "2026-06-32",
            "06-15-2026",
            "T12:00:00",
            "2026-02-30",          // impossible calendar date
            "2026-06-15T99:99:99", // impossible time
            "99999999999999999",   // over MAX_EPOCH even as millis
            "999999999999",        // 12 digits = seconds by the rule → > 2100
        ] {
            assert!(parse_time(s).is_none(), "{s} should be invalid");
        }
    }
}
