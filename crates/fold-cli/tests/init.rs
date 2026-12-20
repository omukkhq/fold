use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

use fold_cli::claude_files;
use fold_core::ManualClock;
use fold_daemon::{Daemon, DaemonConfig};
use fold_store::Store;
use fold_store::testing::{eventually, remove_dir_eventually};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

#[cfg(test)]
struct Sandbox {
    dir: TempDir,
}

#[cfg(test)]
impl Sandbox {
    fn new() -> Self {
        Self {
            dir: TempDir::new().unwrap(),
        }
    }

    fn path(&self, name: &str) -> std::path::PathBuf {
        self.dir.path().join(name)
    }

    /// The environment holds no real home, so no run touches the user's registry or a real daemon.
    fn fold(&self, args: &[&str]) -> Output {
        self.fold_with(args, &[])
    }

    fn fold_with(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        self.fold_in(self.dir.path(), args, env)
    }

    fn fold_in(&self, cwd: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_fld"));
        command
            .args(args)
            .current_dir(cwd)
            .env_clear()
            .env("HOME", self.path("home"))
            .env("XDG_DATA_HOME", self.path("data"))
            .envs(env.iter().copied());
        // Coverage runs name the profile file through this variable. `env_clear` drops every variable set before it, so this comes after.
        if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
            command.env("LLVM_PROFILE_FILE", profile);
        }
        command.output().unwrap()
    }

    fn registry_path(&self) -> std::path::PathBuf {
        self.path("data").join("fold").join("registry.db")
    }
}

#[cfg(test)]
fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The warnings `fld init` prints for a `CLAUDE.md` above the temporary directory, which belongs to the machine running the test.
#[cfg(test)]
fn machine_warnings(project: &Path) -> String {
    let root = project.canonicalize().unwrap();
    claude_files::shadowing_files(&root, None)
        .iter()
        .map(|path| format!("{}\n", claude_files::shadowing_warning(path)))
        .collect()
}

#[cfg(test)]
async fn get_projects(socket: &Path) -> Value {
    let mut stream = UnixStream::connect(socket).await.unwrap();
    stream
        .write_all(b"GET /api/v1/projects HTTP/1.1\r\nHost: fold\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await.unwrap();
    let (_, body) = reply.split_once("\r\n\r\n").unwrap();
    serde_json::from_str(body).unwrap()
}

#[cfg(test)]
async fn start_daemon(sandbox: &Sandbox, data: &str) -> fold_daemon::RunningDaemon {
    let config = DaemonConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        socket: sandbox.path("run").join("fold.sock"),
        data_dir: sandbox.path(data).join("fold"),
        runtime_dir: sandbox.path("run"),
        web_dir: None,
        session_lifetime: fold_daemon::services::projects::DEFAULT_SESSION_LIFETIME,
    };
    Daemon::start(config, Arc::new(ManualClock::new()))
        .await
        .unwrap()
}

#[cfg(test)]
async fn fold_blocking(sandbox: Arc<Sandbox>, args: Vec<String>) -> Output {
    tokio::task::spawn_blocking(move || {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        sandbox.fold(&args)
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn init_registers_with_a_running_daemon() {
    let sandbox = Arc::new(Sandbox::new());
    let daemon = start_daemon(&sandbox, "data").await;
    let socket = daemon.socket_path().to_owned();
    assert_eq!(
        get_projects(&socket).await["projects"],
        serde_json::json!([])
    );

    let project = sandbox.path("scratch");
    let output = fold_blocking(
        sandbox.clone(),
        vec![
            "init".into(),
            project.to_string_lossy().into_owned(),
            "--socket".into(),
            socket.to_string_lossy().into_owned(),
        ],
    )
    .await;
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    let canonical = project.canonicalize().unwrap();
    assert!(text.starts_with(&format!(
        "initialised project scratch at {}\n",
        canonical.display()
    )));
    assert!(text.ends_with("opened by the running daemon\n"));

    let listed = get_projects(&socket).await;
    assert_eq!(listed["projects"][0]["slug"], "scratch");
    assert_eq!(listed["projects"][0]["available"], true);
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn init_in_a_folder_whose_fold_data_was_deleted_registers_it_again_in_the_running_daemon() {
    let sandbox = Arc::new(Sandbox::new());
    let daemon = start_daemon(&sandbox, "data").await;
    let socket = daemon.socket_path().to_string_lossy().into_owned();
    let project = sandbox.path("scratch");
    let init = |args: Vec<String>| fold_blocking(sandbox.clone(), args);
    let first = init(vec![
        "init".into(),
        project.to_string_lossy().into_owned(),
        "--socket".into(),
        socket.clone(),
    ])
    .await;
    assert!(first.status.success(), "{first:?}");
    let Some(fold_daemon::projects::Slot::Open(old)) = daemon.state().projects.slot("scratch")
    else {
        panic!("the daemon opened the project");
    };

    // The open project can write into `.fold/` while it is removed.
    remove_dir_eventually(&project.join(".fold"), Duration::from_secs(10)).await;
    let (sandbox_again, cwd) = (sandbox.clone(), project.clone());
    let second = tokio::task::spawn_blocking(move || {
        sandbox_again.fold_in(&cwd, &["init", "--socket", &socket], &[])
    })
    .await
    .unwrap();
    assert!(second.status.success(), "{second:?}");
    let text = stdout(&second);
    // The daemon removed the old registration before init ran, so init registers the folder anew under the same slug.
    assert!(
        text.starts_with("initialised project scratch at "),
        "{text}"
    );
    assert!(!text.contains("replaced the registration"), "{text}");
    assert!(text.ends_with("opened by the running daemon\n"), "{text}");
    assert!(old.store.read().is_closed());
    let Some(fold_daemon::projects::Slot::Open(new)) = daemon.state().projects.slot("scratch")
    else {
        panic!("the daemon opened the new project");
    };
    assert!(!Arc::ptr_eq(&old, &new));
    assert!(!new.database_replaced().await);
    let listed = get_projects(daemon.socket_path()).await;
    assert_eq!(listed["projects"].as_array().unwrap().len(), 1);
    assert_eq!(listed["projects"][0]["slug"], "scratch");
    assert_eq!(listed["projects"][0]["available"], true);
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_running_daemon_closes_a_project_whose_fold_was_deleted_and_init_makes_it_again() {
    let sandbox = Arc::new(Sandbox::new());
    let daemon = start_daemon(&sandbox, "data").await;
    let socket = daemon.socket_path().to_string_lossy().into_owned();
    let project = sandbox.path("scratch");
    let first = fold_blocking(
        sandbox.clone(),
        vec![
            "init".into(),
            project.to_string_lossy().into_owned(),
            "--socket".into(),
            socket.clone(),
        ],
    )
    .await;
    assert!(first.status.success(), "{first:?}");
    let Some(fold_daemon::projects::Slot::Open(old)) = daemon.state().projects.slot("scratch")
    else {
        panic!("the daemon did not open the project");
    };

    // The open project can write into `.fold/` while it is removed.
    remove_dir_eventually(&project.join(".fold"), Duration::from_secs(10)).await;
    // The daemon's live job finds the deleted database on its next tick, with no request for the project. The pool marks itself closed when its close starts, so the test waits until the daemon also let go of the handle, which it does once the close returned, and until the registry and the slots no longer hold the project.
    let registry = daemon.state().registry.clone();
    eventually(Duration::from_secs(30), async || {
        let closed = old.store.read().is_closed();
        let released = Arc::strong_count(&old) == 1;
        let slot_gone = daemon.state().projects.slot("scratch").is_none();
        let rows = fold_store::projects::list_projects(registry.read())
            .await
            .unwrap()
            .len();
        if closed && released && slot_gone && rows == 0 {
            Ok(())
        } else {
            Err(format!(
                "closed {closed}, released {released}, slot gone {slot_gone}, registry rows {rows}"
            ))
        }
    })
    .await;
    assert!(
        daemon.state().projects.handles().is_empty(),
        "the daemon still holds an open project"
    );
    assert!(
        !project.join(".fold").exists(),
        "the closed project made its .fold again"
    );
    // The same tick removed the project from fold.
    let listed = get_projects(daemon.socket_path()).await;
    assert_eq!(
        listed["projects"],
        serde_json::json!([]),
        "the project is still listed"
    );

    let (sandbox_again, cwd) = (sandbox.clone(), project.clone());
    let second = tokio::task::spawn_blocking(move || {
        sandbox_again.fold_in(&cwd, &["init", "--socket", &socket], &[])
    })
    .await
    .unwrap();
    assert!(second.status.success(), "{second:?}");
    assert!(
        stdout(&second).ends_with("opened by the running daemon\n"),
        "{second:?}"
    );
    let Some(fold_daemon::projects::Slot::Open(new)) = daemon.state().projects.slot("scratch")
    else {
        panic!("the daemon did not open the new project");
    };
    assert!(
        !Arc::ptr_eq(&old, &new),
        "the daemon kept the old handle for the new project"
    );
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_with_a_running_daemon_reports_nothing_for_a_project_whose_fold_was_deleted() {
    let sandbox = Arc::new(Sandbox::new());
    let daemon = start_daemon(&sandbox, "data").await;
    let socket = daemon.socket_path().to_string_lossy().into_owned();
    for name in ["kept", "gone"] {
        let output = fold_blocking(
            sandbox.clone(),
            vec![
                "init".into(),
                sandbox.path(name).to_string_lossy().into_owned(),
                "--socket".into(),
                socket.clone(),
            ],
        )
        .await;
        assert!(output.status.success(), "{output:?}");
    }
    let gone = sandbox.path("gone");
    // The open project can write into `.fold/` while it is removed.
    remove_dir_eventually(&gone.join(".fold"), Duration::from_secs(10)).await;

    let doctor = fold_blocking(
        sandbox.clone(),
        vec!["doctor".into(), "--socket".into(), socket.clone()],
    )
    .await;
    let text = stdout(&doctor);
    assert!(!text.contains("project gone"), "{text}");
    assert!(text.contains("project kept\n"), "{text}");
    assert!(daemon.state().projects.slot("gone").is_none());
    let listed = get_projects(daemon.socket_path()).await;
    assert_eq!(listed["projects"].as_array().unwrap().len(), 1, "{listed}");
    assert!(!gone.join(".fold").exists());
    daemon.shutdown().await;
}

#[test]
fn init_without_a_daemon_skips_the_call() {
    let sandbox = Sandbox::new();
    let socket = sandbox.path("run").join("fold.sock");
    let project = sandbox.path("scratch");
    let output = sandbox.fold(&[
        "init",
        project.to_str().unwrap(),
        "--socket",
        socket.to_str().unwrap(),
    ]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        stdout(&output),
        format!(
            "initialised project scratch at {}\n{}\n{}",
            project.canonicalize().unwrap().display(),
            crate::common::r1_line(&project, 0, 0),
            machine_warnings(&project)
        )
    );
    assert!(!socket.exists());
    assert!(project.join(".fold").join("fold.db").is_file());

    // With no socket flag, no daemon.toml and no runtime directory there is nothing to ask.
    let second = sandbox.path("second");
    let output = sandbox.fold(&["init", second.to_str().unwrap()]);
    assert!(output.status.success(), "{output:?}");
    assert!(!stdout(&output).contains("daemon"));
}

/// Answers one request with `201 Created` and returns the request as it arrived.
#[cfg(test)]
async fn accept_one(listener: &tokio::net::UnixListener) -> String {
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut request = Vec::new();
    let mut chunk = [0_u8; 1024];
    loop {
        let read = stream.read(&mut chunk).await.unwrap();
        assert!(read > 0, "the client closed before its request ended");
        request.extend_from_slice(&chunk[..read]);
        let text = String::from_utf8_lossy(&request);
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .map_or(0, |value| value.parse::<usize>().unwrap());
            if body.len() >= length {
                break;
            }
        }
    }
    stream
        .write_all(b"HTTP/1.1 201 Created\r\ncontent-length: 2\r\n\r\n{}")
        .await
        .unwrap();
    String::from_utf8(request).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn init_names_its_human_in_the_request() {
    let sandbox = Arc::new(Sandbox::new());
    let socket = sandbox.path("fake.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let id = std::process::Command::new("id")
        .arg("-un")
        .output()
        .unwrap();
    let account = String::from_utf8(id.stdout).unwrap().trim().to_owned();
    assert!(!account.is_empty());
    for (project, env, human) in [
        (
            "lead-project",
            vec![("FOLD_HUMAN", "lead"), ("USER", "ana")],
            "lead",
        ),
        ("user-project", vec![("USER", "ana")], "ana"),
        ("account-project", vec![], account.as_str()),
    ] {
        let args = [
            "init".to_owned(),
            sandbox.path(project).to_string_lossy().into_owned(),
            "--socket".to_owned(),
            socket.to_string_lossy().into_owned(),
        ];
        let env: Vec<(String, String)> = env
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect();
        let run = {
            let sandbox = sandbox.clone();
            tokio::task::spawn_blocking(move || {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                let env: Vec<(&str, &str)> = env
                    .iter()
                    .map(|(key, value)| (key.as_str(), value.as_str()))
                    .collect();
                sandbox.fold_with(&args, &env)
            })
        };
        let request = accept_one(&listener).await;
        let output = run.await.unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(stdout(&output).ends_with("opened by the running daemon\n"));
        assert!(
            request.starts_with("POST /api/v1/projects HTTP/1.1\r\n"),
            "{request}"
        );
        assert!(
            request.contains(&format!("x-fold-human: {human}\r\n")),
            "{request}"
        );
        let slug = project.to_owned();
        assert!(
            request.ends_with(&format!("{{\"slug\":\"{slug}\"}}")),
            "{request}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn init_keeps_the_project_when_the_daemon_refuses() {
    let sandbox = Arc::new(Sandbox::new());
    // The daemon reads another registry, so it does not know the slug the command sends.
    let daemon = start_daemon(&sandbox, "other-data").await;
    let socket = daemon.socket_path().to_owned();
    let project = sandbox.path("scratch");
    let output = fold_blocking(
        sandbox.clone(),
        vec![
            "init".into(),
            project.to_string_lossy().into_owned(),
            "--socket".into(),
            socket.to_string_lossy().into_owned(),
        ],
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let text = stdout(&output);
    assert!(text.contains("project_not_found"), "{text}");
    assert!(text.contains("opens the project at its next start"));
    assert!(project.join(".fold").join("fold.db").is_file());

    let registry = Store::open_registry(&sandbox.registry_path())
        .await
        .unwrap();
    let rows = fold_store::projects::list_projects(registry.read())
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].slug, "scratch");
    registry.close().await.unwrap();
    daemon.shutdown().await;
}

#[test]
fn a_second_init_prints_project_exists_and_keeps_the_first_project() {
    let sandbox = Sandbox::new();
    let project = sandbox.path("scratch");
    let first = sandbox.fold(&["init", project.to_str().unwrap()]);
    assert!(first.status.success());
    let db = project.join(".fold").join("fold.db");
    let before = std::fs::metadata(&db).unwrap().len();

    // A named directory must be new.
    let named = sandbox.fold(&["init", project.to_str().unwrap()]);
    assert_eq!(named.status.code(), Some(1));
    let refused = String::from_utf8_lossy(&named.stderr).into_owned();
    assert!(refused.contains("invalid_request"), "{refused}");
    assert!(
        refused.contains(&format!("`cd {} && fld init", project.display())),
        "{refused}"
    );
    let second = sandbox.fold_in(&project, &["init"], &[]);
    assert_eq!(second.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&second.stderr).contains("project_exists"));
    assert!(second.stdout.is_empty());
    assert!(db.is_file());
    assert_eq!(std::fs::metadata(&db).unwrap().len(), before);
}

#[test]
fn an_init_the_registry_does_not_know_is_finished_with_its_claude_files() {
    let sandbox = Sandbox::new();
    let project = sandbox.path("scratch");
    let first = sandbox.fold(&["init", project.to_str().unwrap()]);
    assert!(first.status.success(), "{first:?}");
    // A registry that lost the row leaves `.fold/` as an init stopped before the registry insert does.
    std::fs::remove_dir_all(sandbox.path("data")).unwrap();
    std::fs::remove_file(project.join(claude_files::SKILL_FILE)).unwrap();

    std::fs::write(project.join("new.txt"), "not read\n").unwrap();

    let second = sandbox.fold_in(&project, &["init", "--name", "Again"], &[]);
    assert!(second.status.success(), "{second:?}");
    assert_eq!(
        stdout(&second),
        format!(
            "registered project again at {} with the data its .fold holds\n{FOUND_LINE}\n{}\n{}",
            project.canonicalize().unwrap().display(),
            kept_line(&project, 0, 0),
            machine_warnings(&project)
        )
    );
    assert!(project.join(claude_files::SKILL_FILE).is_file());
    assert!(!project.join(claude_files::MCP_FILE).exists());
    assert!(sandbox.registry_path().is_file());
}

const FOUND_LINE: &str = "its .fold held a complete project that fold did not know, such as a restored copy or an init that stopped before it registered the project";

/// The line of an init that took the project its `.fold` held: main's `r1`, which holds `files` and `bytes` beside the files init wrote.
fn kept_line(project: &Path, files: usize, bytes: u64) -> String {
    let (made, made_bytes) = crate::common::init_files(project);
    format!(
        "init recorded no files; main stays at r1, which holds {} files, {} bytes",
        files + made,
        bytes + made_bytes
    )
}

#[test]
fn init_in_a_restored_copy_says_it_recorded_no_files() {
    let sandbox = Sandbox::new();
    let project = sandbox.path("scratch");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("a.txt"), "kept\n").unwrap();
    let first = sandbox.fold_in(&project, &["init"], &[]);
    assert!(first.status.success(), "{first:?}");
    // A restore rehearsal copies the project folder and runs a daemon with host folders of its own.
    let copy = sandbox.path("copy");
    let copied = Command::new("cp")
        .arg("-a")
        .arg(&project)
        .arg(&copy)
        .status()
        .unwrap();
    assert!(copied.success());
    std::fs::remove_dir_all(sandbox.path("data")).unwrap();
    std::fs::write(copy.join("new.txt"), "not recorded\n").unwrap();

    let output = sandbox.fold_in(&copy, &["init", "--name", "copy"], &[]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        stdout(&output),
        format!(
            "registered project copy at {} with the data its .fold holds\n{FOUND_LINE}\n{}\n{}",
            copy.canonicalize().unwrap().display(),
            kept_line(&copy, 1, 5),
            machine_warnings(&copy)
        )
    );
}

#[test]
fn name_sets_the_slug_and_a_new_folder_gets_only_an_empty_foldignore() {
    let sandbox = Sandbox::new();
    let project = sandbox.path("dir");
    let output = sandbox.fold(&["init", project.to_str().unwrap(), "--name", "Big Shop"]);
    assert!(stdout(&output).starts_with("initialised project big-shop at "));
    assert_eq!(
        std::fs::metadata(project.join(".foldignore"))
            .unwrap()
            .len(),
        0
    );
    assert!(!project.join(".gitignore").exists());
    assert!(!project.join(".git").exists());
}

#[tokio::test]
async fn init_in_the_folder_of_a_removed_project_brings_it_back_under_its_slug() {
    let sandbox = Arc::new(Sandbox::new());
    let project = sandbox.path("scratch");
    let first = fold_blocking(
        sandbox.clone(),
        vec!["init".to_owned(), project.to_str().unwrap().to_owned()],
    )
    .await;
    assert!(first.status.success(), "{}", stdout(&first));
    let registry = Store::open_registry(&sandbox.registry_path())
        .await
        .unwrap();
    let now = fold_core::Timestamp::from_millis(5).unwrap();
    registry
        .write(async |tx| fold_store::projects::set_removed(tx, "scratch", now).await)
        .await
        .unwrap();

    let sandbox_in = sandbox.clone();
    let root = project.clone();
    let again = tokio::task::spawn_blocking(move || sandbox_in.fold_in(&root, &["init"], &[]))
        .await
        .unwrap();
    assert!(
        again.status.success(),
        "{}",
        String::from_utf8_lossy(&again.stderr)
    );
    let printed = stdout(&again);
    assert!(
        printed.starts_with(&format!(
            "project scratch at {} is back in fold, with the data its .fold kept\n",
            project.canonicalize().unwrap().display()
        )),
        "{printed}"
    );
    let found = fold_store::projects::find_registration(registry.read(), "scratch")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.removed_at, None);
    registry.close().await.unwrap();
}

#[test]
fn init_in_the_home_folder_is_refused_and_writes_nothing() {
    let sandbox = Sandbox::new();
    let home = sandbox.path("home");
    std::fs::create_dir(&home).unwrap();
    let output = sandbox.fold_in(&home, &["init"], &[]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let refused = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(refused.contains("invalid_request"), "{refused}");
    assert!(
        refused.contains(&home.join(".claude/skills").display().to_string()),
        "{refused}"
    );
    assert!(refused.contains(&home.display().to_string()), "{refused}");
    assert_eq!(std::fs::read_dir(&home).unwrap().count(), 0);
    assert!(!sandbox.registry_path().exists());
}
