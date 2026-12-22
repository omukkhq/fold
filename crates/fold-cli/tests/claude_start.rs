#![cfg(test)]

use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;

use fold_cli::claude_files::{
    MAIN_SKILL_FILE, SETTINGS_FILE, SKILL_FILES, SKILL_TEXTS, role_fingerprint,
};
use fold_cli::claude_user::{self, UserFiles};
use fold_cli::main_reload::{Current, main_hooks};
use fold_core::roles::{Role, reload_note};
use fold_core::{AgentName, ProjectPaths};
use fold_daemon::mcp::tool_schema_hashes;
use tokio::io::AsyncReadExt;

use crate::common::{DaemonGuard, Host, adapter, daemons, feed, list_agents};

/// A stand-in for the user's `claude` at the front of `PATH`: `--version` prints the version in `$HOME/claude-version`, else 2.1.351, one below the first that takes `--effort`; otherwise it prints its arguments, its working directory and the fold variables, one per line, `FOLD_KEEP_OTHERS` only when it is set. Like Claude Code, it keeps an empty transcript `<id>.jsonl` for the session in `projects/<working directory with - for every other character than a letter or digit>` of `CLAUDE_CONFIG_DIR` or `$HOME/.claude`, with a fixed id when no `--session-id` names it.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
if [ "$1" = --version ]; then
  if [ -f "$HOME/claude-version" ]; then cat "$HOME/claude-version"; else echo '2.1.351 (Claude Code)'; fi
  exit 0
fi
for arg in "$@"; do printf 'arg %s\n' "$arg"; done
printf 'cwd %s\n' "$(pwd -P)"
printf 'FOLD_AGENT=%s\n' "$FOLD_AGENT"
printf 'FOLD_AGENT_TAGS=%s\n' "$FOLD_AGENT_TAGS"
if [ -n "${FOLD_KEEP_OTHERS:-}" ]; then printf 'FOLD_KEEP_OTHERS=%s\n' "$FOLD_KEEP_OTHERS"; fi
session=99999999-9999-4999-8999-999999999999
while [ $# -gt 0 ]; do
  case "$1" in --session-id|--resume) session="$2" ;; esac
  shift
done
folder="${CLAUDE_CONFIG_DIR:-$HOME/.claude}/projects/$(pwd -P | sed 's/[^a-zA-Z0-9]/-/g')"
mkdir -p "$folder" && : > "$folder/$session.jsonl"
"#;

/// The session id a user's own `claude`, started without fld, gets from [`FAKE_CLAUDE`].
const OUTSIDE_SESSION: &str = "99999999-9999-4999-8999-999999999999";

/// [`FAKE_CLAUDE`] in a `bin` folder of the host.
fn fake_claude_bin(host: &Host) -> PathBuf {
    let bin = host.dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let program = bin.join("claude");
    std::fs::write(&program, FAKE_CLAUDE).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

/// `fld <args>` in `cwd`, with the fake `claude` first on `PATH` and the human `ana`.
async fn fld(host: &Host, args: &[&str], cwd: &Path) -> Output {
    fld_with_config(host, args, cwd, None).await
}

/// [`fld`] with Claude Code's folder in `CLAUDE_CONFIG_DIR` when `config` names one.
async fn fld_with_config(host: &Host, args: &[&str], cwd: &Path, config: Option<&Path>) -> Output {
    let path = format!(
        "{}:{}",
        fake_claude_bin(host).display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut command = host.fold(args, cwd);
    command
        .env("PATH", path)
        .env("FOLD_HUMAN", "ana")
        .env_remove("FOLD_AGENT_TAGS")
        .env_remove("FOLD_KEEP_OTHERS")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CLAUDE_CODE_PROJECT_DIR_NAME");
    if let Some(config) = config {
        command.env("CLAUDE_CONFIG_DIR", config);
    }
    command.output().await.unwrap()
}

/// `fld claude` with `args`.
async fn fld_claude(host: &Host, args: &[&str], cwd: &Path) -> Output {
    let mut all = vec!["claude"];
    all.extend_from_slice(args);
    fld(host, &all, cwd).await
}

/// Every argument the fake `claude` got.
fn all_args(output: &Output) -> Vec<&str> {
    assert!(output.status.success(), "{}", text(&output.stderr));
    text(&output.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("arg "))
        .collect()
}

/// The file the fake `claude` got as `--append-system-prompt-file`, when it got one.
fn prompt_arg(output: &Output) -> Option<&str> {
    let args = all_args(output);
    let at = args
        .iter()
        .position(|arg| *arg == "--append-system-prompt-file")?;
    args.get(at + 1).copied()
}

/// The arguments the fake `claude` got other than the main agent prompt, which [`prompt_arg`] reads, and the flags that give a user without the user setup its server, permission and hooks.
fn claude_args(output: &Output) -> Vec<&str> {
    let mut args = all_args(output);
    for flag in ["--append-system-prompt-file", "--mcp-config", "--settings"] {
        if let Some(at) = args.iter().position(|arg| *arg == flag) {
            args.drain(at..at + 2);
        }
    }
    args
}

/// The value the fake `claude` got for `flag`.
fn flag_arg<'a>(output: &'a Output, flag: &str) -> Option<&'a str> {
    let args = all_args(output);
    let at = args.iter().position(|arg| *arg == flag)?;
    args.get(at + 1).copied()
}

/// Claude Code's user files below the host's `HOME`.
fn user_files(host: &Host) -> UserFiles {
    UserFiles::from_vars(|name| (name == "HOME").then(|| host.dir.path().as_os_str().to_owned()))
        .unwrap()
}

/// The main session id that fold recorded for the agent `main` of the project.
fn recorded(host: &Host) -> String {
    recorded_for(host, "main")
}

/// The main session id that fold recorded for the agent `name` of the project.
fn recorded_for(host: &Host, name: &str) -> String {
    let agent = AgentName::parse(name).unwrap();
    std::fs::read_to_string(ProjectPaths::new(&host.root).main_session(&agent))
        .unwrap()
        .trim()
        .to_owned()
}

/// The transcript the fake `claude` keeps for a session of the project in `$HOME/.claude`.
fn transcript(host: &Host, id: &str) -> PathBuf {
    transcript_in(&host.dir.path().join(".claude"), host, id)
}

/// The transcript the fake `claude` keeps for a session of the project in Claude Code's folder `config`.
fn transcript_in(config: &Path, host: &Host, id: &str) -> PathBuf {
    let folder: String = host
        .root
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    config
        .join("projects")
        .join(folder)
        .join(format!("{id}.jsonl"))
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

/// The `--settings` of a user who runs fold's hooks: the main agent's own hooks only.
fn only_main_hooks() -> String {
    serde_json::json!({"hooks": main_hooks()}).to_string()
}

/// The `--settings` of a user who lacks fold's settings: those of every fold session and the main agent's own hooks.
fn all_hooks() -> String {
    let mut settings = fold_core::layout::session_settings();
    if let (Some(hooks), serde_json::Value::Object(main)) =
        (settings["hooks"].as_object_mut(), main_hooks())
    {
        hooks.extend(main);
    }
    settings.to_string()
}

#[tokio::test]
async fn fld_claude_starts_the_daemon_and_runs_claude_as_the_main_agent_in_the_project_root() {
    let host = Host::new().await;
    let below = host.root.join("src");
    std::fs::create_dir_all(&below).unwrap();
    assert!(daemons(&host.default_socket()).is_empty());

    claude_user::add(&user_files(&host)).unwrap();
    let output = fld_claude(&host, &["--", "--model", "opus"], &below).await;
    let guard = DaemonGuard(daemons(&host.default_socket()));
    assert!(output.status.success(), "{}", text(&output.stderr));
    let session = recorded(&host);
    let prompt = ProjectPaths::new(&host.root).main_prompt_file();
    assert_eq!(
        text(&output.stdout),
        format!(
            "arg --settings\narg {}\narg --name\narg main\narg --session-id\narg {session}\narg --append-system-prompt-file\narg {}\narg --model\narg opus\ncwd {}\nFOLD_AGENT=main\nFOLD_AGENT_TAGS=main\n",
            only_main_hooks(),
            prompt.display(),
            host.root.display()
        )
    );
    assert_eq!(
        std::fs::read_to_string(&prompt).unwrap(),
        fold_core::main_prompt()
    );
    assert_eq!(guard.0.len(), 1, "fld claude started the daemon");
    // fld claude writes fold's skills and no Claude Code settings: every file below `.claude` is a skill file with the binary's text.
    let mut written = files_below(&host.root, Path::new(".claude"));
    written.sort();
    let mut skills: Vec<PathBuf> = SKILL_FILES.into_iter().map(PathBuf::from).collect();
    skills.sort();
    assert_eq!(written, skills, "fld claude writes no Claude Code settings");
    for (file, skill) in SKILL_FILES.into_iter().zip(SKILL_TEXTS) {
        assert_eq!(
            std::fs::read_to_string(host.root.join(file)).unwrap(),
            skill,
            "{file}"
        );
    }
    assert!(!host.root.join(SETTINGS_FILE).exists());
    assert!(!host.root.join(".claude/settings.local.json").exists());

    // The session's adapter inherits both variables and registers the main agent.
    let mut command = host.fold(&["mcp"], &host.root);
    command
        .env("FOLD_AGENT", "main")
        .env("FOLD_AGENT_TAGS", "main");
    let (client, mut child) = adapter(command).await;
    let agents = list_agents(&client).await;
    assert_eq!(agents["agents"][0]["name"], "main", "{agents}");
    assert_eq!(agents["agents"][0]["tags"], serde_json::json!(["main"]));
    client.cancel().await.unwrap();
    child.wait().await.unwrap();

    let again = fld_claude(&host, &[], &host.root).await;
    assert_eq!(
        claude_args(&again),
        ["--name", "main", "--resume", &session]
    );

    let other = fld_claude(&host, &["--name", "lead"], &host.root).await;
    assert_eq!(other.status.code(), Some(1));
    assert!(other.stdout.is_empty(), "claude did not run");
    let stderr = text(&other.stderr);
    assert!(
        stderr.contains("main_tag_denied: agent main is the main agent of this project\nhint: run `fld claude --name main` to continue as it"),
        "{stderr}"
    );
    guard.stop().await;
}

#[tokio::test]
async fn without_the_user_setup_fld_claude_names_the_command_and_gives_fold_by_flags() {
    let host = Host::new().await;
    let output = fld_claude(&host, &["--", "hello"], &host.root).await;
    let guard = DaemonGuard(daemons(&host.default_socket()));
    assert!(
        text(&output.stdout).starts_with(
            "fold is not in your Claude Code config; run fld setup --claude to add it\n"
        ),
        "{}",
        text(&output.stdout)
    );
    let files = user_files(&host);
    assert!(!files.config.exists() && !files.settings.exists());
    let mcp: serde_json::Value =
        serde_json::from_str(flag_arg(&output, "--mcp-config").unwrap()).unwrap();
    assert_eq!(
        mcp["mcpServers"]["fold"]["args"],
        serde_json::json!(["mcp"])
    );
    assert_eq!(mcp["mcpServers"]["fold"]["env"]["FOLD_AGENT"], "main");
    let settings: serde_json::Value =
        serde_json::from_str(flag_arg(&output, "--settings").unwrap()).unwrap();
    assert_eq!(settings.to_string(), all_hooks());
    let args = all_args(&output);
    assert_eq!(args[0], "--mcp-config");
    assert_eq!(args.last(), Some(&"hello"));

    // A user-scope fold server is not passed again; the settings the user lacks still are.
    std::fs::write(
        &files.config,
        r#"{"mcpServers": {"fold": {"type": "stdio", "command": "fld", "args": ["mcp"]}}}"#,
    )
    .unwrap();
    let server_only = fld_claude(&host, &[], &host.root).await;
    assert!(flag_arg(&server_only, "--mcp-config").is_none());
    assert_eq!(
        flag_arg(&server_only, "--settings"),
        Some(all_hooks().as_str())
    );

    claude_user::add(&files).unwrap();
    let set_up = fld_claude(&host, &[], &host.root).await;
    assert!(flag_arg(&set_up, "--mcp-config").is_none());
    assert_eq!(
        flag_arg(&set_up, "--settings"),
        Some(only_main_hooks().as_str()),
        "the main agent's own hooks come by flag all the same"
    );
    assert!(!text(&set_up.stdout).contains("fld setup --claude"));
    guard.stop().await;
}

#[tokio::test]
async fn fld_claude_resumes_the_main_session_fld_started_last_and_fld_new_starts_another() {
    let host = Host::new().await;
    // The user's own session, started without fld, is the newest of the folder but never resumed.
    let outside = std::process::Command::new(fake_claude_bin(&host).join("claude"))
        .current_dir(&host.root)
        .env("HOME", host.dir.path())
        .env_remove("CLAUDE_CONFIG_DIR")
        .output()
        .unwrap();
    assert!(outside.status.success());
    assert!(transcript(&host, OUTSIDE_SESSION).is_file());

    let first = fld_claude(&host, &[], &host.root).await;
    let guard = DaemonGuard(daemons(&host.default_socket()));
    let x = recorded(&host);
    assert_ne!(x, OUTSIDE_SESSION);
    assert_eq!(claude_args(&first), ["--name", "main", "--session-id", &x]);
    let resumed = fld_claude(&host, &["--", "--model", "opus"], &host.root).await;
    assert_eq!(
        claude_args(&resumed),
        ["--name", "main", "--resume", &x, "--model", "opus"]
    );

    let new = fld(&host, &["new"], &host.root).await;
    let y = recorded(&host);
    assert_ne!(y, x);
    assert_eq!(claude_args(&new), ["--name", "main", "--session-id", &y]);
    let resumed = fld_claude(&host, &[], &host.root).await;
    assert_eq!(claude_args(&resumed), ["--name", "main", "--resume", &y]);

    let new = fld(
        &host,
        &["new", "claude", "--", "--model", "opus"],
        &host.root,
    )
    .await;
    let z = recorded(&host);
    assert!(![&x, &y].contains(&&z));
    assert_eq!(
        claude_args(&new),
        ["--name", "main", "--session-id", &z, "--model", "opus"]
    );

    // Claude Code no longer has the session: a new one starts instead of a "No conversation found" error.
    std::fs::remove_file(transcript(&host, &z)).unwrap();
    let lost = fld_claude(&host, &[], &host.root).await;
    let w = recorded(&host);
    assert!(![&x, &y, &z].contains(&&w));
    assert_eq!(claude_args(&lost), ["--name", "main", "--session-id", &w]);
    let resumed = fld_claude(&host, &[], &host.root).await;
    assert_eq!(claude_args(&resumed), ["--name", "main", "--resume", &w]);

    let mut command = host.fold(&["mcp"], &host.root);
    command
        .env("FOLD_AGENT", "main")
        .env("FOLD_AGENT_TAGS", "main");
    let (client, mut child) = adapter(command).await;
    list_agents(&client).await;
    client.cancel().await.unwrap();
    child.wait().await.unwrap();
    let taken = fld(&host, &["new", "claude", "--name", "lead"], &host.root).await;
    assert_eq!(taken.status.code(), Some(1));
    assert!(taken.stdout.is_empty(), "claude did not run");
    assert!(text(&taken.stderr).contains("main_tag_denied"));
    assert_eq!(recorded(&host), w, "a refused start records nothing");
    guard.stop().await;
}

/// `fld hook <name>` of the agent `main` in the project root with `stdin`.
async fn main_hook(host: &Host, name: &str, stdin: &serde_json::Value) -> Output {
    run_main_hook(host.fold(&["hook", name], &host.root), stdin).await
}

/// The prompt hook of the window whose Claude Code inbox is `inbox`, in a local zone six hours east of UTC, so a time in its answer shows its zone.
async fn window_prompt(host: &Host, inbox: &Path, stdin: &serde_json::Value) -> Output {
    let mut command = host.fold(&["hook", "user-prompt-submit"], &host.root);
    command
        .env("CLAUDE_CODE_MESSAGING_SOCKET", inbox)
        .env("TZ", "XST-6");
    run_main_hook(command, stdin).await
}

/// The session-start hook after a `/clear` to the session `id`, in the window whose Claude Code inbox is `inbox`.
async fn window_clear(host: &Host, inbox: Option<&Path>, id: &str) -> Output {
    let mut command = host.fold(&["hook", "session-start"], &host.root);
    if let Some(inbox) = inbox {
        command
            .env("CLAUDE_CODE_MESSAGING_SOCKET", inbox)
            .env("CLAUDE_CODE_MESSAGING_TOKEN", "0123456789abcdef");
    }
    let stdin = serde_json::json!({"session_id": id, "cwd": host.root, "hook_event_name": "SessionStart", "source": "clear"});
    run_main_hook(command, &stdin).await
}

async fn run_main_hook(mut command: tokio::process::Command, stdin: &serde_json::Value) -> Output {
    command.env("FOLD_AGENT", "main");
    let mut child = command.spawn().unwrap();
    feed(&mut child, &stdin.to_string()).await;
    let output = child.wait_with_output().await.unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    output
}

#[tokio::test]
async fn a_main_session_that_an_older_fold_started_is_told_to_load_its_skill_until_it_does() {
    let host = Host::new().await;
    let first = fld_claude(&host, &[], &host.root).await;
    let guard = DaemonGuard(daemons(&host.default_socket()));
    let x = recorded(&host);
    assert_eq!(claude_args(&first), ["--name", "main", "--session-id", &x]);
    let record =
        ProjectPaths::new(&host.root).main_session_fingerprint(&AgentName::parse("main").unwrap());
    let fingerprint = role_fingerprint(Role::Main);
    let tools = tool_schema_hashes();
    let current = Current {
        fingerprint: &fingerprint,
        tools: &tools,
    }
    .loaded_by(&x)
    .render();
    assert_eq!(std::fs::read_to_string(&record).unwrap(), current);
    let same = fld_claude(&host, &[], &host.root).await;
    assert_eq!(claude_args(&same), ["--name", "main", "--resume", &x]);

    let note = reload_note(Role::Main, None);
    let older = format!("{x} 0000000000000000\n");
    std::fs::write(&record, &older).unwrap();
    let updated = fld_claude(&host, &[], &host.root).await;
    assert_eq!(
        claude_args(&updated),
        ["--name", "main", "--resume", &x, note.as_str()],
        "the note is the session's first message"
    );
    let settings: serde_json::Value =
        serde_json::from_str(flag_arg(&updated, "--settings").unwrap()).unwrap();
    claude_user::add(&user_files(&host)).unwrap();
    let own_settings = fld_claude(&host, &["--", "--settings", "x.json"], &host.root).await;
    assert_eq!(
        flag_arg(&own_settings, "--settings"),
        Some("x.json"),
        "the user's own settings come alone"
    );
    assert_eq!(
        settings["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"],
        "fld hook user-prompt-submit"
    );
    assert_eq!(std::fs::read_to_string(&record).unwrap(), older);
    let again = fld_claude(&host, &[], &host.root).await;
    assert_eq!(
        claude_args(&again),
        ["--name", "main", "--resume", &x, note.as_str()],
        "the note comes again until the session loads its skill"
    );

    // The note as the first turn gets no second copy; each later turn gets it until the skill loads.
    let prompt = |prompt: &str| serde_json::json!({"session_id": x, "cwd": host.root, "hook_event_name": "UserPromptSubmit", "prompt": prompt});
    assert!(
        main_hook(&host, "user-prompt-submit", &prompt(&note))
            .await
            .stdout
            .is_empty()
    );
    let skill = host.root.join(MAIN_SKILL_FILE);
    std::fs::write(&skill, "an older fld's skill").unwrap();
    for turn in ["what is next?", "and now?"] {
        let told = main_hook(&host, "user-prompt-submit", &prompt(turn)).await;
        let told: serde_json::Value = serde_json::from_slice(&told.stdout).unwrap();
        assert_eq!(
            told["hookSpecificOutput"]["additionalContext"],
            note.as_str(),
            "{turn}"
        );
    }
    assert_ne!(
        std::fs::read_to_string(&skill).unwrap(),
        "an older fld's skill",
        "the reminder writes the skill it names"
    );
    let other_skill = serde_json::json!({"session_id": x, "cwd": host.root, "tool_name": "Skill", "tool_input": {"skill": "fold"}});
    main_hook(&host, "post-tool-use", &other_skill).await;
    assert_eq!(std::fs::read_to_string(&record).unwrap(), older);
    let loads = serde_json::json!({"session_id": x, "cwd": host.root, "tool_name": "Skill", "tool_input": {"skill": "fold-main"}});
    assert!(
        main_hook(&host, "post-tool-use", &loads)
            .await
            .stdout
            .is_empty()
    );
    assert_eq!(std::fs::read_to_string(&record).unwrap(), current);
    assert!(
        main_hook(&host, "user-prompt-submit", &prompt("what is next?"))
            .await
            .stdout
            .is_empty()
    );
    let loaded = fld_claude(&host, &[], &host.root).await;
    assert_eq!(claude_args(&loaded), ["--name", "main", "--resume", &x]);

    std::fs::write(&record, &older).unwrap();
    assert!(
        main_hook(&host, "user-prompt-submit", &prompt("/fold-main"))
            .await
            .stdout
            .is_empty()
    );
    assert_eq!(
        std::fs::read_to_string(&record).unwrap(),
        current,
        "a typed /fold-main loads the skill"
    );

    std::fs::remove_file(&record).unwrap();
    let flags = fld_claude(&host, &["--", "--model", "opus"], &host.root).await;
    assert_eq!(
        claude_args(&flags),
        [
            "--name",
            "main",
            "--resume",
            &x,
            note.as_str(),
            "--model",
            "opus"
        ],
        "the note goes before the user's own flags"
    );
    assert!(!record.exists());

    std::fs::write(&record, &older).unwrap();
    let prompted = fld_claude(&host, &["--", "--model", "opus", "hello"], &host.root).await;
    assert_eq!(
        claude_args(&prompted),
        ["--name", "main", "--resume", &x, "--model", "opus", "hello"],
        "the user's own prompt gets no other beside it"
    );
    assert!(
        text(&prompted.stdout).contains("ask the agent to load the `fold-main` skill again"),
        "{}",
        text(&prompted.stdout)
    );
    assert_eq!(std::fs::read_to_string(&record).unwrap(), older);
    let later = fld_claude(&host, &[], &host.root).await;
    assert_eq!(
        claude_args(&later),
        ["--name", "main", "--resume", &x, note.as_str()]
    );
    guard.stop().await;
}

#[tokio::test]
async fn the_users_own_session_arguments_win_and_each_name_keeps_its_own_session() {
    let host = Host::new().await;
    let first = fld_claude(&host, &[], &host.root).await;
    let guard = DaemonGuard(daemons(&host.default_socket()));
    let x = recorded(&host);
    assert_eq!(claude_args(&first), ["--name", "main", "--session-id", &x]);

    let own = fld_claude(&host, &["--", "--resume", OUTSIDE_SESSION], &host.root).await;
    assert_eq!(
        claude_args(&own),
        ["--name", "main", "--resume", OUTSIDE_SESSION]
    );
    assert_eq!(recorded(&host), x, "fld keeps its record");
    let own = fld(&host, &["new", "--", "-c"], &host.root).await;
    assert_eq!(claude_args(&own), ["--name", "main", "-c"]);
    let own = fld_claude(&host, &["--", "--session-id", OUTSIDE_SESSION], &host.root).await;
    assert_eq!(
        claude_args(&own),
        ["--name", "main", "--session-id", OUTSIDE_SESSION]
    );
    assert_eq!(recorded(&host), x, "fld keeps its record");

    let lead = fld_claude(&host, &["--name", "lead"], &host.root).await;
    let l = recorded_for(&host, "lead");
    assert_ne!(l, x);
    assert_eq!(claude_args(&lead), ["--name", "lead", "--session-id", &l]);
    assert_eq!(recorded(&host), x);
    let resumed = fld_claude(&host, &[], &host.root).await;
    assert_eq!(claude_args(&resumed), ["--name", "main", "--resume", &x]);
    let resumed = fld_claude(&host, &["--name", "lead"], &host.root).await;
    assert_eq!(claude_args(&resumed), ["--name", "lead", "--resume", &l]);
    guard.stop().await;
}

/// `fld claude` passes the main role's effort, else fold's default, to a Claude Code that takes `--effort`, before the person's own arguments. A person's own `--effort` and an older Claude Code get none from fold.
#[tokio::test]
async fn fld_claude_passes_the_main_roles_effort_or_folds_default_to_a_claude_code_that_takes_it() {
    let host = Host::new().await;
    let efforts = |output: &Output| -> Vec<String> {
        let args = all_args(output);
        args.iter()
            .enumerate()
            .filter(|(_, arg)| **arg == "--effort")
            .filter_map(|(at, _)| args.get(at + 1).map(|value| (*value).to_owned()))
            .collect()
    };
    let older = fld_claude(&host, &[], &host.root).await;
    let guard = DaemonGuard(daemons(&host.default_socket()));
    assert!(efforts(&older).is_empty());
    std::fs::write(
        host.dir.path().join("claude-version"),
        "2.1.352 (Claude Code)\n",
    )
    .unwrap();
    let default = fld_claude(&host, &[], &host.root).await;
    assert_eq!(efforts(&default), ["medium"]);
    let args = all_args(&default);
    assert!(
        args.iter().position(|arg| *arg == "--effort")
            > args.iter().position(|arg| *arg == "--name"),
        "{args:?}"
    );
    let new = fld(&host, &["new"], &host.root).await;
    assert_eq!(efforts(&new), ["medium"]);
    let own = fld_claude(&host, &["--", "--effort", "high"], &host.root).await;
    assert_eq!(efforts(&own), ["high"]);
    std::fs::write(
        host.root.join(".fold/config.toml"),
        "[roles.main]\neffort = \"low\"\n",
    )
    .unwrap();
    let role = fld_claude(&host, &[], &host.root).await;
    assert_eq!(efforts(&role), ["low"]);
    guard.stop().await;
}

#[tokio::test]
async fn every_start_and_resume_appends_the_main_prompt_unless_the_user_sets_one() {
    let host = Host::new().await;
    let paths = ProjectPaths::new(&host.root);
    let shipped = paths.main_prompt_file().display().to_string();
    let first = fld_claude(&host, &[], &host.root).await;
    let guard = DaemonGuard(daemons(&host.default_socket()));
    assert_eq!(prompt_arg(&first), Some(shipped.as_str()));
    let resumed = fld_claude(&host, &[], &host.root).await;
    assert_eq!(claude_args(&resumed)[2], "--resume");
    assert_eq!(prompt_arg(&resumed), Some(shipped.as_str()));
    let new = fld(&host, &["new"], &host.root).await;
    assert_eq!(prompt_arg(&new), Some(shipped.as_str()));
    let own_session = fld(&host, &["new", "--", "-c"], &host.root).await;
    assert_eq!(prompt_arg(&own_session), Some(shipped.as_str()));

    let own = paths.main_role_prompt();
    std::fs::create_dir_all(own.parent().unwrap()).unwrap();
    std::fs::write(&own, "# Our main agent\n").unwrap();
    let overridden = fld_claude(&host, &[], &host.root).await;
    assert_eq!(prompt_arg(&overridden), Some(shipped.as_str()));
    assert_eq!(
        std::fs::read_to_string(paths.main_prompt_file()).unwrap(),
        format!("# Our main agent\n\n{}", fold_core::shared_prompt())
    );
    let new = fld(&host, &["new"], &host.root).await;
    assert_eq!(prompt_arg(&new), Some(shipped.as_str()));

    for flag in [
        &["--system-prompt", "be brief"][..],
        &["--system-prompt-file", "p.md"],
        &["--append-system-prompt", "be brief"],
        &["--append-system-prompt-file=p.md"],
    ] {
        let mut args = vec!["--"];
        args.extend_from_slice(flag);
        let output = fld_claude(&host, &args, &host.root).await;
        let all = all_args(&output);
        assert_eq!(&all[all.len() - flag.len()..], flag, "{flag:?}");
        assert_eq!(
            all.iter()
                .filter(|arg| arg.contains("system-prompt"))
                .count(),
            1,
            "only the user's own flag: {all:?}"
        );
    }
    guard.stop().await;
}

#[tokio::test]
async fn the_transcript_is_looked_for_in_claude_config_dir() {
    let host = Host::new().await;
    let config = host.dir.path().join("claude-config");
    let first = fld_with_config(&host, &["claude"], &host.root, Some(&config)).await;
    let guard = DaemonGuard(daemons(&host.default_socket()));
    let x = recorded(&host);
    assert_eq!(claude_args(&first), ["--name", "main", "--session-id", &x]);
    assert!(transcript_in(&config, &host, &x).is_file());
    assert!(!transcript(&host, &x).exists());
    let resumed = fld_with_config(&host, &["claude"], &host.root, Some(&config)).await;
    assert_eq!(claude_args(&resumed), ["--name", "main", "--resume", &x]);

    // Without CLAUDE_CONFIG_DIR, Claude Code looks in $HOME/.claude, which does not have the session.
    let home = fld_claude(&host, &[], &host.root).await;
    let y = recorded(&host);
    assert_ne!(y, x);
    assert_eq!(claude_args(&home), ["--name", "main", "--session-id", &y]);
    guard.stop().await;
}

#[cfg(target_os = "linux")]
mod native {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt as _, symlink};

    use fold_core::accounts::AccountName;
    use fold_core::{Clock as _, HostPaths, ManualClock};
    use fold_daemon::services::agents::accounts;

    use super::*;

    fn accounts_dir(host: &Host) -> PathBuf {
        HostPaths::new(host.data_home().to_str(), None)
            .unwrap()
            .accounts_dir()
    }

    fn register(host: &Host, name: &str) -> PathBuf {
        let dir = accounts_dir(host);
        let name = AccountName::parse(name).unwrap();
        let home = accounts::prepare_native(&dir, &name).unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(home.join(".credentials.json"))
            .unwrap()
            .write_all(b"{}")
            .unwrap();
        accounts::register_native(&dir, &name, &home, None, ManualClock::new().now()).unwrap();
        home
    }

    async fn project() -> Host {
        let host = Host::new().await;
        let bin = host.dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        symlink(env!("CARGO_BIN_EXE_fld"), bin.join("fld")).unwrap();
        let script = r#"#!/bin/sh
if [ "$1" = --version ]; then
  [ -z "$FOLD_NATIVE_ACCOUNT$FOLD_ACCOUNT$CLAUDE_CONFIG_DIR$CLAUDE_CODE_OAUTH_TOKEN$FOLD_INTERACTIVE_ROOT" ] && : > "$HOME/clean-daemon"
  echo '2.1.335 (Claude Code)'
  exit 0
fi
if [ "$FOLD_NATIVE_ACCOUNT" = 1 ]; then
  [ -n "$FOLD_ACCOUNT" ] && [ -n "$CLAUDE_CONFIG_DIR" ] && [ "$FOLD_INTERACTIVE_ROOT" = "$(pwd -P)" ] || exit 9
  [ -z "$ANTHROPIC_API_KEY$CLAUDE_CODE_OAUTH_TOKEN$CLAUDE_CODE_USE_BEDROCK$ANTHROPIC_BASE_URL$CLAUDE_CODE_PROJECT_DIR_NAME" ] || exit 10
  printf 'login %s\n' "$FOLD_ACCOUNT"
else
  [ -z "$FOLD_ACCOUNT$FOLD_NATIVE_ACCOUNT$CLAUDE_CONFIG_DIR$CLAUDE_CODE_OAUTH_TOKEN" ] || exit 11
fi
case "$*" in
  *--continue*) printf '{"session_id":"99999999-9999-4999-8999-999999999999","cwd":"%s","prompt":"continue"}' "$(pwd -P)" | fld hook user-prompt-submit >/dev/null ;;
esac
"#;
        let program = bin.join("claude");
        std::fs::write(&program, format!("{script}{FAKE_CLAUDE}")).unwrap();
        std::fs::set_permissions(program, std::fs::Permissions::from_mode(0o700)).unwrap();
        host
    }

    fn cli(host: &Host, args: &[&str]) -> tokio::process::Command {
        let mut command = host.fold(args, &host.root);
        command
            .env_clear()
            .env("HOME", host.dir.path())
            .env("XDG_CONFIG_HOME", host.config_home())
            .env("XDG_DATA_HOME", host.data_home())
            .env("XDG_RUNTIME_DIR", host.runtime_base())
            .env(
                "PATH",
                format!("{}/bin:/usr/bin:/bin", host.dir.path().display()),
            )
            .env("SHELL", "/bin/false")
            .env("FOLD_HUMAN", "ana");
        command
    }

    fn write_transcript(home: &Path, host: &Host, id: &str, body: &str) {
        let path = transcript_in(home, host, id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    #[tokio::test]
    async fn a_switch_uses_a_fresh_terminal_and_no_other_logins_setup_or_transcript() {
        let host = project().await;
        let a = register(&host, "a");
        let b = register(&host, "b");
        let paths = ProjectPaths::new(&host.root);
        std::fs::write(paths.config(), "account = \"a\"\n").unwrap();
        claude_user::add(&user_files(&host)).unwrap();

        for flag in [
            "--settings={}",
            "--setting-sources=project",
            "--mcp-config",
            "--resume",
            "--plugin-dir",
        ] {
            let refused = cli(&host, &["claude", "--", flag]).output().await.unwrap();
            assert!(!refused.status.success());
            assert!(text(&refused.stderr).contains("invalid_request"));
        }
        assert!(daemons(&host.default_socket()).is_empty());

        let first = cli(&host, &["claude", "--", "--model", "opus"])
            .env("FOLD_NATIVE_ACCOUNT", "1")
            .env("FOLD_ACCOUNT", "b")
            .env("FOLD_INTERACTIVE_ROOT", host.dir.path())
            .env("CLAUDE_CONFIG_DIR", &b)
            .env("CLAUDE_CODE_OAUTH_TOKEN", "inherited")
            .env("ANTHROPIC_API_KEY", "inherited")
            .env("CLAUDE_CODE_USE_BEDROCK", "1")
            .env("ANTHROPIC_BASE_URL", "https://invalid.invalid")
            .env("CLAUDE_CODE_PROJECT_DIR_NAME", "another-project")
            .output()
            .await
            .unwrap();
        let guard = DaemonGuard(daemons(&host.default_socket()));
        let id = flag_arg(&first, "--session-id").unwrap();
        assert!(host.dir.path().join("clean-daemon").exists());
        assert!(text(&first.stdout).contains("login a\n"));
        assert_eq!(flag_arg(&first, "--setting-sources"), Some(""));
        assert!(all_args(&first).contains(&"--strict-mcp-config"));
        assert!(
            flag_arg(&first, "--mcp-config")
                .unwrap()
                .contains("mcpServers")
        );
        assert_eq!(flag_arg(&first, "--settings"), Some(all_hooks().as_str()));
        assert!(transcript_in(&a, &host, id).is_file());
        assert!(!transcript_in(&b, &host, id).exists());
        let again = cli(&host, &["claude"]).output().await.unwrap();
        assert_eq!(flag_arg(&again, "--resume"), Some(id));

        write_transcript(&a, &host, id, "terminal A\n");
        write_transcript(&b, &host, id, "unrelated conversation\n");
        let note = host.root.join(fold_core::layout::MAIN_SINCE_NOTE_FILE);
        std::fs::write(&note, "private excerpt").unwrap();
        std::fs::write(paths.config(), "account = \"b\"\n").unwrap();
        let old = cli(&host, &["transcript", "main", "--tail", "1"])
            .env("CLAUDE_CONFIG_DIR", &b)
            .output()
            .await
            .unwrap();
        assert_eq!(text(&old.stdout), "terminal A\n");
        let switched = cli(&host, &["claude"]).output().await.unwrap();
        let next = flag_arg(&switched, "--session-id").unwrap();
        assert_ne!(id, next);
        assert!(text(&switched.stdout).contains("login b\n"));
        assert!(transcript_in(&b, &host, next).is_file());
        assert!(!note.exists());
        assert!(
            !paths
                .main_session(&AgentName::parse("main").unwrap())
                .with_extension("replaces")
                .exists()
        );
        assert_eq!(
            std::fs::read_to_string(transcript_in(&a, &host, id)).unwrap(),
            "terminal A\n"
        );

        std::fs::write(paths.config(), "").unwrap();
        let default = cli(&host, &["claude"])
            .env("FOLD_NATIVE_ACCOUNT", "1")
            .env("FOLD_ACCOUNT", "b")
            .env("CLAUDE_CONFIG_DIR", &b)
            .env("CLAUDE_CODE_OAUTH_TOKEN", "inherited")
            .output()
            .await
            .unwrap();
        let fresh = flag_arg(&default, "--session-id").unwrap();
        assert!(transcript(&host, fresh).is_file());
        assert!(!transcript_in(&b, &host, fresh).exists());
        assert_eq!(
            flag_arg(&default, "--settings"),
            Some(only_main_hooks().as_str())
        );
        guard.stop().await;
    }

    #[tokio::test]
    async fn an_explicit_local_resume_takes_the_record_from_the_previous_native_terminal() {
        let host = project().await;
        let home = register(&host, "work");
        let paths = ProjectPaths::new(&host.root);
        let explicit = "11111111-2222-4333-8444-555555555555";
        for (flags, selected) in [
            (&["--resume", explicit][..], explicit),
            (&["--continue"][..], OUTSIDE_SESSION),
        ] {
            std::fs::write(paths.config(), "account = \"work\"\n").unwrap();
            let native = cli(&host, &["claude"]).output().await.unwrap();
            let old = flag_arg(&native, "--session-id").unwrap();
            std::fs::write(paths.config(), "").unwrap();
            let note = host.root.join(fold_core::layout::MAIN_SINCE_NOTE_FILE);
            std::fs::write(&note, "native conversation").unwrap();
            let local = cli(&host, &["claude", "--"])
                .args(flags)
                .output()
                .await
                .unwrap();
            assert!(local.status.success(), "{}", text(&local.stderr));
            assert!(!note.exists());
            assert_eq!(recorded(&host), selected);

            let mut older = cli(&host, &["hook", "user-prompt-submit"]);
            older
                .env("FOLD_NATIVE_ACCOUNT", "1")
                .env("FOLD_ACCOUNT", "work")
                .env("FOLD_INTERACTIVE_ROOT", &host.root)
                .env("FOLD_AGENT_TAGS", "main")
                .env("CLAUDE_CONFIG_DIR", &home);
            run_main_hook(
                older,
                &serde_json::json!({"session_id": old, "cwd": host.root, "prompt": "go"}),
            )
            .await;
            let current = cli(&host, &["transcript", "main"]).output().await.unwrap();
            assert_eq!(
                text(&current.stdout).trim(),
                transcript(&host, selected).to_str().unwrap()
            );
        }
        DaemonGuard(daemons(&host.default_socket())).stop().await;
    }

    #[tokio::test]
    async fn a_native_record_follows_its_terminal_but_not_a_worker_or_a_reused_account_name() {
        let host = project().await;
        let home = register(&host, "work");
        let paths = ProjectPaths::new(&host.root);
        std::fs::write(paths.config(), "account = \"work\"\n").unwrap();
        let first = cli(&host, &["claude"]).output().await.unwrap();
        let guard = DaemonGuard(daemons(&host.default_socket()));
        let id = flag_arg(&first, "--session-id").unwrap();
        let cleared = "11111111-2222-4333-8444-555555555555";
        let prompt = serde_json::json!({"session_id": cleared, "cwd": host.root, "prompt": "go"});
        let hook = || {
            let mut command = cli(&host, &["hook", "user-prompt-submit"]);
            command
                .env("FOLD_NATIVE_ACCOUNT", "1")
                .env("FOLD_ACCOUNT", "work")
                .env("FOLD_INTERACTIVE_ROOT", &host.root)
                .env("FOLD_AGENT_TAGS", "main")
                .env("CLAUDE_CONFIG_DIR", &home);
            command
        };
        let mut worker = hook();
        worker.env("FOLD_START_DIR", host.root.join(".fold/ws/other"));
        run_main_hook(worker, &prompt).await;
        let mut foreign = hook();
        foreign.env("FOLD_INTERACTIVE_ROOT", host.dir.path());
        run_main_hook(foreign, &prompt).await;
        let original = cli(&host, &["transcript", "main"]).output().await.unwrap();
        assert_eq!(
            text(&original.stdout).trim(),
            transcript_in(&home, &host, id).to_str().unwrap()
        );

        run_main_hook(hook(), &prompt).await;
        let tail = || cli(&host, &["transcript", "main", "--tail", "1"]);
        let file = transcript_in(&home, &host, cleared);
        symlink(transcript_in(&home, &host, id), &file).unwrap();
        let linked = tail().output().await.unwrap();
        assert!(!linked.status.success());
        std::fs::remove_file(&file).unwrap();
        write_transcript(&home, &host, cleared, "after clear\n");
        assert_eq!(
            text(&tail().output().await.unwrap().stdout),
            "after clear\n"
        );

        accounts::remove(&accounts_dir(&host), &AccountName::parse("work").unwrap()).unwrap();
        let replacement = register(&host, "work");
        write_transcript(&replacement, &host, cleared, "other login\n");
        let missing = tail().output().await.unwrap();
        assert!(!missing.status.success() && missing.stdout.is_empty());
        assert!(text(&missing.stderr).contains("transcript_not_found"));
        assert!(!text(&missing.stderr).contains("~/.claude"));
        let next = cli(&host, &["claude"]).output().await.unwrap();
        assert_ne!(flag_arg(&next, "--session-id").unwrap(), cleared);
        guard.stop().await;
    }
}

#[tokio::test]
async fn fld_claude_outside_a_project_fails_with_a_hint_and_runs_nothing() {
    let host = Host::new().await;
    let outside = host.dir.path().join("elsewhere");
    std::fs::create_dir_all(&outside).unwrap();

    let output = fld_claude(&host, &[], &outside).await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty(), "claude did not run");
    let stderr = text(&output.stderr);
    assert!(
        stderr.contains("project_not_found: no registered project holds this directory\nhint: run `fld init` in the project folder first"),
        "{stderr}"
    );
    assert!(daemons(&host.default_socket()).is_empty());

    let bad = fld_claude(&host, &["--name", "Not A Name"], &host.root).await;
    assert_eq!(bad.status.code(), Some(1));
    assert!(
        text(&bad.stderr).contains("invalid_name"),
        "{}",
        text(&bad.stderr)
    );
    assert!(daemons(&host.default_socket()).is_empty());
}

#[tokio::test]
async fn fld_claude_brings_a_removed_project_back_before_claude_starts() {
    let host = Host::new().await;
    claude_user::add(&user_files(&host)).unwrap();
    let registry = fold_store::Store::open_registry(&host.data_home().join("fold/registry.db"))
        .await
        .unwrap();
    let now = fold_core::Timestamp::from_millis(5).unwrap();
    registry
        .write(async |tx| fold_store::projects::set_removed(tx, "app", now).await)
        .await
        .unwrap();

    let output = fld_claude(&host, &[], &host.root).await;
    let guard = DaemonGuard(daemons(&host.default_socket()));
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(
        text(&output.stdout).lines().next(),
        Some("project app is back in fold")
    );
    assert_eq!(claude_args(&output)[..2], ["--name", "main"]);
    let found = fold_store::projects::find_registration(registry.read(), "app")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.removed_at, None);
    registry.close().await.unwrap();
    guard.stop().await;
}

#[tokio::test]
async fn fld_claude_notes_that_a_person_uses_the_project() {
    let host = Host::new().await;
    claude_user::add(&user_files(&host)).unwrap();
    let registry = fold_store::Store::open_registry(&host.data_home().join("fold/registry.db"))
        .await
        .unwrap();
    let at = |millis| fold_core::Timestamp::from_millis(millis).unwrap();
    let far = at(i64::from(i32::MAX) * 1_000);
    assert!(
        registry
            .write(async |tx| fold_store::projects::touch_project(tx, "app", at(5), far).await)
            .await
            .unwrap()
    );
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();

    let output = fld_claude(&host, &[], &host.root).await;
    let guard = DaemonGuard(daemons(&host.default_socket()));
    assert!(output.status.success(), "{}", text(&output.stderr));
    let found = fold_store::projects::find_registration(registry.read(), "app")
        .await
        .unwrap()
        .unwrap();
    assert!(
        i128::from(found.last_used_at.as_millis()) >= before as i128,
        "{:?}",
        found.last_used_at
    );
    assert_eq!(found.removed_at, None);
    registry.close().await.unwrap();
    guard.stop().await;
}

#[tokio::test]
async fn a_command_in_the_session_that_fld_claude_became_never_decides_as_the_person() {
    let host = Host::new().await;
    claude_user::add(&user_files(&host)).unwrap();
    let bin = host.dir.path().join("deciding-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let program = bin.join("claude");
    // `fld claude` replaces itself with this `claude`, which keeps its pid, and the command it runs stands for one in the session's Bash.
    let script = format!(
        "#!/bin/sh\n'{}' token create ana\nprintf 'status %s\\n' \"$?\"\n",
        env!("CARGO_BIN_EXE_fld")
    );
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let output = host
        .fold(&["claude"], &host.root)
        .env("PATH", path)
        .env("FOLD_HUMAN", "ana")
        .output()
        .await
        .unwrap();
    let guard = DaemonGuard(daemons(&host.default_socket()));
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(
        text(&output.stdout).ends_with("status 1\n"),
        "{}",
        text(&output.stdout)
    );
    let stderr = text(&output.stderr);
    assert!(stderr.contains("main_session_peer_refused"), "{stderr}");

    let terminal = host
        .fold(&["token", "create", "ana"], &host.root)
        .output()
        .await
        .unwrap();
    assert!(
        terminal.status.success(),
        "the terminal that ran fld claude still decides: {}",
        text(&terminal.stderr)
    );
    guard.stop().await;
}

#[tokio::test]
async fn fld_claude_refuses_a_second_main_agent_where_fold_runs_the_supervised_one() {
    let host = Host::new().await;
    let config = ProjectPaths::new(&host.root).config();
    std::fs::write(&config, "[main]\nsupervised = true\n").unwrap();

    let output = fld_claude(&host, &[], &host.root).await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty(), "claude did not run");
    let stderr = text(&output.stderr);
    assert!(
        stderr.contains(
            "main_supervised: fold runs the main agent of this project as a supervised worker"
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains("hint: talk to the main agent in the fold web app"),
        "{stderr}"
    );
    assert!(
        daemons(&host.default_socket()).is_empty(),
        "the refusal starts no daemon"
    );
}

/// The `fld mcp` of the session that `fld claude` ran as `output`: it gets the fold variables the fake `claude` printed, as Claude Code passes its environment to the adapter.
fn session_adapter(host: &Host, output: &Output) -> tokio::process::Command {
    let mut command = host.fold(&["mcp"], &host.root);
    command
        .env_remove("FOLD_AGENT_TAGS")
        .env_remove("FOLD_KEEP_OTHERS");
    for line in text(&output.stdout).lines() {
        if let Some((name, value)) = line.split_once('=')
            && name.starts_with("FOLD_")
        {
            command.env(name, value);
        }
    }
    command
}

#[tokio::test]
async fn fld_claude_takes_over_a_live_main_session_and_keep_others_runs_both() {
    let host = Host::new().await;
    let help = fld_claude(&host, &["--help"], &host.root).await;
    assert!(
        text(&help.stdout)
            .lines()
            .any(|line| line.trim_start().starts_with("--keep-others")
                && line
                    .contains("Keep the agent's live main sessions connected next to the new one")),
        "{}",
        text(&help.stdout)
    );
    claude_user::add(&user_files(&host)).unwrap();
    let first = fld_claude(&host, &[], &host.root).await;
    assert!(first.status.success(), "{}", text(&first.stderr));
    assert!(!text(&first.stdout).contains("takes over"));
    let guard = DaemonGuard(daemons(&host.default_socket()));
    let (old, mut old_child) = adapter(session_adapter(&host, &first)).await;
    list_agents(&old).await;

    let second = fld_claude(&host, &[], &host.root).await;
    assert!(second.status.success(), "{}", text(&second.stderr));
    let stdout = text(&second.stdout);
    assert!(
        stdout.starts_with("this session takes over the live main session of main, whose fold tools stop; to keep both connected, run `fld claude --keep-others`\n"),
        "{stdout}"
    );
    assert!(!stdout.contains("FOLD_KEEP_OTHERS"), "{stdout}");
    let (new, mut new_child) = adapter(session_adapter(&host, &second)).await;
    let ended = tokio::time::timeout(Duration::from_secs(20), old_child.wait())
        .await
        .expect("fold closes the old session and refuses its reconnect")
        .unwrap();
    assert!(!ended.success());
    let mut stderr = String::new();
    old_child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .await
        .unwrap();
    assert!(stderr.contains("main_session_taken_over"), "{stderr}");
    list_agents(&new).await;

    let kept = fld_claude(&host, &["--keep-others"], &host.root).await;
    assert!(kept.status.success(), "{}", text(&kept.stderr));
    let stdout = text(&kept.stdout);
    assert!(!stdout.contains("takes over"), "{stdout}");
    assert!(
        stdout.ends_with("FOLD_AGENT_TAGS=main\nFOLD_KEEP_OTHERS=1\n"),
        "{stdout}"
    );
    let (other, mut other_child) = adapter(session_adapter(&host, &kept)).await;
    list_agents(&other).await;
    list_agents(&new).await;
    assert!(
        new_child.try_wait().unwrap().is_none(),
        "the earlier session stays"
    );
    // The agent list that `fld claude` reads counts both sessions as live, and a `FOLD_KEEP_OTHERS` inherited from a kept session's shell does not reach the new `claude`.
    let both = host
        .fold(&["claude"], &host.root)
        .env(
            "PATH",
            format!(
                "{}:{}",
                fake_claude_bin(&host).display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("FOLD_HUMAN", "ana")
        .env("FOLD_KEEP_OTHERS", "1")
        .env_remove("FOLD_AGENT_TAGS")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CLAUDE_CODE_PROJECT_DIR_NAME")
        .output()
        .await
        .unwrap();
    let stdout = text(&both.stdout);
    assert!(
        stdout.starts_with("this session takes over the 2 live main sessions of main"),
        "{stdout}"
    );
    assert!(!stdout.contains("FOLD_KEEP_OTHERS"), "{stdout}");

    for (client, child) in [(new, &mut new_child), (other, &mut other_child)] {
        client.cancel().await.unwrap();
        child.wait().await.unwrap();
    }
    old.cancel().await.ok();
    guard.stop().await;
}

#[tokio::test]
async fn a_window_that_a_newer_main_session_took_over_is_blocked_and_moves_no_record() {
    let host = Host::new().await;
    claude_user::add(&user_files(&host)).unwrap();
    let first = fld_claude(&host, &[], &host.root).await;
    assert!(first.status.success(), "{}", text(&first.stderr));
    let guard = DaemonGuard(daemons(&host.default_socket()));
    let session = recorded(&host);

    let old_inbox = host.dir.path().join("old.sock");
    let new_inbox = host.dir.path().join("new.sock");
    let _old_socket = UnixListener::bind(&old_inbox).unwrap();
    let _new_socket = UnixListener::bind(&new_inbox).unwrap();
    let window = |inbox: &Path| {
        let mut command = session_adapter(&host, &first);
        command
            .env("CLAUDE_CODE_MESSAGING_SOCKET", inbox)
            .env("CLAUDE_CODE_MESSAGING_TOKEN", "0123456789abcdef");
        command
    };
    let (old, mut old_child) = adapter(window(&old_inbox)).await;
    list_agents(&old).await;

    // An older fingerprint, so that a prompt that is not blocked has a note to give.
    let record =
        ProjectPaths::new(&host.root).main_session_fingerprint(&AgentName::parse("main").unwrap());
    let older = format!("{session} 0000000000000000\n");
    std::fs::write(&record, &older).unwrap();
    // Both windows run one resumed session, so only the inbox tells them apart.
    let prompt = serde_json::json!({"session_id": session, "cwd": host.root, "hook_event_name": "UserPromptSubmit", "prompt": "/fold-main"});

    let minute = || chrono::Utc::now().format("%H:%M").to_string();
    let before = minute();
    let (new, mut new_child) = adapter(window(&new_inbox)).await;
    list_agents(&new).await;
    let after = minute();

    let blocked = window_prompt(&host, &old_inbox, &prompt).await;
    assert_eq!(text(&blocked.stderr), "");
    let answer: serde_json::Value = serde_json::from_slice(&blocked.stdout).unwrap();
    let expected = [before, after].map(|at| {
        serde_json::json!({
            "decision": "block",
            "reason": format!("This window lost the main role at {at} UTC; close it and continue in the new session"),
        })
    });
    assert!(expected.contains(&answer), "{answer}");
    assert_eq!(
        std::fs::read_to_string(&record).unwrap(),
        older,
        "a blocked prompt loads no skill"
    );

    let kept = window_prompt(&host, &new_inbox, &prompt).await;
    assert_eq!(text(&kept.stdout), "");
    assert_eq!(text(&kept.stderr), "");
    assert_ne!(
        std::fs::read_to_string(&record).unwrap(),
        older,
        "the new window's prompt goes through and loads the skill"
    );

    // `/clear` runs the session-start hook, which moves no record; the first prompt of the new session moves it, but never in the window that lost the role.
    let [in_old, in_new, without_inbox] = [
        "11111111-1111-4111-8111-111111111111",
        "22222222-2222-4222-8222-222222222222",
        "33333333-3333-4333-8333-333333333333",
    ];
    let lost = window_clear(&host, Some(&old_inbox), in_old).await;
    assert_eq!(text(&lost.stderr), "");
    assert!(
        text(&lost.stdout).contains("took over this main session"),
        "{}",
        text(&lost.stdout)
    );
    assert_eq!(recorded(&host), session);
    for (inbox, id) in [(Some(&new_inbox), in_new), (None, without_inbox)] {
        let cleared = window_clear(&host, inbox.map(PathBuf::as_path), id).await;
        assert_eq!(text(&cleared.stderr), "");
        assert_eq!(recorded(&host), session, "a session start moves no record");
    }
    let prompt_in = |id: &str| serde_json::json!({"session_id": id, "cwd": host.root, "hook_event_name": "UserPromptSubmit", "prompt": "go on"});
    let blocked = window_prompt(&host, &old_inbox, &prompt_in(in_old)).await;
    assert!(
        text(&blocked.stdout).contains("\"block\""),
        "{}",
        text(&blocked.stdout)
    );
    assert_eq!(recorded(&host), session, "a lost window moves nothing");
    let first = window_prompt(&host, &new_inbox, &prompt_in(in_new)).await;
    assert_eq!(text(&first.stderr), "");
    assert_eq!(recorded(&host), in_new, "the first prompt moves the record");

    new.cancel().await.unwrap();
    new_child.wait().await.unwrap();
    old.cancel().await.ok();
    old_child.wait().await.unwrap();
    guard.stop().await;
}

#[tokio::test]
async fn a_prompt_goes_through_with_its_notes_when_no_daemon_answers() {
    let host = Host::new().await;
    let session = "0f8e2c1a-5b7d-4c3e-9a1f-2d4b6c8e0a13";
    let record = ProjectPaths::new(&host.root).main_session(&AgentName::parse("main").unwrap());
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    std::fs::write(&record, session).unwrap();

    let prompt = serde_json::json!({"session_id": session, "cwd": host.root, "prompt": "go on"});
    let output = window_prompt(&host, &host.dir.path().join("inbox.sock"), &prompt).await;
    let answer: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        answer["hookSpecificOutput"]["additionalContext"],
        reload_note(Role::Main, None).as_str()
    );
    assert_eq!(
        text(&output.stderr),
        "fld hook user-prompt-submit: daemon_unreachable\n"
    );
    assert!(
        daemons(&host.default_socket()).is_empty(),
        "a prompt starts no daemon"
    );
}

#[tokio::test]
async fn the_pre_compact_hook_prints_the_stored_note_as_text() {
    let host = Host::new().await;
    let session = "0f8e2c1a-5b7d-4c3e-9a1f-2d4b6c8e0a13";
    let paths = ProjectPaths::new(&host.root);
    let record = paths.main_session(&AgentName::parse("main").unwrap());
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    std::fs::write(&record, session).unwrap();
    let stdin = serde_json::json!({"session_id": session, "cwd": host.root, "hook_event_name": "PreCompact", "trigger": "auto"});

    let output = main_hook(&host, "pre-compact", &stdin).await;
    assert_eq!(text(&output.stdout), "", "no note, no text");

    let note = "Main hand-off note, written 2026-12-11 09:30 UTC by session main-41-1797000000000:\nShip the login form.";
    std::fs::write(paths.fold_dir().join("main-handoff.md"), note).unwrap();
    let output = main_hook(&host, "pre-compact", &stdin).await;
    let printed = text(&output.stdout);
    assert!(printed.starts_with("fold: keep the decisions"), "{printed}");
    assert!(printed.ends_with(&format!("\n\n{note}\n")), "{printed}");
    assert_eq!(
        text(&output.stderr),
        "fld hook pre-compact: daemon_unreachable\n"
    );
    assert!(
        daemons(&host.default_socket()).is_empty(),
        "the hook starts no daemon"
    );
}

/// Linux alone has the `/proc` that tells fld that a process still runs.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn fld_claude_warns_while_a_process_still_has_the_recorded_session_open() {
    let host = Host::new().await;
    claude_user::add(&user_files(&host)).unwrap();
    let first = fld_claude(&host, &[], &host.root).await;
    assert!(first.status.success(), "{}", text(&first.stderr));
    assert!(!text(&first.stdout).contains("still open"));
    let guard = DaemonGuard(daemons(&host.default_socket()));

    // A stand-in for the old window, with the record Claude Code keeps of it.
    let window = || {
        let child = tokio::process::Command::new("sleep")
            .arg("60")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let start = stat
            .rsplit_once(')')
            .unwrap()
            .1
            .split_whitespace()
            .nth(19)
            .unwrap();
        let sessions = host.dir.path().join(".claude/sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::write(
            sessions.join(format!("{pid}.json")),
            serde_json::json!({"pid": pid, "sessionId": recorded(&host), "procStart": start})
                .to_string(),
        )
        .unwrap();
        (child, pid)
    };

    let (mut old, pid) = window();
    let warned = fld_claude(&host, &[], &host.root).await;
    assert!(warned.status.success(), "{}", text(&warned.stderr));
    let line = format!(
        "warning: the last session of main is still open in process {pid}; close that window, because two windows on one session split its conversation\n"
    );
    assert!(
        text(&warned.stdout).starts_with(&line),
        "{}",
        text(&warned.stdout)
    );

    let kept = fld_claude(&host, &["--keep-others"], &host.root).await;
    assert!(
        text(&kept.stdout).starts_with(&line),
        "{}",
        text(&kept.stdout)
    );
    // The user's own session arguments resume another session than the open one.
    let own = ["--", "--resume", "0f8e2c1a-5b7d-4c3e-9a1f-2d4b6c8e0a13"];
    let other = fld_claude(&host, &own, &host.root).await;
    assert!(other.status.success(), "{}", text(&other.stderr));
    assert!(!text(&other.stdout).contains("still open"));

    old.kill().await.unwrap();
    let ended = fld_claude(&host, &[], &host.root).await;
    assert!(ended.status.success(), "{}", text(&ended.stderr));
    assert!(!text(&ended.stdout).contains("still open"));

    // `fld new` resumes no session, so it has nothing to warn about.
    let (_other, _) = window();
    let new = fld(&host, &["new"], &host.root).await;
    assert!(new.status.success(), "{}", text(&new.stderr));
    assert!(!text(&new.stdout).contains("still open"));
    guard.stop().await;
}

/// The files below `relative` in `root`, each as a path relative to `root`.
#[cfg(test)]
fn files_below(root: &Path, relative: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(root.join(relative)) else {
        return found;
    };
    for entry in entries {
        let path = relative.join(entry.unwrap().file_name());
        if root.join(&path).is_dir() {
            found.extend(files_below(root, &path));
        } else {
            found.push(path);
        }
    }
    found
}
