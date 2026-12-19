#![cfg(test)]

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use fold_core::policy::SharingSettings;
use fold_core::{AgentName, Clock, EventFilter, HumanName, ManualClock, Role, WorkerState};
use fold_daemon::daemon::StartedBy;
use fold_daemon::mcp::handshake::{Answer, PROTOCOL_VERSION};
use fold_daemon::projects::{FolderFiles, ProjectHandle, Slot};
use fold_daemon::services::agents::environment::WorkerEnvironment;
use fold_daemon::services::agents::{Launcher, peers};
use fold_daemon::services::projects::sharing::{PeerSeam, Sharing, shared_peer_human};
use fold_daemon::services::projects::{
    DEFAULT_SESSION_LIFETIME, check_web_session, create_web_session, ensure_human, init_project,
};
use fold_daemon::services::reviews::checks::CheckSettings;
use fold_daemon::{Daemon, DaemonConfig, RunningDaemon};
use fold_store::agents::{self, NewWorkerProcess};
use fold_store::projects::{self, MainSessionProcess, ProjectRow};
use fold_store::testing::TestProject;
use fold_store::{Store, StoreError};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

const WAIT: Duration = Duration::from_secs(10);

/// The uid of the group member `pia` that the peer seam stands for.
const PIA: u32 = 50_001;

/// A started daemon whose one project, `app`, has its folder at `mode`; `owner_uid` stands for the daemon's uid, and `seam` names each peer of the shared socket.
struct Host {
    _dir: TempDir,
    _project: TestProject,
    root: PathBuf,
    daemon: RunningDaemon,
    seam: PeerSeam,
    clock: ManualClock,
}

impl Host {
    async fn start(mode: u32) -> Self {
        Self::start_as(mode, rustix::process::getuid().as_raw()).await
    }

    async fn start_as(mode: u32, owner_uid: u32) -> Self {
        Self::start_with(mode, owner_uid, |_| {}).await
    }

    /// As [`Host::start_as`], with `prepare` run on the project's `.fold/` folder before the daemon starts.
    async fn start_with(mode: u32, owner_uid: u32, prepare: impl FnOnce(&Path)) -> Self {
        let dir = TempDir::new().unwrap();
        let config = DaemonConfig {
            listen: "127.0.0.1:0".parse().unwrap(),
            socket: dir.path().join("run").join("fold.sock"),
            data_dir: dir.path().join("data"),
            runtime_dir: dir.path().join("run"),
            web_dir: None,
            session_lifetime: fold_daemon::services::projects::DEFAULT_SESSION_LIFETIME,
        };
        let clock = ManualClock::new();
        let project = TestProject::initialized(async |root, host, clock| {
            std::fs::create_dir_all(root).unwrap();
            init_project(host, root, Some("App"), &crate::common::ana(), clock)
                .await
                .unwrap();
        })
        .await;
        let root = project.paths().root().canonicalize().unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(mode)).unwrap();
        prepare(&root.join(".fold"));
        let registry = Store::open_registry(&config.registry_path()).await.unwrap();
        let row = ProjectRow {
            slug: "app".to_owned(),
            name: "App".to_owned(),
            root: root.to_string_lossy().into_owned(),
        };
        registry
            .write(async |tx| {
                projects::insert_project(tx, &row, clock.now()).await?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
        registry.close().await.unwrap();
        let seam = PeerSeam::default();
        let daemon = Daemon::start_with_sharing(
            config,
            Arc::new(clock.clone()),
            Launcher::default(),
            WorkerEnvironment::default(),
            StartedBy::Hand,
            FolderFiles::default(),
            CheckSettings::default(),
            Sharing::with_seam(SharingSettings::default(), owner_uid, seam.clone()),
        )
        .await
        .unwrap();
        Self {
            _dir: dir,
            _project: project,
            root,
            daemon,
            seam,
            clock,
        }
    }

    fn shared_socket(&self) -> PathBuf {
        self.root.join(".fold").join("fold.sock")
    }

    fn handle(&self) -> Arc<ProjectHandle> {
        match self.daemon.state().projects.slot("app") {
            Some(Slot::Open(handle)) => handle,
            other => panic!("project app is not open: {other:?}"),
        }
    }

    /// A request of `fld` on the shared socket, with `x-fold-human` set to `header` when given: the status and the JSON body.
    async fn shared(
        &self,
        method: &str,
        path: &str,
        header: Option<&str>,
        body: &str,
    ) -> (u16, Value) {
        http(&self.shared_socket(), method, path, header, body).await
    }

    /// A request of the owner's `fld` on the daemon's own socket, with `body`.
    async fn owner(&self, method: &str, path: &str, body: &str) -> (u16, Value) {
        http(self.daemon.socket_path(), method, path, Some("owner"), body).await
    }

    /// Records the test process as the process of a worker, as the supervisor does once it has started Claude Code.
    async fn become_a_worker(&self) {
        let handle = self.handle();
        let service = handle.agents();
        let mut ctx = service.start_session(1).await.unwrap();
        let name = AgentName::parse("web-worker").unwrap();
        service.register_agent(&mut ctx, &name, &[]).await.unwrap();
        service.end_session(&ctx).await.unwrap();
        let now = handle.clock.now();
        let pid = std::process::id();
        let session_id = format!("00000000-0000-4000-8000-{pid:012}");
        handle
            .store
            .write(async |tx| {
                let agent = agents::find_agent(tx.conn(), &name).await?.unwrap();
                let id = agents::insert_worker_process(
                    tx,
                    &NewWorkerProcess {
                        agent_id: agent.id,
                        role: Role::Reviewer,
                        area_id: None,
                        model: None,
                        session_id: &session_id,
                        started_by: "owner",
                        now,
                    },
                )
                .await?;
                agents::set_worker_pid(tx, id, Some(pid)).await?;
                agents::set_worker_state(tx, id, WorkerState::Working, now).await?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
    }

    /// Records the test process as the Claude Code process of a personal main session, as `fld claude` does just before it becomes `claude`.
    async fn become_a_main_session(&self) {
        let pid = std::process::id();
        let process = MainSessionProcess {
            pid,
            started: peers::process_start(pid).unwrap(),
        };
        let now = self.clock.now();
        self.daemon
            .state()
            .registry
            .write(async |tx| projects::record_main_session_process(tx, &process, &[], now).await)
            .await
            .unwrap();
    }

    /// The actors of every stored event of the project.
    async fn actors(&self) -> Vec<String> {
        fold_store::events::read_after(self.handle().store.read(), 0, &EventFilter::default(), 1000)
            .await
            .unwrap()
            .into_iter()
            .map(|event| format!("{:?}", event.actor))
            .collect()
    }
}

async fn http(
    socket: &Path,
    method: &str,
    path: &str,
    header: Option<&str>,
    body: &str,
) -> (u16, Value) {
    let mut stream = UnixStream::connect(socket).await.unwrap();
    let header = header.map_or_else(String::new, |name| format!("x-fold-human: {name}\r\n"));
    let request = format!(
        "{method} {path} HTTP/1.1\r\nhost: fold\r\nconnection: close\r\n{header}content-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(WAIT, stream.read_to_end(&mut response))
        .await
        .unwrap()
        .unwrap();
    let text = String::from_utf8(response).unwrap();
    let status = text.split_whitespace().nth(1).unwrap().parse().unwrap();
    let body = text.split_once("\r\n\r\n").unwrap().1;
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

fn code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap_or("")
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

/// Acceptance 79: the owner's project folder is group-writable, so the daemon serves it to the folder's group on `.fold/fold.sock`, mode 0660 with the folder's group. pia connects there: fold knows her only by the uid the kernel reports, makes her human with that uid, and every request acts as her whatever name the human header gives. Her `fld record` and `fld reset` work on the project, she reads the root of main's head as `fld record` does to find new top-level folders, and the file fold writes back keeps the group-write bit, so the owner and the group can both change it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_79_a_group_member_works_on_the_shared_project_as_herself() {
    let host = Host::start(0o775).await;
    let socket = host.shared_socket();
    let meta = std::fs::metadata(&socket).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o660);
    assert_eq!(meta.gid(), std::fs::metadata(&host.root).unwrap().gid());
    assert!(
        !host.root.join(".fold").join(".sk").exists(),
        "the private bind folder is gone"
    );
    let (status, state) = host
        .owner("GET", "/api/v1/projects/app/shared-socket", "")
        .await;
    assert_eq!((status, &state), (200, &json!({"state": "serving"})));

    host.seam.set(PIA, Some("pia"));
    let (status, named) = host
        .shared("GET", "/api/v1/shared-project", Some("mallory"), "")
        .await;
    assert_eq!(status, 200, "{named}");
    assert_eq!(named["slug"], "app");
    assert_eq!(named["name"], "App");
    assert_eq!(named["human"], "pia", "the header names nobody");
    assert!(
        named["owner"]
            .as_str()
            .is_some_and(|owner| !owner.is_empty())
    );
    let registry = &host.daemon.state().registry;
    let pia = projects::find_human(registry.read(), &HumanName::parse("pia").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pia.uid, Some(PIA));
    assert!(
        projects::find_human(registry.read(), &HumanName::parse("mallory").unwrap())
            .await
            .unwrap()
            .is_none()
    );

    std::fs::write(host.root.join("notes.md"), "pia's notes\n").unwrap();
    let (status, recorded) = host
        .shared("POST", "/api/v1/projects/app/record", Some("mallory"), "")
        .await;
    assert_eq!(status, 200, "{recorded}");
    assert_eq!(recorded["outcome"], "recorded", "{recorded}");
    let actors = host.actors().await;
    assert!(
        actors.iter().any(|actor| actor.contains("pia")),
        "{actors:?}"
    );
    assert!(!actors.iter().any(|actor| actor.contains("mallory")));

    std::fs::create_dir(host.root.join("data")).unwrap();
    std::fs::write(host.root.join("data").join("a.csv"), "1\n").unwrap();
    let (status, folder) = host
        .shared("GET", "/api/v1/projects/app/folder", None, "")
        .await;
    assert_eq!(status, 200, "{folder}");
    assert_eq!(folder["changes"][0]["path"], "data/a.csv", "{folder}");
    let head = folder["head"].as_str().unwrap();
    let (status, tree) = host
        .shared(
            "GET",
            &format!("/api/v1/projects/app/revisions/{head}/tree"),
            None,
            "",
        )
        .await;
    assert_eq!(status, 200, "{tree}");
    let root: Vec<&str> = tree["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap())
        .collect();
    assert!(root.contains(&"notes.md"), "{tree}");
    assert!(!root.contains(&"data"), "{tree}");

    std::fs::write(host.root.join("notes.md"), "a slip\n").unwrap();
    let (status, reset) = host
        .shared("POST", "/api/v1/projects/app/folder/reset", None, "{}")
        .await;
    assert_eq!(status, 200, "{reset}");
    assert_eq!(
        std::fs::read_to_string(host.root.join("notes.md")).unwrap(),
        "pia's notes\n"
    );
    assert_eq!(
        mode(&host.root.join("notes.md")),
        0o664,
        "the file fold wrote keeps group write"
    );
    host.daemon.shutdown().await;
}

/// Acceptance 79: a second account named pia and an account without a name are refused with `project_not_shared`; the uid that made pia is accepted again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_79_a_name_that_another_uid_made_is_refused() {
    let host = Host::start(0o775).await;
    host.seam.set(PIA, Some("pia"));
    let (status, _) = host.shared("GET", "/api/v1/shared-project", None, "").await;
    assert_eq!(status, 200);

    host.seam.set(PIA + 1, Some("pia"));
    let (status, refused) = host.shared("GET", "/api/v1/shared-project", None, "").await;
    assert_eq!((status, code(&refused)), (403, "project_not_shared"));

    host.seam.set(PIA + 3, None);
    let (status, refused) = host.shared("GET", "/api/v1/shared-project", None, "").await;
    assert_eq!((status, code(&refused)), (403, "project_not_shared"));

    host.seam.set(PIA, Some("pia"));
    let (status, named) = host.shared("GET", "/api/v1/shared-project", None, "").await;
    assert_eq!((status, &named["human"]), (200, &json!("pia")));
    host.daemon.shutdown().await;
}

/// Acceptance 79: omar is a web-only human: the owner made a web token for him, and he signed in with it. His first connection to the shared socket links omar to his uid, and later connections are accepted again; another uid named omar is refused. From then on omar is that account's alone: his token signs in no more, and the owner makes no token for him and cannot act as him on the owner's socket, each with `linked_human_refused`. The session his token opened before the link stays, and his own `fld web` link on the shared socket works.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_79_a_web_only_human_links_to_the_same_named_account() {
    let host = Host::start(0o775).await;
    let registry = &host.daemon.state().registry;
    let omar = HumanName::parse("omar").unwrap();
    let (status, created) = host
        .owner("POST", "/api/v1/tokens", r#"{"human":"omar"}"#)
        .await;
    assert_eq!(status, 201, "{created}");
    let token = created["token"].as_str().unwrap().to_owned();
    let early = create_web_session(registry, &host.clock, DEFAULT_SESSION_LIFETIME, &token)
        .await
        .unwrap()
        .unwrap();
    let stored = projects::find_human(registry.read(), &omar).await.unwrap();
    assert_eq!(stored.unwrap().uid, None, "a web-only human has no uid");

    host.seam.set(PIA + 2, Some("omar"));
    let (status, named) = host.shared("GET", "/api/v1/shared-project", None, "").await;
    assert_eq!((status, &named["human"]), (200, &json!("omar")), "{named}");
    let stored = projects::find_human(registry.read(), &omar).await.unwrap();
    assert_eq!(stored.unwrap().uid, Some(PIA + 2));
    let (status, named) = host.shared("GET", "/api/v1/shared-project", None, "").await;
    assert_eq!((status, &named["human"]), (200, &json!("omar")), "{named}");

    host.seam.set(PIA + 4, Some("omar"));
    let (status, refused) = host.shared("GET", "/api/v1/shared-project", None, "").await;
    assert_eq!((status, code(&refused)), (403, "project_not_shared"));
    let stored = projects::find_human(registry.read(), &omar).await.unwrap();
    assert_eq!(
        stored.unwrap().uid,
        Some(PIA + 2),
        "the refusal links nothing"
    );

    let body = json!({ "token": token }).to_string();
    let (status, refused) = host.owner("POST", "/api/v1/session", &body).await;
    assert_eq!((status, code(&refused)), (403, "linked_human_refused"));
    let (status, refused) = host
        .owner("POST", "/api/v1/tokens", r#"{"human":"omar"}"#)
        .await;
    assert_eq!((status, code(&refused)), (403, "linked_human_refused"));
    let socket = host.daemon.socket_path();
    let links = "/api/v1/sign-in-links";
    let (status, refused) = http(socket, "POST", links, Some("omar"), "").await;
    assert_eq!((status, code(&refused)), (403, "linked_human_refused"));
    let (status, link) = http(socket, "POST", links, Some("owner"), "").await;
    assert_eq!(status, 201, "the owner's own human is not linked: {link}");
    assert_eq!(
        check_web_session(registry, &host.clock, &early.session)
            .await
            .unwrap(),
        Some(omar.clone()),
        "a session from before the link stays"
    );

    host.seam.set(PIA + 2, Some("omar"));
    let (status, link) = host.shared("POST", links, None, "").await;
    assert_eq!(status, 201, "{link}");
    host.daemon.shutdown().await;
}

/// Acceptance 79: two first connections of one web-only name at once give one link. Two connections of the same account are both admitted with its uid. Of two accounts of one name, the one whose write comes first links the human; the other is decided again from the stored uid and refused, in either order.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_79_two_first_connections_of_one_name_give_one_link() {
    let host = Host::start(0o775).await;
    let registry = &host.daemon.state().registry;
    for name in ["rex", "sol"] {
        ensure_human(registry, &host.clock, &HumanName::parse(name).unwrap())
            .await
            .unwrap();
    }

    host.seam.set(PIA + 5, Some("rex"));
    let shared = "/api/v1/shared-project";
    let (first, second) = tokio::join!(
        host.shared("GET", shared, None, ""),
        host.shared("GET", shared, None, "")
    );
    assert_eq!((first.0, &first.1["human"]), (200, &json!("rex")));
    assert_eq!((second.0, &second.1["human"]), (200, &json!("rex")));
    let rex = projects::find_human(registry.read(), &HumanName::parse("rex").unwrap())
        .await
        .unwrap();
    assert_eq!(rex.unwrap().uid, Some(PIA + 5));

    let own = rustix::process::getuid().as_raw();
    let peers = [PIA + 6, PIA + 7].map(|uid| {
        let seam = PeerSeam::default();
        seam.set(uid, Some("sol"));
        (
            uid,
            Sharing::with_seam(SharingSettings::default(), own, seam),
        )
    });
    let (first, second) = tokio::join!(
        shared_peer_human(registry, &host.clock, &peers[0].1, &host.root, None),
        shared_peer_human(registry, &host.clock, &peers[1].1, &host.root, None)
    );
    let outcomes = [first, second];
    let admitted: Vec<u32> = outcomes
        .iter()
        .zip(&peers)
        .filter(|(outcome, _)| outcome.is_ok())
        .map(|(_, (uid, _))| *uid)
        .collect();
    assert_eq!(admitted.len(), 1, "{outcomes:?}");
    let refused = outcomes.iter().find_map(|outcome| outcome.as_ref().err());
    assert_eq!(
        refused.and_then(|error| error.code()),
        Some("project_not_shared")
    );
    let sol = projects::find_human(registry.read(), &HumanName::parse("sol").unwrap())
        .await
        .unwrap();
    assert_eq!(sol.unwrap().uid, Some(admitted[0]));
    host.daemon.shutdown().await;
}

/// Acceptance 79: the shared socket serves only the listed commands of its own project. A route of another project, a host route, an unknown path and the MCP handshake of an agent adapter are refused with `shared_command_refused`, and so is a sign-in link for another name; a link for pia herself is made, but never for a process of a worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_79_the_shared_socket_serves_only_its_own_projects_listed_commands() {
    let host = Host::start(0o2775).await;
    host.seam.set(PIA, Some("pia"));
    let (status, folder) = host
        .shared("GET", "/api/v1/projects/app/folder", None, "")
        .await;
    assert_eq!(status, 200, "{folder}");
    for (method, path) in [
        ("GET", "/api/v1/projects/other/folder"),
        ("GET", "/api/v1/projects"),
        ("GET", "/api/v1/connections/usage"),
        ("GET", "/api/v1/daemon"),
        ("POST", "/api/v1/tokens"),
        ("GET", "/api/v1/projects/app/board"),
        ("POST", "/api/v1/projects/app/pause"),
        ("GET", "/api/v1/nothing-here"),
        ("PUT", "/api/v1/projects/app/record"),
        ("GET", "/api/v1/projects/other/revisions/r1/tree"),
        ("POST", "/api/v1/projects/app/revisions/r1/tree"),
        ("GET", "/api/v1/projects/app/revisions/r1/file"),
        ("GET", "/api/v1/projects/app/revisions/r1/tree/"),
        ("GET", "/api/v1/projects/app/revisions/r1/tree/notes.md"),
        ("GET", "/api/v1/projects/app/revisions/r1/treex"),
        ("GET", "/api/v1/projects/app/revisions/r1/tree/../file"),
        ("GET", "/api/v1/projects/app/revisions/r1/file?x=/tree"),
    ] {
        let (status, refused) = host.shared(method, path, None, "{}").await;
        assert_eq!(
            (status, code(&refused)),
            (403, "shared_command_refused"),
            "{method} {path}"
        );
    }
    let (status, _) = host
        .shared("HEAD", "/api/v1/projects/app/revisions/r1/tree", None, "")
        .await;
    assert_eq!(status, 403, "HEAD on the tree of a revision");

    let stream = UnixStream::connect(host.shared_socket()).await.unwrap();
    let (read, mut write) = stream.into_split();
    let hello = json!({"fold": PROTOCOL_VERSION, "cwd": host.root, "pid": 4242, "agent": "web"});
    write
        .write_all(format!("{hello}\n").as_bytes())
        .await
        .unwrap();
    let mut line = String::new();
    tokio::time::timeout(WAIT, BufReader::new(read).read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    let answer: Answer = serde_json::from_str(&line).unwrap();
    assert!(!answer.ok);
    assert_eq!(answer.error.unwrap().code, "shared_command_refused");

    let links = "/api/v1/sign-in-links";
    let (status, refused) = host.shared("POST", links, Some("omar"), "").await;
    assert_eq!((status, code(&refused)), (403, "shared_command_refused"));
    let (status, link) = host.shared("POST", links, None, "").await;
    assert_eq!(status, 201, "{link}");
    let (status, link) = host.shared("POST", links, Some("pia"), "").await;
    assert_eq!(status, 201, "{link}");

    host.become_a_worker().await;
    let (status, refused) = host.shared("POST", links, None, "").await;
    assert_eq!((status, code(&refused)), (403, "worker_peer_refused"));
    host.daemon.shutdown().await;
}

/// Acceptance 79: a process of the owner's personal main session never decides as a human on the shared socket either, and still reads there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_79_a_personal_main_session_decides_nothing_on_the_shared_socket() {
    let host = Host::start(0o2775).await;
    host.seam.set(PIA, Some("pia"));
    let links = "/api/v1/sign-in-links";
    let (status, link) = host.shared("POST", links, None, "").await;
    assert_eq!(status, 201, "{link}");

    host.become_a_main_session().await;
    let (status, refused) = host.shared("POST", links, None, "").await;
    assert_eq!((status, code(&refused)), (403, "main_session_peer_refused"));
    let (status, folder) = host
        .shared("GET", "/api/v1/projects/app/folder", None, "")
        .await;
    assert_eq!(status, 200, "{folder}");
    host.daemon.shutdown().await;
}

/// Acceptance 79: a group-shared project's `.fold/` is setgid and often has a default ACL for the group, which a new folder inherits. The daemon still opens the shared socket, mode 0660 with the folder's group, and no ACL entry gives another user or group access to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_79_a_setgid_fold_folder_with_a_default_acl_gets_the_shared_socket() {
    let own = rustix::process::getuid().as_raw();
    let mut acl = false;
    let host = Host::start_with(0o775, own, |fold| {
        std::fs::set_permissions(fold, std::fs::Permissions::from_mode(0o2775)).unwrap();
        acl = std::process::Command::new("setfacl")
            .args([
                "-d",
                "-m",
                &format!("g:{}:rwx", rustix::process::getgid().as_raw()),
            ])
            .arg(fold)
            .status()
            .is_ok_and(|status| status.success());
    })
    .await;
    if !acl {
        eprintln!(
            "setfacl is missing or the file system has no ACLs: the default ACL part of this test is skipped"
        );
    }
    let fold = host.root.join(".fold");
    assert_eq!(mode(&fold) & 0o2000, 0o2000, ".fold/ keeps its setgid bit");
    let (status, state) = host
        .owner("GET", "/api/v1/projects/app/shared-socket", "")
        .await;
    assert_eq!((status, &state), (200, &json!({"state": "serving"})));
    let socket = host.shared_socket();
    let meta = std::fs::symlink_metadata(&socket).unwrap();
    assert_eq!(meta.permissions().mode() & 0o7777, 0o660);
    assert_eq!(meta.gid(), std::fs::metadata(&host.root).unwrap().gid());
    assert!(
        !fold.join(".sk").exists(),
        "the private bind folder is gone"
    );
    if acl {
        assert_eq!(
            rustix::fs::lgetxattr(&socket, "system.posix_acl_access", &mut [0_u8; 0]),
            Err(rustix::io::Errno::NODATA),
            "the socket has no ACL entries"
        );
    }
    host.seam.set(PIA, Some("pia"));
    let (status, named) = host.shared("GET", "/api/v1/shared-project", None, "").await;
    assert_eq!(status, 200, "{named}");
    host.daemon.shutdown().await;
}

/// Acceptance 79: a folder without group write gets no shared socket, and a shared project's socket goes away when the daemon stops.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_79_no_socket_without_group_write_and_none_after_the_stop() {
    let private = Host::start(0o755).await;
    assert!(!private.shared_socket().exists());
    let (status, state) = private
        .owner("GET", "/api/v1/projects/app/shared-socket", "")
        .await;
    assert_eq!((status, &state), (200, &json!({"state": "not_shared"})));
    private.daemon.shutdown().await;

    let shared = Host::start(0o775).await;
    let socket = shared.shared_socket();
    assert!(socket.exists());
    shared.daemon.shutdown().await;
    assert!(!socket.exists(), "the stop removes the shared socket");
}

/// Acceptance 79: on a platform other than Linux a shared folder gets no socket, because the inherited ACL entries of a new file there cannot be removed. The state route says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_79_a_shared_folder_gets_no_socket_on_a_platform_other_than_linux() {
    let host = Host::start(0o775).await;
    let handle = host.handle();
    handle.shared_socket.close().await;
    assert!(!host.shared_socket().exists());
    fold_daemon::shared_socket::open_on(host.daemon.state(), &handle, false).await;
    assert!(!host.shared_socket().exists());
    assert!(!host.root.join(".fold").join(".sk").exists());
    let (status, state) = host
        .owner("GET", "/api/v1/projects/app/shared-socket", "")
        .await;
    assert_eq!((status, &state), (200, &json!({"state": "unsupported"})));
    fold_daemon::shared_socket::open_on(host.daemon.state(), &handle, true).await;
    assert!(host.shared_socket().exists());
    host.daemon.shutdown().await;
}

/// Acceptance 79: a daemon never opens a project whose database another user owns, so a second user's daemon cannot take over the project it reaches through the group.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_79_a_database_of_another_user_is_not_opened() {
    let own = rustix::process::getuid().as_raw();
    let host = Host::start_as(0o775, own + 1).await;
    assert!(matches!(
        host.daemon.state().projects.slot("app"),
        Some(Slot::Unavailable)
    ));
    assert!(!host.shared_socket().exists());
    let (status, refused) = host.owner("GET", "/api/v1/projects/app/folder", "").await;
    assert_eq!(
        (status, code(&refused)),
        (403, "project_owned_by_other_user"),
        "{refused}"
    );
    assert_eq!(refused["error"]["details"]["database_uid"], own);
    host.daemon.shutdown().await;
}
