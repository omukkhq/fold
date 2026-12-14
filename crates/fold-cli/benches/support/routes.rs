use std::time::Instant;

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::client::conn::http1::SendRequest;
use hyper::{Method, Request};
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;

use super::host::Host;
use super::{BenchResult, fail};

/// The five routes whose screens a large project makes slow, by report name, each with the query its screen sends.
pub const ROUTES: [(&str, &str); 5] = [
    ("board", "/board"),
    ("needs_you", "/needs-you"),
    ("agents", "/agents?events=5"),
    ("workers", "/workers"),
    ("proposals", "/proposals"),
];

/// How many browsers read a route at once in the concurrent timing.
pub const CLIENTS: usize = 8;

/// Median, 95th percentile and maximum of a set of timings, in seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spread {
    pub median: f64,
    pub p95: f64,
    pub max: f64,
}

impl Spread {
    /// The nearest-rank percentiles of `values`; all zero for none.
    pub fn of(mut values: Vec<f64>) -> Spread {
        values.sort_by(f64::total_cmp);
        let rank = |percent: usize| {
            let index = (values.len() * percent).div_ceil(100).saturating_sub(1);
            values.get(index).copied().unwrap_or(0.0)
        };
        Spread {
            median: rank(50),
            p95: rank(95),
            max: values.last().copied().unwrap_or(0.0),
        }
    }
}

/// One keep-alive HTTP connection to the daemon with a signed-in human's cookie, as one browser tab holds it.
pub struct Client {
    sender: SendRequest<Full<Bytes>>,
    port: u16,
    cookie: String,
}

impl Client {
    pub async fn connect(host: &Host, cookie: &str) -> BenchResult<Self> {
        let stream = TcpStream::connect(("127.0.0.1", host.port)).await?;
        let (sender, connection) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(connection);
        Ok(Self {
            sender,
            port: host.port,
            cookie: cookie.to_owned(),
        })
    }

    /// Seconds from sending `GET /api/v1/projects/<slug><suffix>` until the whole body is read.
    pub async fn time(&mut self, slug: &str, suffix: &str) -> BenchResult<f64> {
        let start = Instant::now();
        self.send(Method::GET, slug, suffix, Bytes::new()).await?;
        Ok(start.elapsed().as_secs_f64())
    }

    /// `GET /api/v1/projects/<slug><suffix>` as the signed-in human, and the answer's JSON.
    pub async fn get(&mut self, slug: &str, suffix: &str) -> BenchResult<serde_json::Value> {
        let answer = self.send(Method::GET, slug, suffix, Bytes::new()).await?;
        Ok(serde_json::from_slice(&answer)?)
    }

    /// `POST /api/v1/projects/<slug><suffix>` with a JSON body, as the signed-in human, and the answer's JSON.
    pub async fn post(
        &mut self,
        slug: &str,
        suffix: &str,
        body: &serde_json::Value,
    ) -> BenchResult<serde_json::Value> {
        let answer = self
            .send(Method::POST, slug, suffix, Bytes::from(body.to_string()))
            .await?;
        Ok(serde_json::from_slice(&answer)?)
    }

    async fn send(
        &mut self,
        method: Method,
        slug: &str,
        suffix: &str,
        body: Bytes,
    ) -> BenchResult<Bytes> {
        let request = Request::builder()
            .method(method.clone())
            .uri(format!("/api/v1/projects/{slug}{suffix}"))
            .header("host", format!("127.0.0.1:{}", self.port))
            .header("cookie", &self.cookie)
            .header("content-type", "application/json")
            .header("x-fold-client", "bench")
            .body(Full::new(body))?;
        self.sender.ready().await?;
        let response = self.sender.send_request(request).await?;
        let status = response.status();
        let body = response.into_body().collect().await?.to_bytes();
        if !status.is_success() {
            return fail(format!(
                "{method} {suffix} answered {status}: {}",
                String::from_utf8_lossy(&body)
            ));
        }
        Ok(body)
    }
}

/// Times `suffix` `samples` times on one client, after one read that is not timed.
pub async fn alone(
    client: &mut Client,
    slug: &str,
    suffix: &str,
    samples: usize,
) -> BenchResult<Spread> {
    client.time(slug, suffix).await?;
    let mut timings = Vec::with_capacity(samples);
    for _ in 0..samples {
        timings.push(client.time(slug, suffix).await?);
    }
    Ok(Spread::of(timings))
}

/// Times `suffix` on `CLIENTS` new connections at once, `rounds` reads each, and gives the spread of all their timings.
pub async fn concurrent(
    host: &Host,
    cookie: &str,
    slug: &str,
    suffix: &'static str,
    rounds: usize,
) -> BenchResult<Spread> {
    let mut clients = Vec::with_capacity(CLIENTS);
    for _ in 0..CLIENTS {
        clients.push(Client::connect(host, cookie).await?);
    }
    let mut reads = tokio::task::JoinSet::new();
    for mut client in clients {
        let slug = slug.to_owned();
        reads.spawn(async move {
            let mut timings = Vec::with_capacity(rounds);
            for _ in 0..rounds {
                timings.push(client.time(&slug, suffix).await?);
            }
            BenchResult::Ok(timings)
        });
    }
    let mut timings = Vec::with_capacity(CLIENTS * rounds);
    while let Some(read) = reads.join_next().await {
        timings.extend(read??);
    }
    Ok(Spread::of(timings))
}
