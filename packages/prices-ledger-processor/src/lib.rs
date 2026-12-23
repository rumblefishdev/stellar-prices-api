//! Prices Ledger Processor — live ingestion of Stellar ledgers into
//! `prices.price_ohlcv_1m` (task 0038).
//!
//! A long-running service on the box ([`serve`], `bin/serve.rs`, task 0367) runs
//! the **reconcile loop** ([`reconcile`]), which walks contiguous ledgers from
//! the store, decodes + extracts + buckets them, writes OHLCV candles to
//! ClickHouse, and advances its cursor last. Until 2026-12-23 a Lambda ran the
//! same loop.
//!
//! The decode → extract → canonicalise → bucket → write pipeline is **not**
//! reimplemented here: it is `prices_ingest_core`, the same tested code the SDEX
//! backfill uses, so live and backfill rows are identical (same identities and
//! so `asset_id`s, SAC collapse, orientation, `Decimal`/`version`). This crate owns
//! only the *transport* seams:
//! - [`object_fetcher`] — local-disk (fixtures/tests) vs S3 (`aws` feature).
//! - [`cursor`] — the ledger-sequence checkpoint.
//! - [`sink`] — the ClickHouse writer.
//! - [`metrics`] — the `ClickHouseWriteLatencyMs` emission (task 0125).
//! - [`serve`] — the service's loop around the reconcile.
//! - [`galexie_key`] — key derivation. Retry/backoff is shared via
//!   `prices_ingest_core::retry_with_backoff`; log redaction lives at the error
//!   source in `prices_ingest_core::safe_log`.

pub mod cursor;
pub mod galexie_key;
pub mod metrics;
pub mod object_fetcher;
pub mod reconcile;
pub mod serve;
pub mod sink;
