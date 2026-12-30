//! How `ClickHouseCursor::read` treats ClickHouse's HTTP response (task 0376).
//!
//! ClickHouse sends the row and the end of the response separately. A client that
//! leaves after the row makes ClickHouse write to a closed connection and log a
//! "Broken pipe" error. On a real server that is a race, so a small server here
//! sends the two parts with a pause between them.

use std::time::Duration;

use prices_ledger_processor::cursor::{ClickHouseCursor, Cursor, CursorError};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

const OK: &str = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
const FAILED: &str = "HTTP/1.1 500 Internal Server Error\r\nTransfer-Encoding: chunked\r\n\r\n";
const END: &str = "0\r\n\r\n";
/// The connection closes without the end of the response.
const CUT: &str = "";

/// Answers one request with `head` and `body`, and with `end` after a pause. Returns the cursor to read with, and whether the client was still there
/// after the pause.
async fn serve_once(
    head: &'static str,
    body: Vec<u8>,
    end: &'static str,
) -> (ClickHouseCursor, JoinHandle<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());

    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0u8; 4096];
        let _ = socket.read(&mut request).await.unwrap();

        socket.write_all(head.as_bytes()).await.unwrap();
        if !body.is_empty() {
            let size = format!("{:x}\r\n", body.len());
            socket.write_all(size.as_bytes()).await.unwrap();
            socket.write_all(&body).await.unwrap();
            socket.write_all(b"\r\n").await.unwrap();
        }

        // A client that waits for the end sends nothing, so this read times out. A
        // closed connection ends it at once.
        let pause = Duration::from_millis(300);
        let client_waits = tokio::time::timeout(pause, socket.read(&mut request))
            .await
            .is_err();
        if client_waits {
            socket.write_all(end.as_bytes()).await.unwrap();
        }
        client_waits
    });

    // Without compression, as every production client.
    let client = prices_clickhouse::with_readable_errors(clickhouse::Client::default());
    let cursor = ClickHouseCursor::new(client.with_url(url), "ledger-processor");
    (cursor, server)
}

#[tokio::test]
async fn the_read_waits_for_the_end_of_the_response() {
    let row = 63_400_000u64.to_le_bytes().to_vec();
    let (cursor, server) = serve_once(OK, row, END).await;

    assert_eq!(cursor.read().await.unwrap(), 63_400_000);
    assert!(
        server.await.unwrap(),
        "the client closed the connection before the end of the response"
    );
}

#[tokio::test]
async fn a_response_without_a_row_is_empty() {
    let (cursor, _server) = serve_once(OK, Vec::new(), END).await;
    assert!(matches!(cursor.read().await, Err(CursorError::Empty)));
}

#[tokio::test]
async fn a_response_cut_after_the_row_is_a_read_error() {
    let row = 63_400_000u64.to_le_bytes().to_vec();
    let (cursor, _server) = serve_once(OK, row, CUT).await;
    assert!(matches!(cursor.read().await, Err(CursorError::Read(_))));
}

#[tokio::test]
async fn a_failed_query_is_a_read_error() {
    let message = b"Code: 60. DB::Exception: Unknown table".to_vec();
    let (cursor, _server) = serve_once(FAILED, message, END).await;
    assert!(matches!(cursor.read().await, Err(CursorError::Read(_))));
}
