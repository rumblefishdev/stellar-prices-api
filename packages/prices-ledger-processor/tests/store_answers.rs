//! What `S3Fetcher::store` makes of a store's answers (task 0367): a file and a
//! 404 are answers; a 403, a 5xx, a hang and a closed port are not, so they fail
//! the run, and past the two-minute rule's patience the lake is read. Against a
//! socket on this machine: no AWS, no network, so CI runs it
//! (`--features aws`).
#![cfg(feature = "aws")]

use std::sync::Arc;
use std::time::{Duration, Instant};

use prices_ledger_processor::object_fetcher::{
    FallbackFetcher, FetchError, LakeRun, LocalDiskFetcher, ObjectFetcher, S3Fetcher, Store,
    TwoMinuteRule,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// `status` and `body` to every request, or silence for `None`.
async fn store_that_answers(answer: Option<(&'static str, &'static str)>) -> S3Fetcher {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut request = vec![0; 8192];
                let n = socket.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request[..n]).to_lowercase();
                // Path-style, and signed for the store's region with its key:
                // a read of the one key, or the start's check of the bucket.
                assert!(
                    request.starts_with("get /ledgers/part/key")
                        || request.starts_with("head /ledgers"),
                    "{request}"
                );
                assert!(request.contains("credential=store-key/"), "{request}");
                assert!(request.contains("/store-region/s3/"), "{request}");
                let Some((status, body)) = answer else {
                    return std::future::pending().await;
                };
                let length = body.len();
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}"
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            });
        }
    });
    store_at(port)
}

fn store_at(port: u16) -> S3Fetcher {
    S3Fetcher::store(Store {
        endpoint: format!("http://127.0.0.1:{port}"),
        region: "store-region".into(),
        bucket: "ledgers".into(),
        access_key_id: "store-key".into(),
        secret_access_key: "store-secret".into(),
    })
}

fn xml(code: &str) -> &'static str {
    format!("<Error><Code>{code}</Code><Message>m</Message></Error>").leak()
}

/// One read through the rule, with a lake that has the file.
async fn read(
    store: S3Fetcher,
    patience: Duration,
) -> (Result<Option<Vec<u8>>, FetchError>, Arc<LakeRun>) {
    let lake = tempfile::tempdir().unwrap();
    std::fs::create_dir(lake.path().join("part")).unwrap();
    std::fs::write(lake.path().join("part/key"), b"lake").unwrap();
    let run = Arc::new(LakeRun::default());
    let read_timeout = Duration::from_secs(60); // the client's own limits cut first
    let f = FallbackFetcher::new(
        TwoMinuteRule::new(store, run.clone(), read_timeout, patience),
        LocalDiskFetcher::new(lake.path()),
        run.clone(),
        read_timeout,
    );
    (f.fetch("part/key").await, run)
}

const TWO_MINUTES: Duration = Duration::from_secs(120);

#[tokio::test]
async fn a_file_is_read_from_the_store() {
    let store = store_that_answers(Some(("200 OK", "store"))).await;
    let (got, run) = read(store, TWO_MINUTES).await;
    assert_eq!(got.unwrap().unwrap(), b"store");
    assert_eq!(run.reads(), 0);
}

#[tokio::test]
async fn a_404_is_an_answer_and_the_lake_is_read_at_once() {
    for code in ["NoSuchKey", "NoSuchBucket"] {
        let store = store_that_answers(Some(("404 Not Found", xml(code)))).await;
        let (got, run) = read(store, TWO_MINUTES).await;
        assert_eq!(got.unwrap().unwrap(), b"lake", "{code}");
        assert_eq!(run.reads(), 1);
    }
}

#[tokio::test]
async fn no_answer_fails_the_run_and_past_the_patience_the_lake_is_read() {
    for (status, code) in [
        ("403 Forbidden", "AccessDenied"),
        ("403 Forbidden", "InvalidAccessKeyId"),
        ("500 Internal Server Error", "InternalError"),
        ("503 Service Unavailable", "SlowDown"),
    ] {
        let store = store_that_answers(Some((status, xml(code)))).await;
        let (got, run) = read(store, TWO_MINUTES).await;
        let error = got.unwrap_err().to_string();
        assert!(error.contains(code), "the log names the cause: {error}");
        assert_eq!(run.reads(), 0);

        let store = store_that_answers(Some((status, xml(code)))).await;
        let (got, run) = read(store, Duration::ZERO).await;
        assert_eq!(got.unwrap().unwrap(), b"lake", "{code}");
        assert_eq!(run.reads(), 1);
    }
}

#[tokio::test]
async fn a_closed_port_is_no_answer() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let (got, _) = read(store_at(port), TWO_MINUTES).await;
    let error = got.unwrap_err().to_string();
    assert!(
        error.contains("refused"),
        "the log names the cause: {error}"
    );
    let (got, _) = read(store_at(port), Duration::ZERO).await;
    assert_eq!(got.unwrap().unwrap(), b"lake");
}

#[tokio::test]
async fn a_store_that_hangs_is_given_up_on_by_the_client() {
    let asked = Instant::now();
    let (got, _) = read(store_that_answers(None).await, TWO_MINUTES).await;
    assert!(got.is_err());
    // 6 s a call, whatever the attempts.
    assert!(
        asked.elapsed() < Duration::from_secs(7),
        "{:?}",
        asked.elapsed()
    );
}

/// `serve` stops at a bucket the store says it lacks, and goes on when the
/// store gives no answer (review of #465).
#[tokio::test]
async fn the_bucket_check_tells_a_missing_bucket_from_no_answer() {
    let exists = |status| async move {
        store_that_answers(Some((status, "")))
            .await
            .bucket_exists()
            .await
    };
    assert!(exists("200 OK").await.unwrap());
    assert!(!exists("404 Not Found").await.unwrap());
    for status in ["403 Forbidden", "503 Service Unavailable"] {
        assert!(exists(status).await.is_err(), "{status}");
    }
}
