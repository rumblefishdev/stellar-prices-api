//! Cursor trait — the production-swap seam for ledger-sequence state.
//! In prod this reads from / writes to a ClickHouse cursor table (task 0064).

use std::future::Future;

pub mod ch;
pub mod stub_file;

pub use ch::{ClickHouseCursor, LIVE_CURSOR_ID};
pub use stub_file::StubFileCursor;

#[derive(Debug, thiserror::Error)]
pub enum CursorError {
    /// No checkpoint exists yet: an operator writes the first one. Distinct from
    /// [`Self::Read`], a failure that says nothing about the row.
    #[error("cursor is empty (no checkpoint yet)")]
    Empty,
    #[error("cursor read failed: {0}")]
    Read(String),
    #[error("cursor write failed: {0}")]
    Write(String),
    #[error("cursor value malformed: {0}")]
    Parse(String),
}

pub trait Cursor {
    fn read(&self) -> impl Future<Output = Result<u64, CursorError>> + Send;
    fn write(&self, value: u64) -> impl Future<Output = Result<(), CursorError>> + Send;
}
