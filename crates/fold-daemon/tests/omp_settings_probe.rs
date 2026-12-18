use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use fold_daemon::services::agents::accounts::omp::{self, Binding};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

/// Settings in the person's own `config.yml`, each one different from omp's default.
#[cfg(test)]
const PERSONAL: &str = "steeringMode: all\nfollowUpMode: all\ndefaultThinkingLevel: low\n";

/// The person's own endpoint for the provider of [`MODEL`], from their `models.yml`.
#[cfg(test)]
const PERSONAL_ENDPOINT: &str = "http://127.0.0.1:9/v1";

/// A model that omp lists offline for an OpenAI API key.
#[cfg(test)]
const MODEL: &str = "openai/gpt-5.2";

/// Starts the installed omp through fold's own command builder on omp's own login of a temporary home, which holds a made-up API key and personal settings, and checks that the login reaches the RPC session and the personal settings do not. The same exchange with the person's own HOME shows that those settings would apply there. It sends no prompt: each process answers `get_logout_accounts` and `get_state` and stops. Run the test binary without a network, such as under `unshare -rn`.
#[test]
#[ignore = "starts the installed omp 19.8.2 or later; run it by hand"]
fn omp_of_fold_reads_the_login_but_not_the_personal_settings() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().canonicalize().unwrap();
    let home = root.join("home");
    fs::create_dir(&home).unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    let credentials = root.join("credentials.json");
    let key = json!({"version": 1, "credentials": [{"provider": "openai", "credential": {"type": "api_key", "key": "sk-fold-probe-made-up"}}]});
    fs::write(&credentials, key.to_string()).unwrap();
    let path = std::env::var_os("PATH").unwrap();
    let imported = std::process::Command::new("omp")
        .env_clear()
        .env("HOME", &home)
        .env("PATH", &path)
        .current_dir(&root)
        .args(["auth", "import"])
        .arg(&credentials)
        .output()
        .unwrap();
    assert!(imported.status.success(), "{imported:?}");
    fs::write(home.join(".omp/agent/config.yml"), PERSONAL).unwrap();
    fs::write(
        home.join(".omp/agent/models.yml"),
        format!("providers:\n  openai:\n    baseUrl: {PERSONAL_ENDPOINT}\n"),
    )
    .unwrap();
    let cwd = root.join("cwd");
    fs::create_dir(&cwd).unwrap();
    fs::write(
        cwd.join("offline.yml"),
        r#"{"autoResume":false,"models":{"offline":true},"telemetry":{"otlpExportEnabled":false}}"#,
    )
    .unwrap();
    // SAFETY: nextest runs each test in a process of its own, and this one starts no thread before it sets these.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::set_var("XDG_DATA_HOME", root.join("data"));
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut personal = Command::new("omp");
        personal.env_clear().env("HOME", &home).env("PATH", &path);
        let (_, state) = exchange(personal, &cwd).await;
        assert_eq!(state["steeringMode"], "all", "{state}");
        assert_eq!(state["followUpMode"], "all", "{state}");
        assert_eq!(state["thinkingLevel"], "low", "{state}");
        assert_eq!(state["model"]["baseUrl"], PERSONAL_ENDPOINT, "{state}");

        let agent = home.join(".omp/agent");
        let before = (files(&agent), store(&agent));
        let binding = Binding {
            provider: "openai".to_owned(),
            stamp: None,
            key: "probe".to_owned(),
            profile: None,
            identity: None,
            rpc_identity: String::new(),
        };
        let (accounts, state) = exchange(omp::command(&binding).await.unwrap(), &cwd).await;
        assert_eq!(accounts[0]["provider"], "openai", "{accounts}");
        assert_eq!(accounts[0]["type"], "api_key", "{accounts}");
        assert_ne!(state["steeringMode"], "all", "{state}");
        assert_ne!(state["followUpMode"], "all", "{state}");
        assert_ne!(state["thinkingLevel"], "low", "{state}");
        assert_ne!(state["model"]["baseUrl"], PERSONAL_ENDPOINT, "{state}");
        // The link shares the whole agent folder, so fold's omp must add or change nothing there but the shared model cache, and must leave the login's store as it was, which a new `omp login` would change.
        assert_eq!((files(&agent), store(&agent)), before);
    });
    assert_eq!(
        fs::read_to_string(home.join(".omp/agent/config.yml")).unwrap(),
        PERSONAL
    );
}

/// Every path below `folder` with its size and time of change, but for the model cache that the person's omp and fold's share and the SQLite shared-memory files, which every reader of a database touches.
#[cfg(test)]
fn files(folder: &Path) -> BTreeSet<(String, u64, i64, i64)> {
    let mut found = BTreeSet::new();
    let mut pending = vec![folder.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            let name = path
                .strip_prefix(folder)
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned();
            if name.starts_with("models.db") || name.ends_with("-shm") {
                continue;
            }
            if meta.is_dir() {
                pending.push(path);
            }
            found.insert((name, meta.len(), meta.mtime(), meta.mtime_nsec()));
        }
    }
    found
}

/// The inode and the time of change of the login's store.
#[cfg(test)]
fn store(agent: &Path) -> (u64, i64, i64) {
    let meta = fs::metadata(agent.join("agent.db")).unwrap();
    (meta.ino(), meta.mtime(), meta.mtime_nsec())
}

/// The accounts omp reports for OpenAI and its session state, from one RPC process in `cwd`.
#[cfg(test)]
async fn exchange(mut command: Command, cwd: &Path) -> (Value, Value) {
    let mut child = command
        .current_dir(cwd)
        .args([
            "--mode",
            "rpc",
            "--model",
            MODEL,
            "--models",
            MODEL,
            "--offline",
            "--no-tools",
            "--no-extensions",
            "--no-ui",
            "--no-session",
            "--no-skills",
            "--no-rules",
            "--no-context-files",
            "--no-lsp",
            "--no-title",
            "--no-pty",
            "--no-prewalk",
            "--config",
            "offline.yml",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    input
        .write_all(b"{\"id\":\"accounts\",\"type\":\"get_logout_accounts\",\"providerId\":\"openai\"}\n{\"id\":\"state\",\"type\":\"get_state\"}\n")
        .await
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let (mut accounts, mut state) = (None, None);
    tokio::time::timeout(Duration::from_secs(60), async {
        while accounts.is_none() || state.is_none() {
            let line = lines.next_line().await.unwrap().expect("omp stopped early");
            let Ok(mut frame) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if frame["type"] != "response" {
                continue;
            }
            assert_eq!(frame["success"], true, "{frame}");
            match frame["id"].as_str() {
                Some("accounts") => accounts = Some(frame["data"]["accounts"].take()),
                Some("state") => state = Some(frame["data"].take()),
                _ => (),
            }
        }
    })
    .await
    .expect("omp answered in time");
    drop(input);
    child.kill().await.unwrap();
    (accounts.unwrap(), state.unwrap())
}
