use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use fold_core::{HostPaths, ManualClock, ProjectPaths};
use fold_daemon::daemon::AppState;
use fold_daemon::http::host::CLIENT_HEADER;
use fold_daemon::http::socket_router;
use fold_daemon::services::projects::init_project;
use fold_daemon::{Daemon, DaemonConfig, RunningDaemon};
use fold_vcs::git::daemon_user;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

/// A running daemon and the folder its project and the test remotes live in.
#[cfg(test)]
struct Fixture {
    dir: TempDir,
    daemon: RunningDaemon,
    root: PathBuf,
    slug: String,
}

#[cfg(test)]
impl Fixture {
    /// A project with Git sync on when `with_git`, else a plain one.
    async fn new(with_git: bool) -> Self {
        let dir = TempDir::new().unwrap();
        let paths = HostPaths::new(dir.path().join("data").to_str(), None).unwrap();
        let clock = ManualClock::new();
        let root = dir.path().join("app");
        let project = if with_git {
            crate::common::init_with_git(&paths, &root, &clock).await
        } else {
            fs::create_dir_all(&root).unwrap();
            init_project(&paths, &root, None, &crate::common::ana(), &clock).await
        }
        .unwrap();
        let config = DaemonConfig {
            listen: "127.0.0.1:0".parse().unwrap(),
            socket: dir.path().join("run").join("fold.sock"),
            data_dir: paths.registry_db().parent().unwrap().to_owned(),
            runtime_dir: dir.path().join("run"),
            web_dir: None,
            session_lifetime: fold_daemon::services::projects::DEFAULT_SESSION_LIFETIME,
        };
        let daemon = Daemon::start(config, Arc::new(clock)).await.unwrap();
        Self {
            dir,
            daemon,
            root: project.root,
            slug: project.slug,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn state(&self) -> AppState {
        self.daemon.state().clone()
    }

    fn add_remote(&self, name: &str, url: &Path) {
        let config = ProjectPaths::new(&self.root).config();
        let mut text = fs::read_to_string(&config).unwrap();
        text.push_str(&format!(
            "\n[remotes.{name}]\nurl = {:?}\nbranch = \"main\"\n",
            url.to_str().unwrap()
        ));
        fs::write(config, text).unwrap();
    }

    async fn send(&self, router: Router, body: Value) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(Method::POST)
            .uri(format!("/api/v1/projects/{}/remotes/check", self.slug))
            .header(CLIENT_HEADER, "test")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = router.oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// The check as `fld` sends it, over the socket.
    async fn check(&self, body: Value) -> (StatusCode, Value) {
        self.send(socket_router(self.state()), body).await
    }
}

#[cfg(test)]
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// A new repository at `path` whose `HEAD` is the branch `trunk`, with one commit when `commit`.
#[cfg(test)]
fn repository(path: &Path, commit: bool) {
    fs::create_dir(path).unwrap();
    git(path, &["init", "--quiet", "--initial-branch=trunk"]);
    if commit {
        git(path, &["commit", "--quiet", "--allow-empty", "-m", "one"]);
    }
}

#[cfg(test)]
fn assert_refused(answer: &(StatusCode, Value), status: StatusCode, code: &str) {
    let (got, body) = answer;
    assert_eq!(
        (*got, &body["error"]["code"]),
        (status, &Value::from(code)),
        "{body}"
    );
}

#[tokio::test]
async fn a_reachable_remote_answers_its_head_branch_and_the_daemons_user() {
    let fixture = Fixture::new(true).await;
    let remote = fixture.path("remote");
    repository(&remote, true);
    let expected = (
        StatusCode::OK,
        json!({ "ok": true, "branch": "trunk", "user": daemon_user() }),
    );

    let by_url = fixture.check(json!({ "url": remote })).await;
    assert_eq!(by_url, expected);
    assert_eq!(git(&fixture.root, &["remote"]), "");

    fixture.add_remote("origin", &remote);
    assert_eq!(fixture.check(json!({ "name": "origin" })).await, expected);
    assert_eq!(git(&fixture.root, &["remote"]), "");

    let empty = fixture.path("empty");
    repository(&empty, false);
    let (status, body) = fixture.check(json!({ "url": empty })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["branch"].is_null(), "{body}");

    fixture.daemon.shutdown().await;
}

#[tokio::test]
async fn a_remote_git_cannot_read_answers_its_cause_as_a_502() {
    let fixture = Fixture::new(true).await;

    let missing = fixture
        .check(json!({ "url": fixture.path("none.git") }))
        .await;
    assert_refused(
        &missing,
        StatusCode::BAD_GATEWAY,
        "git_repository_not_found",
    );
    assert!(
        missing.1["error"]["details"]["hint"]
            .as_str()
            .unwrap()
            .contains("check the URL of the remote"),
        "{}",
        missing.1
    );

    fixture.add_remote("gone", &fixture.path("gone.git"));
    let by_name = fixture.check(json!({ "name": "gone" })).await;
    assert_refused(
        &by_name,
        StatusCode::BAD_GATEWAY,
        "git_repository_not_found",
    );

    // Nothing listens on port 1.
    let unreachable = fixture
        .check(json!({ "url": "http://127.0.0.1:1/app.git" }))
        .await;
    assert_refused(
        &unreachable,
        StatusCode::BAD_GATEWAY,
        "git_network_unreachable",
    );

    fixture.daemon.shutdown().await;
}

#[tokio::test]
async fn no_answer_repeats_the_credentials_of_a_url() {
    let fixture = Fixture::new(true).await;
    let url = "http://alice:s3cr3t-pass@127.0.0.1:1/app.git?access_token=s3cr3t-query";
    for (body, status) in [
        (json!({ "url": url }), StatusCode::BAD_GATEWAY),
        (json!({ "name": url }), StatusCode::BAD_REQUEST),
        (
            json!({ "url": "ext::alice s3cr3t-pass" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "url": url, "name": "origin" }),
            StatusCode::BAD_REQUEST,
        ),
        (json!({ "uri": url }), StatusCode::BAD_REQUEST),
    ] {
        let (got, answer) = fixture.check(body).await;
        assert_eq!(got, status, "{answer}");
        let text = answer.to_string();
        assert!(
            !text.contains("s3cr3t") && !text.contains("alice"),
            "{text}"
        );
    }
    fixture.daemon.shutdown().await;
}

#[tokio::test]
async fn a_check_needs_one_target_that_the_project_knows() {
    let fixture = Fixture::new(true).await;
    for body in [json!({}), json!({ "url": "" }), json!({ "name": "" })] {
        assert_refused(
            &fixture.check(body).await,
            StatusCode::BAD_REQUEST,
            "invalid_request",
        );
    }
    assert_refused(
        &fixture.check(json!({ "name": "origin" })).await,
        StatusCode::CONFLICT,
        "remote_not_set",
    );
    fixture.daemon.shutdown().await;
}

#[tokio::test]
async fn a_check_is_refused_while_git_sync_is_off() {
    let fixture = Fixture::new(false).await;
    let answer = fixture
        .check(json!({ "url": fixture.path("remote") }))
        .await;
    assert_refused(&answer, StatusCode::BAD_REQUEST, "invalid_request");
    assert_eq!(answer.1["error"]["details"]["reason"], "git_sync_off");
    fixture.daemon.shutdown().await;
}

#[tokio::test]
async fn the_check_route_is_socket_only() {
    let fixture = Fixture::new(true).await;
    let remote = fixture.path("remote");
    repository(&remote, true);
    let router = crate::common::signed_in_router(&fixture.state(), "ana").await;
    assert_refused(
        &fixture.send(router, json!({ "url": remote })).await,
        StatusCode::NOT_FOUND,
        "not_found",
    );
    fixture.daemon.shutdown().await;
}
