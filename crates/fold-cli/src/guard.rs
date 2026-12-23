use std::path::{Component, Path, PathBuf};

use fold_core::policy::{self, Starter};
use fold_core::{ProjectPaths, codes};
use fold_vcs::paths::RepoPath;
use serde_json::{Value, json};

use crate::init::project_root_at_or_above;
use crate::shared_project::{self, SharedError, SharedProject};

/// The daemon route that answers whether an agent may edit a review checkout, with the body that [`checkout_answer`] builds.
pub(crate) const EDIT_ROUTE: &str = "/api/v1/hooks/edit";

/// What a tool of an agent's session asks to do. Every runtime that gives an agent file and shell tools describes the call this way, so each refused operation gets the same reason whichever runtime runs the session.
pub(crate) enum Operation<'a> {
    /// A file tool writes the file at this path, absolute or relative to the request's `cwd`.
    Write(&'a Path),
    /// A shell tool runs this command.
    Shell(&'a str),
}

/// One tool call to judge.
pub(crate) struct Request<'a> {
    /// The folder the tool call runs in.
    pub(crate) cwd: &'a Path,
    /// The start folder of the session's worker. fold gives one to every worker it supervises except the main agent, so `None` is the main agent (see [`starter_of`]).
    pub(crate) start: Option<&'a Path>,
    pub(crate) operation: Operation<'a>,
}

/// The reason fold refuses `request`, or `None` when the call may run. `ask` gives the daemon's answer for a review checkout: `None` when the session may edit there, else the reason it may not. A daemon that cannot answer refuses the edit too, since only the daemon knows whose checkout it is. A shell command is judged only for a worker with a start folder.
pub(crate) fn decide(
    request: &Request<'_>,
    ask: impl FnOnce(&Path, &str) -> Result<Option<String>, String>,
) -> Option<String> {
    let file = match request.operation {
        Operation::Shell(command) => {
            return request
                .start
                .and_then(|start| shell_guard(request.cwd, command, start));
        }
        Operation::Write(file) => file,
    };
    match edit_guard(request.cwd, file) {
        EditGuard::Allow => None,
        EditGuard::Deny(reason) => Some(reason),
        EditGuard::Shared(path) => Some(format!(
            "{path} is a shared file of the project folder, and no edit tool changes it: {}.",
            shared_step(&starter_of(request.start))
        )),
        EditGuard::AskDaemon { root, workspace } => match ask(&root, &workspace) {
            Ok(answer) => answer,
            Err(code) => Some(format!(
                "fold could not check that this review checkout is yours ({code}); try the edit again once the fold daemon runs"
            )),
        },
    }
}

/// The owner's account name when another user owns the project of a hook, as [`shared_project::locate_as`] found it, whether the owner shares the project or fld refuses its socket. A hook there reaches no daemon, since the caller's own daemon refuses the project and the owner's runs no agent session for the caller.
pub(crate) fn other_owner(located: Result<Option<SharedProject>, SharedError>) -> Option<String> {
    match located {
        Ok(None) => None,
        Ok(Some(shared)) => Some(shared.owner),
        Err(error) => Some(error.owner().to_owned()),
    }
}

/// What a hook tells a session in a project that another user owns.
pub(crate) fn owner_line(owner: &str) -> String {
    format!("Only {owner}, who owns this fold project, runs agent sessions in it.")
}

/// Whether `agent` may edit the review checkout `workspace` of the project folder `root`, for the user `caller_uid`: `None` when it may, else the reason. `send` posts the body to [`EDIT_ROUTE`] of the caller's own daemon and gives its answer; in a project that another user owns it is never called and the reason is the line of [`owner_line`].
pub(crate) fn checkout_answer(
    root: &Path,
    workspace: &str,
    agent: &str,
    caller_uid: u32,
    send: impl FnOnce(&Value) -> Result<Value, String>,
) -> Result<Option<String>, String> {
    if let Some(owner) = other_owner(shared_project::locate_as(root, caller_uid)) {
        return Ok(Some(owner_line(&owner)));
    }
    let answer = send(&json!({
        "cwd": root.to_str().ok_or(codes::INVALID_REQUEST)?,
        "agent": agent,
        "workspace": workspace,
    }))?;
    match answer["allowed"].as_bool() {
        Some(true) => Ok(None),
        Some(false) => Ok(Some(
            answer["reason"]
                .as_str()
                .unwrap_or("fold refused the edit")
                .to_owned(),
        )),
        None => Err(codes::INTERNAL_ERROR.to_owned()),
    }
}

/// What the edit guard decides for one file before it asks the daemon anything.
#[derive(Debug, PartialEq, Eq)]
enum EditGuard {
    Allow,
    Deny(String),
    /// The file is the shared path `Shared.0` of the project or lies inside it, in the project folder or through a workspace's link.
    Shared(String),
    /// The file is in the review checkout `workspace`, a path relative to the project folder `root`; only the daemon knows whose it is.
    AskDaemon {
        root: PathBuf,
        workspace: String,
    },
}

/// The batch checkouts' directories start with this below `.fold/ws/`; every other `review-` directory is the checkout of one proposal.
const BATCH_CHECKOUT_PREFIX: &str = "review-rb-";

/// The standing of the session a guard judges. A hook judges only a session whose agent fold named (`FOLD_AGENT`), and fold gives every worker it supervises a start folder except the main agent, so a session without one is the main agent that `fld claude` starts or the supervised main. The shared-file policy refuses every worker with a start folder alike, so each counts as a short-lived worker.
fn starter_of(start: Option<&Path>) -> Starter {
    if start.is_some() {
        Starter::ShortLived
    } else {
        Starter::MainAgent
    }
}

/// The step that a refusal of a change to a shared path names for `starter`, chosen by the shared-file policy: the main agent, which it admits, calls `change_shared_file`; every other actor gets the policy's hint.
fn shared_step(starter: &Starter) -> String {
    match policy::can_change_shared_file(starter) {
        Ok(()) => "call change_shared_file to change it".to_owned(),
        Err(denied) => format!("{}, and name the path and the change", denied.hint()),
    }
}

/// What the guard decides for `file`. Inside the fold project that holds `cwd`, an agent changes files only inside one workspace below `.fold/ws/`: the project folder is main, which changes only through integration, and the rest of `.fold/` is fold's data. A shared path of the project, or a path inside a shared folder, is refused with its own step (see [`shared_step`]). A review checkout of one proposal is edited only by the reviewer it belongs to, which the daemon decides, and a batch checkout never, because its files mix every member's work and never become a version. A path outside the project is left to Claude Code's own rules. `..` and the symlinks of the folders that exist are resolved first, so neither leads into or out of a workspace unseen.
fn edit_guard(cwd: &Path, file: &Path) -> EditGuard {
    let Some((root, inside)) = std::fs::canonicalize(cwd).ok().and_then(|cwd| {
        let root = project_root_at_or_above(&cwd)?;
        let target = resolve(&cwd.join(file));
        let inside = target.strip_prefix(&root).ok()?.to_path_buf();
        Some((root, inside))
    }) else {
        return EditGuard::Allow;
    };
    let below = inside
        .strip_prefix(fold_core::layout::WS_DIR)
        .ok()
        .filter(|below| below.components().count() >= 2);
    let Some(dir) = below
        .and_then(|below| below.components().next())
        .and_then(|first| first.as_os_str().to_str())
    else {
        if let Some(path) = shared_path_of(&root, &root.join(&inside)) {
            return EditGuard::Shared(path);
        }
        return EditGuard::Deny(
            "the project folder is fold main and changes only through integration; edit the file in your own workspace under .fold/ws/".to_owned(),
        );
    };
    if dir.starts_with(BATCH_CHECKOUT_PREFIX) {
        return EditGuard::Deny(
            "a batch checkout mixes every member and never becomes a version; call create_review_checkout for the member you fix and edit there".to_owned(),
        );
    }
    if dir.starts_with("review-") {
        return EditGuard::AskDaemon {
            root,
            workspace: format!("{}/{dir}", fold_core::layout::WS_DIR),
        };
    }
    EditGuard::Allow
}

/// The reason to refuse a shell command that would run in `cwd`, for a worker whose start folder is `start`; `None` lets it run. In its own project a worker's shell runs only in its start folder or in a directory below `.fold/ws/<workspace>/`, so a relative path of the command without `..` never lands in the project folder or in fold's data; the start folder lies inside the project folder, so a path with `..`, or a command that changes into the project folder from the start folder, still reaches it. A command that starts with `cd` into such a directory followed by `&&` runs there, which lets a shell that ended up elsewhere move back. Both paths are followed to their real paths first, so a symbolic link into the project folder counts as the project folder. A `cwd` outside the project is left to Claude Code's own rules. Where a command may run, it is refused still when it names a shared path as a write target in a common form (see [`shared_write`]); every other path it names is left to the worker, so only Claude Code's sandbox can refuse every write.
fn shell_guard(cwd: &Path, command: &str, start: &Path) -> Option<String> {
    let start = std::fs::canonicalize(start).ok()?;
    let root = project_root_at_or_above(&start)?;
    let cwd = std::fs::canonicalize(cwd).ok()?;
    let allowed = |dir: &Path| {
        !dir.starts_with(&root)
            || dir.starts_with(&start)
            || dir
                .strip_prefix(&root)
                .ok()
                .and_then(|inside| inside.strip_prefix(fold_core::layout::WS_DIR).ok())
                .is_some_and(|below| below.components().next().is_some())
    };
    let moves_back = || {
        leading_cd(command)
            .and_then(|target| std::fs::canonicalize(cwd.join(target)).ok())
            .is_some_and(|target| target.starts_with(&root) && allowed(&target))
    };
    if allowed(&cwd) || moves_back() {
        return shared_write(&root, &cwd, command).map(|path| {
            format!(
                "this command writes to {path}, a shared file of the project folder that your workspace links to; workers only read shared files, and a change there cannot be undone: {}.",
                shared_step(&Starter::ShortLived)
            )
        });
    }
    Some(format!(
        "fold runs your shell commands only in your workspace under .fold/ws/ or in your start folder {}: the project folder is fold main and changes only through integration. Run the command again as cd '<absolute path of your workspace>' && <command>.",
        start.display()
    ))
}

/// The shared path of the project at `root` that `command`, run in `cwd`, names as a write target in one of the forms [`crate::shell_targets::write_targets`] reads, through a workspace's link or by its path in the project folder. A net for the common mistakes, not a boundary.
fn shared_write(root: &Path, cwd: &Path, command: &str) -> Option<String> {
    let shared = shared_paths(root);
    if shared.is_empty() {
        return None;
    }
    crate::shell_targets::write_targets(command)
        .into_iter()
        .find_map(|(dir, target)| {
            let base = dir.map_or_else(|| cwd.to_path_buf(), |dir| cwd.join(dir));
            shared_path_in(root, &shared, &resolve(&base.join(target)))
        })
}

/// The shared paths of the project at `root`; none when the list cannot be read.
fn shared_paths(root: &Path) -> Vec<RepoPath> {
    fold_vcs::shared::read_shared(&ProjectPaths::new(root).fold_dir()).unwrap_or_default()
}

/// The shared path of `shared` that the resolved path `real` is or lies inside.
fn shared_path_in(root: &Path, shared: &[RepoPath], real: &Path) -> Option<String> {
    shared
        .iter()
        .find(|path| real.starts_with(root.join(path.to_string())))
        .map(ToString::to_string)
}

/// The shared path of the project at `root` that the resolved path `real` is or lies inside.
fn shared_path_of(root: &Path, real: &Path) -> Option<String> {
    shared_path_in(root, &shared_paths(root), real)
}

/// The folder of a command that starts with `cd <folder>`, alone or followed by `&&`: one word, bare or in quotes, that holds no expansion, so the folder is the one the shell goes to. `None` for every other command.
fn leading_cd(command: &str) -> Option<&str> {
    let rest = command.trim_start().strip_prefix("cd")?;
    let rest = rest.strip_prefix([' ', '\t'])?.trim_start();
    let (folder, after) = match rest.chars().next()? {
        quote @ ('\'' | '"') => {
            let end = rest[1..].find(quote)? + 1;
            let folder = &rest[1..end];
            if quote == '"' && folder.contains(['$', '`', '\\']) {
                return None;
            }
            (folder, &rest[end + 1..])
        }
        _ => {
            let end = rest
                .find(|c: char| c.is_whitespace() || "&;|<>()".contains(c))
                .unwrap_or(rest.len());
            let folder = &rest[..end];
            if folder.contains(['$', '`', '\\', '\'', '"', '*', '?', '[', '{', '~']) {
                return None;
            }
            (folder, &rest[end..])
        }
    };
    let after = after.trim_start();
    (!folder.is_empty() && (after.is_empty() || after.starts_with("&&"))).then_some(folder)
}

/// `path` with `.` and `..` removed and its longest existing ancestor replaced by its canonical form. A `..` follows the symlinks before it, as the operating system does, so `link/..` is the parent of the link's target.
fn resolve(path: &Path) -> PathBuf {
    let mut lexical = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                if let Ok(canonical) = std::fs::canonicalize(&lexical) {
                    lexical = canonical;
                }
                lexical.pop();
            }
            Component::CurDir => {}
            other => lexical.push(other),
        }
    }
    let mut rest = Vec::new();
    let mut existing = lexical.as_path();
    loop {
        if let Ok(canonical) = std::fs::canonicalize(existing) {
            return rest
                .iter()
                .rev()
                .fold(canonical, |path, name| path.join(name));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                existing = parent;
            }
            _ => return lexical,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    /// The local refusal alone, a shared path by its name: a review checkout that the daemon would decide counts as not refused here.
    fn edit_refusal(cwd: &Path, file: &Path) -> Option<String> {
        match edit_guard(cwd, file) {
            EditGuard::Deny(reason) | EditGuard::Shared(reason) => Some(reason),
            EditGuard::Allow | EditGuard::AskDaemon { .. } => None,
        }
    }

    #[test]
    fn an_agent_edits_only_inside_a_workspace_of_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        std::fs::create_dir_all(root.join(".fold/ws/t-1/src")).unwrap();
        std::fs::write(root.join(".fold/fold.db"), "").unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        symlink(root.join("src"), root.join(".fold/ws/t-1/escape")).unwrap();
        let refused = |cwd: &Path, file: &str| edit_refusal(cwd, Path::new(file)).is_some();

        for allowed in [
            ".fold/ws/t-1/src/lib.rs",
            ".fold/ws/t-1/new/deep/file.rs",
            "./.fold/ws/t-1/x",
        ] {
            assert!(!refused(&root, allowed), "{allowed}");
        }
        for denied in [
            "src/lib.rs",
            "README.md",
            ".gitignore",
            ".git/config",
            ".claude/settings.json",
            ".fold/config.toml",
            ".fold/ws/loose.txt",
            ".fold/ws/t-1/../../config.toml",
            ".fold/ws/t-1/escape/lib.rs",
        ] {
            assert!(refused(&root, denied), "{denied}");
        }
        let absolute = root.join("src/lib.rs");
        assert!(refused(&root, absolute.to_str().unwrap()));
        // From inside a workspace the project is the same, and a path outside it is Claude Code's to decide.
        let workspace = root.join(".fold/ws/t-1");
        assert!(!refused(&workspace, "src/lib.rs"));
        assert!(refused(&workspace, "../../../src/lib.rs"));
        assert!(!refused(
            &root,
            dir.path().join("elsewhere.txt").to_str().unwrap()
        ));
        assert!(!refused(dir.path(), "app/src/lib.rs"));
        assert!(!refused(&dir.path().join("missing"), "x"));
    }

    #[test]
    fn dot_dot_follows_the_symlink_before_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        std::fs::create_dir_all(root.join(".fold/ws/t-1")).unwrap();
        std::fs::write(root.join(".fold/fold.db"), "").unwrap();
        std::fs::write(root.join("README.md"), "").unwrap();
        // `link` leads to a folder below the project folder, so `link/..` is the project folder.
        let below = root.join("sub/deeper");
        std::fs::create_dir_all(&below).unwrap();
        symlink(&below, root.join(".fold/ws/t-1/link")).unwrap();
        let outside = dir.path().join("outside/deep");
        std::fs::create_dir_all(&outside).unwrap();
        symlink(&outside, root.join(".fold/ws/t-1/away")).unwrap();
        let workspace = root.join(".fold/ws/t-1");

        // Lexically `link/../README.md` is inside the workspace; the operating system writes to `sub/README.md` of main.
        assert!(edit_refusal(&workspace, Path::new("link/../README.md")).is_some());
        assert!(edit_refusal(&workspace, Path::new("link/../../README.md")).is_some());
        // Lexically `inner/../../x` leaves the workspace; really `inner` is two levels down and the file stays in it.
        std::fs::create_dir_all(workspace.join("a/b")).unwrap();
        symlink(workspace.join("a/b"), workspace.join("inner")).unwrap();
        assert!(edit_refusal(&workspace, Path::new("inner/../../x")).is_none());
        assert!(edit_refusal(&root, Path::new(".fold/ws/t-1/link/../../README.md")).is_some());
        // `away/..` leaves the project; Claude Code's own rules decide there.
        assert!(edit_refusal(&workspace, Path::new("away/../x")).is_none());
        // `sub/..` is a plain folder inside main.
        assert!(edit_refusal(&root, Path::new("sub/../README.md")).is_some());
    }

    #[test]
    fn a_review_checkout_is_the_daemons_to_decide_and_a_batch_checkout_is_never_edited() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        for ws in ["review-p-1", "review-p-1-2", "review-rb-2", "t-1"] {
            std::fs::create_dir_all(root.join(".fold/ws").join(ws)).unwrap();
        }
        std::fs::write(root.join(".fold/fold.db"), "").unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let checkout = root.join(".fold/ws/review-p-1");

        for (cwd, file, workspace) in [
            (
                &root,
                ".fold/ws/review-p-1/src/lib.rs",
                ".fold/ws/review-p-1",
            ),
            (
                &root,
                ".fold/ws/review-p-1-2/new/file.rs",
                ".fold/ws/review-p-1-2",
            ),
            (&checkout, "src/lib.rs", ".fold/ws/review-p-1"),
        ] {
            assert_eq!(
                edit_guard(cwd, Path::new(file)),
                EditGuard::AskDaemon {
                    root: root.clone(),
                    workspace: workspace.to_owned()
                },
                "{file}"
            );
        }
        assert!(matches!(
            edit_guard(&root, Path::new(".fold/ws/review-rb-2/src/lib.rs")),
            EditGuard::Deny(reason) if reason.contains("create_review_checkout")
        ));
        assert_eq!(
            edit_guard(&root, Path::new(".fold/ws/t-1/src/lib.rs")),
            EditGuard::Allow
        );
        assert!(matches!(
            edit_guard(&checkout, Path::new("../../../src/lib.rs")),
            EditGuard::Deny(_)
        ));
    }

    #[test]
    fn a_confined_worker_runs_shell_commands_only_in_a_workspace_or_its_start_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        let start = root.join(".fold/workers/web-worker/start");
        for folder in [".fold/ws/t-1/src", ".fold/ws/review-rb-2", "src", "design"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        std::fs::create_dir_all(&start).unwrap();
        std::fs::write(root.join(".fold/fold.db"), "").unwrap();
        // A link in a workspace that leads into the project folder, as a shared reference folder is.
        symlink(root.join("design"), root.join(".fold/ws/t-1/design")).unwrap();
        let workspace = root.join(".fold/ws/t-1");
        let refused = |cwd: &Path, command: &str| shell_guard(cwd, command, &start).is_some();

        for cwd in [
            start.clone(),
            workspace.clone(),
            workspace.join("src"),
            root.join(".fold/ws/review-rb-2"),
            dir.path().to_path_buf(),
        ] {
            assert!(!refused(&cwd, "touch x"), "{}", cwd.display());
        }
        for cwd in [
            root.clone(),
            root.join("src"),
            root.join(".fold"),
            root.join(".fold/ws"),
            root.join(".fold/workers/web-worker"),
            workspace.join("design"),
        ] {
            assert!(refused(&cwd, "touch x"), "{}", cwd.display());
        }
        let back = format!("cd '{}' && touch x", workspace.display());
        assert!(!refused(&root, &back));
        assert!(!refused(&root, &format!("cd {}", workspace.display())));
        assert!(!refused(&root, "cd .fold/ws/t-1 && cargo test"));
        assert!(!refused(&root, "cd \".fold/ws/t-1/src\" && ls"));
        for command in [
            format!("cd '{}'; touch x", workspace.display()),
            format!("cd '{}' || touch x", workspace.display()),
            "cd src && touch x".to_owned(),
            "cd $HOME && touch x".to_owned(),
            "cd \"$WS\" && touch x".to_owned(),
            "cd .fold/ws/t-1/design && touch x".to_owned(),
            "cdx .fold/ws/t-1".to_owned(),
            "cd".to_owned(),
            "touch x".to_owned(),
        ] {
            assert!(refused(&root, &command), "{command}");
        }
        let reason = shell_guard(&root, "touch x", &start).unwrap();
        assert!(reason.contains(".fold/workers/web-worker/start"));
    }

    #[test]
    fn an_edit_through_a_shared_link_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        std::fs::create_dir_all(root.join(".fold/ws/t-1")).unwrap();
        std::fs::create_dir_all(root.join("design")).unwrap();
        std::fs::write(root.join("design/home.pen"), "pen").unwrap();
        std::fs::write(root.join(".fold/fold.db"), "").unwrap();
        // The link fold makes for a shared folder: its absolute target in the project folder.
        symlink(root.join("design"), root.join(".fold/ws/t-1/design")).unwrap();
        let workspace = root.join(".fold/ws/t-1");
        for file in ["design/home.pen", "design/new.pen"] {
            assert!(
                edit_refusal(&workspace, Path::new(file)).is_some(),
                "{file}"
            );
        }
        // A shell command started inside the linked folder runs in the project folder.
        let start = root.join(".fold/workers/web-worker/start");
        std::fs::create_dir_all(&start).unwrap();
        assert!(shell_guard(&workspace.join("design"), "touch x", &start).is_some());
        assert!(shell_guard(&workspace, "cat design/home.pen", &start).is_none());
    }

    #[test]
    fn the_shared_step_follows_the_shared_file_policy_for_each_actor() {
        let refused = shared_step(&Starter::ShortLived);
        assert!(refused.contains("send_message"), "{refused}");
        // Every actor that the policy refuses gets the same step; the hook can tell only a start folder from none.
        for starter in [
            Starter::AreaLead(fold_core::AreaName::parse("web").unwrap()),
            Starter::ReviewLead,
            Starter::Unsupervised,
        ] {
            assert_eq!(shared_step(&starter), refused);
        }
        assert_eq!(starter_of(Some(Path::new("/start"))), Starter::ShortLived);
        assert_eq!(starter_of(None), Starter::MainAgent);
        assert_eq!(
            shared_step(&Starter::MainAgent),
            "call change_shared_file to change it"
        );
        assert_eq!(
            shared_step(&Starter::Human),
            shared_step(&Starter::MainAgent)
        );
    }

    #[test]
    fn only_a_shared_path_or_a_path_inside_it_gets_the_shared_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("app");
        let workspace = root.join(".fold/ws/t-1");
        for folder in [&workspace, &root.join("data"), &root.join("database")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(root.join(".fold/fold.db"), "").unwrap();
        std::fs::write(root.join(".fold/shared"), "data\n").unwrap();
        symlink(root.join("data"), workspace.join("data")).unwrap();
        // A link of the workspace's own into a folder of main that is not shared.
        symlink(root.join("database"), workspace.join("escape")).unwrap();
        assert_eq!(
            edit_guard(&workspace, Path::new("data/rows.csv")),
            EditGuard::Shared("data".to_owned())
        );
        // Whole segments: `database` is not inside `data`.
        for (cwd, file) in [(&root, "database/x"), (&workspace, "escape/x")] {
            assert!(
                matches!(edit_guard(cwd, Path::new(file)), EditGuard::Deny(_)),
                "{file}"
            );
        }
    }

    #[test]
    fn a_shell_command_that_writes_to_a_shared_path_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("app");
        let workspace = root.join(".fold/ws/t-1");
        let start = root.join(".fold/workers/web-worker/start");
        for folder in [&workspace, &start, &root.join("design")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(root.join(".fold/fold.db"), "").unwrap();
        std::fs::write(root.join(".fold/shared"), "design\n").unwrap();
        symlink(root.join("design"), workspace.join("design")).unwrap();
        let ws = workspace.display().to_string();
        for command in [
            "echo x > design/home.pen".to_owned(),
            "rm -rf design".to_owned(),
            "sed -i s/a/b/ design/notes.md".to_owned(),
            "mv design/home.pen src/home.pen".to_owned(),
            format!("echo x >> {}/design/a.md", root.display()),
            format!("cd '{ws}' && touch design/new.pen"),
        ] {
            let cwd = if command.starts_with("cd") {
                &start
            } else {
                &workspace
            };
            let reason = shell_guard(cwd, &command, &start);
            assert!(
                reason
                    .as_deref()
                    .is_some_and(|text| text.contains("design")),
                "{command}"
            );
        }
        for command in [
            "cat design/home.pen",
            "cp design/home.pen src/home.pen",
            "echo x > src/a.md",
        ] {
            assert_eq!(shell_guard(&workspace, command, &start), None, "{command}");
        }
        // The shell guard gives a worker the step of the shared-file policy.
        let reason = shell_guard(&workspace, "echo x > design/a.md", &start).unwrap();
        assert!(reason.contains(&shared_step(&starter_of(Some(&start)))));
    }
}
