#![cfg(test)]

use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;

use axum::body::{Body, Bytes};
use axum::http::header::CONTENT_TYPE;
use axum::http::{Request, StatusCode};
use fold_core::FoldError;
use fold_daemon::http::host::CLIENT_HEADER;
use fold_daemon::http::socket_router;
use fold_daemon::projects::NeedsYouRead;
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

use crate::webhook_notices::Fixture;

type Read<'a> = Pin<Box<dyn Future<Output = Result<Arc<NeedsYouRead>, FoldError>> + Send + 'a>>;

/// A Needs you read of the project that began and goes on only when the caller awaits it: a started one holds the others back until then.
async fn begun(fx: &Fixture) -> Read<'_> {
    let mut read: Read<'_> = Box::pin(fx.handle.needs_you(Some(&fx.settings)));
    let first = std::future::poll_fn(|cx| Poll::Ready(read.as_mut().poll(cx))).await;
    assert!(first.is_pending());
    read
}

fn asks(read: &NeedsYouRead) -> Vec<String> {
    read.items
        .iter()
        .filter_map(|item| item.message.map(|(message, _)| message.to_string()))
        .collect()
}

#[tokio::test]
async fn reads_during_an_older_read_share_one_that_sees_the_change_before_them() {
    let fx = Fixture::new().await;
    let older = begun(&fx).await;
    let ask = fx.ask().await;
    let mut later = Vec::new();
    for _ in 0..6 {
        later.push(begun(&fx).await);
    }
    let older = older.await.unwrap();
    let mut shared: Option<Arc<NeedsYouRead>> = None;
    for read in later {
        let read = read.await.unwrap();
        assert_eq!(asks(&read), [ask.as_str()]);
        assert!(!Arc::ptr_eq(&read, &older));
        let first = shared.get_or_insert_with(|| Arc::clone(&read));
        assert!(Arc::ptr_eq(first, &read), "the later reads are one read");
    }
}

#[tokio::test]
async fn a_dropped_read_gives_the_turn_to_the_reads_that_wait() {
    let fx = Fixture::new().await;
    let older = begun(&fx).await;
    let ask = fx.ask().await;
    let first = begun(&fx).await;
    let second = begun(&fx).await;
    drop(older);
    drop(first);
    assert_eq!(asks(&second.await.unwrap()), [ask]);
}

#[tokio::test]
async fn requests_at_the_same_moment_get_the_same_json() {
    let fx = Fixture::new().await;
    let ask = fx.ask().await;
    let get = async || -> Bytes {
        let request = Request::builder()
            .header(CLIENT_HEADER, "test")
            .uri("/api/v1/projects/demo/needs-you")
            .body(Body::empty())
            .unwrap();
        let response = socket_router(fx.state.clone())
            .oneshot(request)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
        response.into_body().collect().await.unwrap().to_bytes()
    };
    let (first, second, third) = tokio::join!(get(), get(), get());
    assert_eq!(first, second);
    assert_eq!(second, third);
    let body: Value = serde_json::from_slice(&first).unwrap();
    assert_eq!(body["items"][0]["message"], ask);
    assert_eq!(body["people"][0]["items"], 1);
}
