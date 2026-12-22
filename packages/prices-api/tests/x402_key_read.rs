//! The second read of the x402 facilitator's API key (task 0368), against the
//! secrets extension's own address. A file of its own: the test sets an
//! environment variable, so no other test may run in its process.
#![cfg(feature = "aws-mtls")]

#[path = "common/x402.rs"]
mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use common::{MockFacilitator, settings};
use prices_api::x402::with_key_from_secret;
use serde_json::json;

#[tokio::test]
async fn a_key_whose_first_read_fails_is_read_once_more() {
    // SAFETY: the only test of this process, before anything else reads it.
    unsafe { std::env::set_var("AWS_SESSION_TOKEN", "test") };
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = reads.clone();
    let extension = Router::new().route(
        "/secretsmanager/get",
        get(move || async move {
            match counted.fetch_add(1, Ordering::SeqCst) {
                0 => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                _ => Json(json!({ "SecretString": "a-test-key\n" })).into_response(),
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:2773")
        .await
        .unwrap();
    tokio::spawn(async move { axum::serve(listener, extension).await.unwrap() });

    let facilitator = MockFacilitator::start().await;
    let settings = settings(&facilitator, "stellar:testnet");
    let name = Some("prices/test/x402/api-key".to_owned());
    let settings = with_key_from_secret(Some(settings), name).await.unwrap();

    assert_eq!(settings.api_key.as_deref(), Some("a-test-key"));
    assert_eq!(reads.load(Ordering::SeqCst), 2);
}
