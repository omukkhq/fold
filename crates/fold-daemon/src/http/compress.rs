use std::io::Write as _;

use axum::body::{Body, Bytes, HttpBody as _, to_bytes};
use axum::extract::{MatchedPath, Request};
use axum::http::header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, VARY};
use axum::http::{HeaderMap, HeaderValue};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use flate2::Compression;
use flate2::write::GzEncoder;
use fold_core::{FoldError, codes};

use super::Transport;
use super::error::ApiError;

/// A smaller body fits one network packet either way.
pub const MIN_BYTES: usize = 1024;

/// The routes that answer with a secret: a session, a web token, a sign-in link or the signing secret of a notice target. The length of a compressed answer that also repeats the caller's input tells how much of the input the secret holds (BREACH), so these answers stay plain.
const SECRET_ROUTES: [&str; 7] = [
    "/api/v1/session",
    "/api/v1/tokens",
    "/api/v1/sign-in-links",
    "/api/v1/notify/targets",
    "/api/v1/notify/targets/{id}/rotate",
    "/api/v1/projects/{slug}/notify/targets",
    "/api/v1/projects/{slug}/notify/targets/{id}/rotate",
];

/// Whether the answer to `request` may be gzip: it came over TCP and its client reads gzip. A socket's client is on this machine, where compression only costs time.
pub fn accepts_gzip(request: &Request) -> bool {
    over_tcp(request) && names_gzip(request.headers())
}

fn over_tcp(request: &Request) -> bool {
    request.extensions().get::<Transport>().is_none()
}

/// gzip is the one coding fold answers with, because a browser offers no newer one over plain HTTP. An entry for gzip itself wins over `*`, and a weight of 0 refuses.
fn names_gzip(headers: &HeaderMap) -> bool {
    let mut any = false;
    for entry in headers
        .get_all(ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
    {
        let (coding, weight) = entry.split_once(';').unwrap_or((entry, "q=1"));
        let accepted = weight
            .trim()
            .strip_prefix(['q', 'Q'])
            .and_then(|rest| rest.trim_start().strip_prefix('='))
            .and_then(|weight| weight.trim().parse::<f32>().ok())
            .is_some_and(|weight| weight > 0.0);
        match coding.trim() {
            coding if coding.eq_ignore_ascii_case("gzip") => return accepted,
            "*" => any = accepted,
            _ => {}
        }
    }
    any
}

/// `None` when gzip does not make `plain` smaller. It uses the processor for as long as the body is large, so call it from a blocking thread.
pub fn gzip(plain: &[u8], level: Compression) -> Option<Bytes> {
    let mut encoder = GzEncoder::new(Vec::with_capacity(plain.len() / 4), level);
    encoder.write_all(plain).ok()?;
    let packed = encoder.finish().ok()?;
    (packed.len() < plain.len()).then(|| packed.into())
}

/// The layer on the `/api` routes that compresses a JSON answer. It touches only a body whose whole length is known, so it never holds back a stream.
pub async fn json(request: Request, next: Next) -> Response {
    let negotiated = over_tcp(&request)
        && request
            .extensions()
            .get::<MatchedPath>()
            .is_none_or(|route| !SECRET_ROUTES.contains(&route.as_str()));
    let accepted = names_gzip(request.headers());
    let mut response = next.run(request).await;
    if !negotiated || !is_json(response.headers()) {
        return response;
    }
    response
        .headers_mut()
        .append(VARY, HeaderValue::from_static("accept-encoding"));
    let worth_it = response
        .body()
        .size_hint()
        .exact()
        .is_some_and(|bytes| bytes >= MIN_BYTES as u64);
    if !accepted || !worth_it {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(plain) = to_bytes(body, usize::MAX).await else {
        return ApiError(FoldError::new(
            codes::INTERNAL_ERROR,
            "could not read the answer to compress it",
        ))
        .into_response();
    };
    let source = plain.clone();
    let packed = tokio::task::spawn_blocking(move || gzip(&source, Compression::fast()))
        .await
        .ok()
        .flatten();
    let Some(packed) = packed else {
        return Response::from_parts(parts, Body::from(plain));
    };
    // A handler that set the length set that of the plain body; axum fills in the new one.
    parts.headers.remove(CONTENT_LENGTH);
    parts
        .headers
        .insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    Response::from_parts(parts, Body::from(packed))
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|essence| essence.trim().eq_ignore_ascii_case("application/json"))
}

#[cfg(test)]
mod tests {
    use axum::routing::get;
    use axum::{Json, Router, middleware};
    use http_body_util::BodyExt as _;
    use tower::ServiceExt as _;

    use super::*;

    async fn answer(route: &str, transport: Option<Transport>) -> Response {
        let router = Router::new()
            .route(route, get(|| async { Json("fold ".repeat(1000)) }))
            .route_layer(middleware::from_fn(json));
        let mut request = Request::get(route)
            .header(ACCEPT_ENCODING, "gzip")
            .body(Body::empty())
            .unwrap();
        if let Some(transport) = transport {
            request.extensions_mut().insert(transport);
        }
        router.oneshot(request).await.unwrap()
    }

    #[tokio::test]
    async fn an_answer_with_a_secret_or_over_a_socket_stays_plain() {
        let packed = answer("/api/v1/humans", None).await;
        assert_eq!(packed.headers()[CONTENT_ENCODING], "gzip");
        let plain = SECRET_ROUTES.map(|route| (route, None)).into_iter().chain([
            ("/api/v1/humans", Some(Transport::Socket)),
            ("/api/v1/humans", Some(Transport::Shared)),
        ]);
        for (route, transport) in plain {
            let response = answer(route, transport).await;
            assert!(
                !response.headers().contains_key(CONTENT_ENCODING),
                "{route}"
            );
            assert!(!response.headers().contains_key(VARY), "{route}");
            let body = response.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(body.len(), 5002, "{route}");
        }
    }

    #[test]
    fn every_route_whose_answer_holds_a_token_or_a_secret_is_listed() {
        let doc = serde_json::to_value(super::super::openapi()).unwrap();
        let paths = doc["paths"].as_object().unwrap();
        for route in SECRET_ROUTES {
            assert!(paths.contains_key(route), "{route} is a route of the API");
        }
        let mut found = 0;
        for (route, operations) in paths {
            for operation in operations.as_object().unwrap().values() {
                let Some(responses) = operation["responses"].as_object() else {
                    continue;
                };
                for response in responses.values() {
                    let Some(name) =
                        response["content"]["application/json"]["schema"]["$ref"].as_str()
                    else {
                        continue;
                    };
                    let name = name.rsplit('/').next().unwrap();
                    let fields = &doc["components"]["schemas"][name]["properties"];
                    if fields.get("token").is_some() || fields.get("secret").is_some() {
                        found += 1;
                        assert!(SECRET_ROUTES.contains(&route.as_str()), "{route}");
                    }
                }
            }
        }
        assert!(found > 0, "the document names its answers another way");
    }

    #[test]
    fn gzip_is_used_only_when_the_client_takes_it() {
        for (offered, taken) in [
            ("gzip, deflate, br, zstd", true),
            ("br;q=1.0, GZIP;q=0.5", true),
            ("*", true),
            ("gzip;q=0", false),
            ("gzip; q=0.000, *", false),
            ("*;q=0", false),
            ("*, gzip;q=0", false),
            ("br, identity", false),
            ("", false),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(ACCEPT_ENCODING, HeaderValue::from_static(offered));
            assert_eq!(names_gzip(&headers), taken, "{offered:?}");
        }
        assert!(!names_gzip(&HeaderMap::new()));
    }
}
