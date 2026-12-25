#![cfg(test)]

use std::convert::Infallible;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use flate2::read::GzDecoder;
use fold_daemon::http::host::CLIENT_HEADER;
use fold_daemon::http::{router, socket_router};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;
use tracing_subscriber::fmt::MakeWriter;

use crate::common::{session_cookie, signed_in_router};
use crate::mcp_handshake::Host;

/// What a browser offers over plain HTTP.
const BROWSER: &str = "gzip, deflate";

async fn get(router: Router, path: &str, accept: Option<&str>) -> Response {
    let mut request = Request::get(path);
    if let Some(accept) = accept {
        request = request.header(header::ACCEPT_ENCODING, accept);
    }
    router
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn bytes(response: Response) -> Bytes {
    response.into_body().collect().await.unwrap().to_bytes()
}

fn unpacked(packed: &[u8]) -> Vec<u8> {
    let mut plain = Vec::new();
    GzDecoder::new(packed).read_to_end(&mut plain).unwrap();
    plain
}

#[tokio::test]
async fn json_is_compressed_for_a_client_that_takes_gzip_and_the_same_after_it() {
    let host = Host::start().await;
    let path = "/api/v1/humans";
    for n in 0..100 {
        session_cookie(&host.state(), &format!("person-{n}")).await;
    }
    let router = signed_in_router(&host.state(), "ana").await;

    let plain = get(router.clone(), path, None).await;
    assert_eq!(plain.status(), StatusCode::OK);
    assert!(!plain.headers().contains_key(header::CONTENT_ENCODING));
    assert_eq!(plain.headers()[header::VARY], "accept-encoding");
    let plain = bytes(plain).await;
    serde_json::from_slice::<Value>(&plain).unwrap();

    let packed = get(router.clone(), path, Some(BROWSER)).await;
    assert_eq!(packed.status(), StatusCode::OK);
    assert_eq!(packed.headers()[header::CONTENT_ENCODING], "gzip");
    assert_eq!(packed.headers()[header::VARY], "accept-encoding");
    assert_eq!(packed.headers()[header::CONTENT_TYPE], "application/json");
    let length = packed.headers()[header::CONTENT_LENGTH].clone();
    let packed = bytes(packed).await;
    assert_eq!(length, packed.len().to_string());
    assert!(packed.len() < plain.len());
    assert_eq!(unpacked(&packed), plain);

    let over_socket = get(socket_router(host.state()), path, Some(BROWSER)).await;
    assert!(!over_socket.headers().contains_key(header::CONTENT_ENCODING));
    assert_eq!(bytes(over_socket).await, plain);

    let small = get(router, "/api/v1/projects/app/labels", Some(BROWSER)).await;
    assert_eq!(small.status(), StatusCode::OK);
    assert!(!small.headers().contains_key(header::CONTENT_ENCODING));
    host.daemon.shutdown().await;
}

#[tokio::test]
async fn the_event_stream_is_plain_and_sends_its_first_event_at_once() {
    let host = Host::start().await;
    let router = signed_in_router(&host.state(), "ana").await;
    let response = get(router, "/api/v1/projects/app/events", Some(BROWSER)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
    // Less than one keep-alive period, whose comment would push a held first event out.
    let first = tokio::time::timeout(Duration::from_secs(10), response.into_body().frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    let first = std::str::from_utf8(&first).unwrap();
    assert!(first.contains("event: snapshot"), "{first}");
    host.daemon.shutdown().await;
}

#[tokio::test]
async fn the_session_and_token_routes_are_never_compressed() {
    let host = Host::start().await;
    let router = signed_in_router(&host.state(), "ana").await;
    for (method, path, status) in [
        ("GET", "/api/v1/session", StatusCode::OK),
        ("POST", "/api/v1/tokens", StatusCode::NOT_FOUND),
        ("POST", "/api/v1/sign-in-links", StatusCode::NOT_FOUND),
    ] {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(CLIENT_HEADER, "test")
            .header(header::ACCEPT_ENCODING, BROWSER)
            .body(Body::empty())
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), status, "{path}");
        // `Vary` is on every answer that a longer body could have compressed.
        assert!(!response.headers().contains_key(header::VARY), "{path}");
        assert!(
            !response.headers().contains_key(header::CONTENT_ENCODING),
            "{path}"
        );
        serde_json::from_slice::<Value>(&bytes(response).await).unwrap();
    }
    host.daemon.shutdown().await;
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Captured {
    /// The slow request lines so far, which this empties.
    fn slow(&self) -> Vec<Value> {
        let text = String::from_utf8(std::mem::take(&mut *self.0.lock().unwrap())).unwrap();
        text.lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|line| line["fields"]["message"] == "slow request")
            .collect()
    }
}

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Captured {
    type Writer = Captured;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Posts `body`, which takes `millis` of the daemon's clock to arrive.
async fn post_slowly(host: &Host, router: Router, path: &str, body: &str, millis: u64) {
    let clock = host.clock.clone();
    let body = Bytes::from(body.to_owned());
    let body = futures_util::stream::once(async move {
        clock.advance(Duration::from_millis(millis)).unwrap();
        Ok::<_, Infallible>(body)
    });
    let request = Request::post(path)
        .header(CLIENT_HEADER, "test")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from_stream(body))
        .unwrap();
    router.oneshot(request).await.unwrap();
}

#[tokio::test]
async fn a_slow_request_is_one_warning_without_the_uri_or_the_body() {
    let host = Host::start().await;
    let signed_in = signed_in_router(&host.state(), "ana").await;
    let captured = Captured::default();
    // The level that `RUST_LOG=warn` keeps: the line still names its request.
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .json()
            .with_max_level(tracing::Level::WARN)
            .with_writer(captured.clone())
            .finish(),
    );

    let label = r##"{"name":"private-label","color":"#123456"}"##;
    let path = "/api/v1/projects/app/labels?probe=private-query";
    post_slowly(&host, signed_in.clone(), path, label, 499).await;
    assert_eq!(captured.slow(), Vec::<Value>::new());
    post_slowly(&host, signed_in, path, label, 500).await;
    let slow = captured.slow();
    assert_eq!(slow.len(), 1, "{slow:?}");
    assert_eq!(slow[0]["level"], "WARN");
    assert_eq!(slow[0]["fields"]["duration_ms"], 500);
    assert!(slow[0]["fields"]["status"].is_u64(), "{slow:?}");
    assert_eq!(slow[0]["span"]["method"], "POST");
    assert_eq!(slow[0]["span"]["route"], "/api/v1/projects/{slug}/labels");
    assert_eq!(slow[0]["span"]["slug"], "app");
    assert!(!slow[0].to_string().contains("private"), "{slow:?}");

    let token = r#"{"token":"private-token"}"#;
    post_slowly(&host, router(host.state()), "/api/v1/session", token, 2000).await;
    let slow = captured.slow();
    assert_eq!(slow.len(), 1, "{slow:?}");
    assert_eq!(slow[0]["fields"]["status"], 401);
    assert!(!slow[0].to_string().contains("private"), "{slow:?}");

    // This route waits up to a minute for another session's note.
    let hook = serde_json::json!({"cwd": host.root, "agent": "main"}).to_string();
    let path = "/api/v1/hooks/main-handoff-request";
    post_slowly(&host, socket_router(host.state()), path, &hook, 60_000).await;
    assert_eq!(captured.slow(), Vec::<Value>::new());
    host.daemon.shutdown().await;
}
