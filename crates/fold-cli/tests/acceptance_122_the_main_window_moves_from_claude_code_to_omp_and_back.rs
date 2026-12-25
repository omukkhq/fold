#![cfg(test)]

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use rmcp::model::CallToolRequestParams;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::net::UnixListener;
use tokio::process::Command;

use crate::common::{Client, DaemonGuard, Host, adapter, daemons, feed, list_agents};

/// A stand-in for the user's `claude`: it prints its arguments and the fold variables, and keeps an empty transcript for its session as Claude Code does.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
if [ "$1" = --version ]; then echo '2.1.351 (Claude Code)'; exit 0; fi
printf 'FOLD_AGENT=%s\n' "$FOLD_AGENT"
printf 'FOLD_AGENT_TAGS=%s\n' "$FOLD_AGENT_TAGS"
session=99999999-9999-4999-8999-999999999999
while [ $# -gt 0 ]; do
  case "$1" in --session-id|--resume) session="$2" ;; esac
  shift
done
folder="${CLAUDE_CONFIG_DIR:-$HOME/.claude}/projects/$(pwd -P | sed 's/[^a-zA-Z0-9]/-/g')"
mkdir -p "$folder" && : > "$folder/$session.jsonl"
"#;

/// A stand-in for `omp`: it prints its version, the person's theme settings when fold reads them, and otherwise its arguments, its folder, the text of its bash tool's shell file in hex, and its environment, one per line.
const FAKE_OMP: &str = r#"#!/bin/sh
if [ "$1" = "--version" ]; then printf 'omp/19.8.9\n'; exit 0; fi
if [ "$1" = "config" ]; then printf '{"theme.dark":{"value":"dracula","type":"string"},"compaction.enabled":{"value":false}}\n'; exit 0; fi
for arg in "$@"; do printf 'arg %s\n' "$arg"; done
printf 'cwd %s\n' "$(pwd -P)"
printf 'shell %s\n' "$(od -An -v -tx1 < "$FOLD_OMP_SHELL" | tr -d ' \n')"
env | sed 's/^/env /'
"#;

fn fake_bin(host: &Host) -> PathBuf {
    let bin = host.dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for (name, text) in [("claude", FAKE_CLAUDE), ("omp", FAKE_OMP)] {
        let program = bin.join(name);
        std::fs::write(&program, text).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    bin
}

fn fld(host: &Host, args: &[&str]) -> Command {
    let mut command = host.fold(args, &host.root);
    command
        .env(
            "PATH",
            format!(
                "{}:{}",
                fake_bin(host).display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("FOLD_HUMAN", "ana")
        .env_remove("FOLD_AGENT_TAGS")
        .env_remove("FOLD_KEEP_OTHERS")
        .env_remove("CLAUDE_CODE_PROJECT_DIR_NAME");
    command
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

/// Sets the runtime of the main role, as the person does in Settings before each start.
fn main_runtime(host: &Host, runtime: &str) {
    let config = match runtime {
        "omp" => "[roles.main]\nruntime = \"omp\"\nmodel = \"anthropic/claude-opus-5-5\"\n",
        _ => "[roles.main]\nruntime = \"claude\"\n",
    };
    std::fs::write(host.root.join(".fold/config.toml"), config).unwrap();
}

/// A window's inbox socket, as Claude Code binds it, or as fold's extension binds it in an omp window.
fn inbox(host: &Host, name: &str) -> (PathBuf, UnixListener) {
    let path = host.dir.path().join(name);
    (path.clone(), UnixListener::bind(&path).unwrap())
}

/// Runs `command` while `during` answers what it asks, and gives its output; a command that ends first fails the test with what it wrote.
async fn while_running(mut command: Command, during: impl Future<Output = ()>) -> Output {
    let child = command.spawn().unwrap();
    let pid = child.id().unwrap();
    let output = child.wait_with_output();
    tokio::pin!(output);
    tokio::select! {
        () = during => {}
        ended = &mut output => panic!("ended before its question was answered: {ended:?}"),
        () = tokio::time::sleep(Duration::from_secs(30)) => {
            let _ = rustix::process::kill_process(
                rustix::process::Pid::from_raw(i32::try_from(pid).unwrap()).unwrap(),
                rustix::process::Signal::TERM,
            );
            panic!("its question got no answer: {:?}", output.await);
        }
    }
    output.await.unwrap()
}

/// The next frame the daemon posts to `listener`: its auth line's token and its notice text. A connection without a line is the daemon's check that the window still listens, which the extension drops too.
async fn next_notice(listener: &UnixListener) -> (String, String) {
    let mut frame = String::new();
    while frame.is_empty() {
        let (mut stream, _) = tokio::time::timeout(Duration::from_secs(60), listener.accept())
            .await
            .expect("fold posts a notice")
            .unwrap();
        stream.read_to_string(&mut frame).await.unwrap();
    }
    let mut lines = frame
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap());
    let auth = lines.next().unwrap();
    let notice = lines.next().unwrap();
    assert_eq!(auth["type"], "auth");
    assert_eq!(notice["type"], "user");
    (
        auth["token"].as_str().unwrap().to_owned(),
        notice["message"]["content"].as_str().unwrap().to_owned(),
    )
}

async fn call(client: &Client, tool: &str, arguments: Value) -> Value {
    let Value::Object(arguments) = arguments else {
        panic!("tool arguments are an object");
    };
    let result = client
        .call_tool(CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments))
        .await
        .unwrap();
    assert_ne!(result.is_error, Some(true), "{tool}: {result:?}");
    serde_json::from_str(&result.content[0].as_text().unwrap().text).unwrap()
}

/// The Claude Code window's `fld mcp` with its inbox.
fn claude_adapter(host: &Host, inbox: &Path) -> Command {
    let mut command = host.fold(&["mcp"], &host.root);
    command
        .env("FOLD_AGENT", "main")
        .env("FOLD_AGENT_TAGS", "main")
        .env("CLAUDE_CODE_MESSAGING_SOCKET", inbox)
        .env("CLAUDE_CODE_MESSAGING_TOKEN", "0123456789abcdef")
        .env_remove("FOLD_KEEP_OTHERS");
    command
}

/// A Claude Code hook of the window with `inbox`.
async fn claude_hook(host: &Host, name: &str, inbox: &Path, stdin: &Value) -> Output {
    let mut command = host.fold(&["hook", name], &host.root);
    command
        .env("FOLD_AGENT", "main")
        .env("CLAUDE_CODE_MESSAGING_SOCKET", inbox)
        .env("CLAUDE_CODE_MESSAGING_TOKEN", "0123456789abcdef");
    run(command, stdin).await
}

/// What the omp window's process got from `fld omp`: the fake's arguments, folder and environment.
struct Window {
    args: Vec<String>,
    cwd: PathBuf,
    /// The text of the file that `FOLD_OMP_SHELL` names: the person's environment for the agent's shell.
    shell: String,
    env: BTreeMap<String, String>,
}

impl Window {
    fn of(output: &Output) -> Self {
        assert!(output.status.success(), "{}", text(&output.stderr));
        let mut window = Self {
            args: Vec::new(),
            cwd: PathBuf::new(),
            shell: String::new(),
            env: BTreeMap::new(),
        };
        for line in text(&output.stdout).lines() {
            if let Some(arg) = line.strip_prefix("arg ") {
                window.args.push(arg.to_owned());
            } else if let Some(cwd) = line.strip_prefix("cwd ") {
                window.cwd = PathBuf::from(cwd);
            } else if let Some(hex) = line.strip_prefix("shell ") {
                let bytes: Vec<u8> = (0..hex.len())
                    .step_by(2)
                    .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
                    .collect();
                window.shell = String::from_utf8(bytes).unwrap();
            } else if let Some((name, value)) = line
                .strip_prefix("env ")
                .and_then(|pair| pair.split_once('='))
            {
                window.env.insert(name.to_owned(), value.to_owned());
            }
        }
        window
    }

    fn flag(&self, flag: &str) -> &str {
        let at = self.args.iter().position(|arg| arg == flag).unwrap();
        &self.args[at + 1]
    }

    /// A process that omp starts in the window: in the project folder that `--cwd` names, with the window's environment and nothing else.
    fn process(&self, host: &Host, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_fld"));
        command
            .args(args)
            .current_dir(&host.root)
            .env_clear()
            .envs(&self.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    }

    /// `fld hook <name> --runtime omp`, as fold's extension runs it.
    async fn hook(&self, host: &Host, name: &str, stdin: &Value) -> Output {
        run(
            self.process(host, &["hook", name, "--runtime", "omp"]),
            stdin,
        )
        .await
    }
}

async fn run(mut command: Command, stdin: &Value) -> Output {
    let mut child = command.spawn().unwrap();
    feed(&mut child, &stdin.to_string()).await;
    let output = child.wait_with_output().await.unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    output
}

fn answer(output: &Output) -> Value {
    assert_eq!(text(&output.stderr), "");
    serde_json::from_slice(&output.stdout).unwrap()
}

/// Waits for an adapter that fold took over to end, and gives what it wrote to stderr.
async fn ended(child: &mut tokio::process::Child) -> String {
    let status = tokio::time::timeout(Duration::from_secs(20), child.wait())
        .await
        .expect("fold closes the taken-over connection and refuses its reconnect")
        .unwrap();
    assert!(!status.success());
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .await
        .unwrap();
    stderr
}

/// Scenario 122: the person's main window moves from Claude Code to omp and back. `fld omp` starts the person's own omp window in fold's isolation, and fold's extension in that window takes the main role at the window's start, before omp has started the window's `fld mcp`. Each takeover first asks the live window for its hand-off note through its inbox. The window that lost the role keeps nothing: fold closes its MCP connection and refuses its reconnect, and its late prompt and tool call are refused, in either direction.
#[tokio::test(flavor = "multi_thread")]
async fn acceptance_122_the_main_window_moves_from_claude_code_to_omp_and_back() {
    let host = Host::new().await;
    let own = host.dir.path().join(".omp/agent");
    std::fs::create_dir_all(&own).unwrap();
    std::fs::write(own.join("config.yml"), "theme:\n  dark: dracula\n").unwrap();
    std::fs::write(own.join("keybindings.yml"), "app.history.search: []\n").unwrap();

    // The person works in a Claude Code window.
    main_runtime(&host, "claude");
    let first = fld(&host, &["claude"]).output().await.unwrap();
    assert!(first.status.success(), "{}", text(&first.stderr));
    let guard = DaemonGuard(daemons(&host.default_socket()));
    let (claude_inbox, claude_listener) = inbox(&host, "claude-1.sock");
    let (claude, mut claude_child) = adapter(claude_adapter(&host, &claude_inbox)).await;
    list_agents(&claude).await;

    // `fld omp` asks the Claude Code window for its note first, and that window writes it.
    main_runtime(&host, "omp");
    let launched = while_running(fld(&host, &["omp"]), async {
        let (token, notice) = next_notice(&claude_listener).await;
        assert_eq!(token, "0123456789abcdef");
        assert!(notice.contains("Call write_handoff now"), "{notice}");
        call(
            &claude,
            "write_handoff",
            json!({"text": "Decided: the login form ships first."}),
        )
        .await;
    })
    .await;
    let stdout = text(&launched.stdout);
    assert!(
        stdout.starts_with("this session takes over the live main session of main, whose fold tools stop; to keep both connected, run `fld omp --keep-others`\n"),
        "{stdout}"
    );
    let window = Window::of(&launched);

    // omp runs in fold's isolation: an empty folder of fold, the project as --cwd, fold's settings, extension, MCP server and session, and no variable of the person's own but the terminal's.
    let omp_dir = host.root.join(".fold/omp-main");
    assert_eq!(window.cwd, omp_dir.join("launch").canonicalize().unwrap());
    assert_eq!(window.flag("--cwd"), host.root.to_str().unwrap());
    assert_eq!(window.flag("--only-mcp"), "fold");
    assert_eq!(window.flag("--model"), "anthropic/claude-opus-5-5");
    assert_eq!(
        window.flag("--session-dir"),
        omp_dir.join("sessions").to_str().unwrap()
    );
    let session = window.flag("--session-id").to_owned();
    let extension = std::fs::read_to_string(window.flag("--trusted-extension")).unwrap();
    assert!(extension.contains("export default function fold(pi)"));
    let overlay: Value =
        serde_json::from_str(&std::fs::read_to_string(window.flag("--config")).unwrap()).unwrap();
    assert_eq!(overlay["mcp"]["shared"], false);
    assert_eq!(overlay["launch"]["enabled"], false);
    assert_eq!(
        overlay["theme"],
        json!({"dark": "dracula"}),
        "the person's theme and only it"
    );
    assert!(overlay.get("compaction").is_none());
    let home = PathBuf::from(&window.env["HOME"]);
    assert_ne!(home, host.dir.path());
    assert_eq!(
        std::fs::read_to_string(home.join(".omp/agent/keybindings.yml")).unwrap(),
        "app.history.search: []\n"
    );
    let server: Value =
        serde_json::from_str(&std::fs::read_to_string(home.join(".omp/agent/mcp.json")).unwrap())
            .unwrap();
    assert_eq!(server["mcpServers"]["fold"]["args"], json!(["mcp"]));
    assert!(
        server["mcpServers"]["fold"]["env"]["FOLD_MCP_TOOLS"].is_string(),
        "{server}"
    );
    // omp keeps fold's HOME, and the agent's shell gets the person's back before each command from a file of the person alone outside the project.
    let shell_file = PathBuf::from(&window.env["FOLD_OMP_SHELL"]);
    assert_eq!(
        window.env["PI_SHELL_PREFIX"],
        format!(". '{}';", shell_file.display())
    );
    assert!(
        !shell_file.starts_with(&host.root),
        "{}",
        shell_file.display()
    );
    assert_eq!(
        std::fs::metadata(&shell_file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(
        window
            .shell
            .starts_with(&format!("export HOME='{}';\n", host.dir.path().display())),
        "{}",
        window.shell
    );
    for name in ["FOLD_AGENT", "FOLD_AGENT_TAGS"] {
        assert_eq!(window.env[name], "main");
    }
    assert!(!window.env.contains_key("XDG_CONFIG_HOME"));
    assert!(!window.env.contains_key("FOLD_KEEP_OTHERS"));
    let window_inbox = PathBuf::from(&window.env["FOLD_OMP_INBOX"]);
    let key = window.env["FOLD_OMP_INBOX_KEY"].clone();

    // The window's start: the extension binds its inbox and runs the session-start hook, which takes over the Claude Code window before omp has started the window's `fld mcp`.
    let omp_listener = UnixListener::bind(&window_inbox).unwrap();
    let start = json!({"cwd": host.root, "session_id": session, "source": "startup"});
    let started = answer(&window.hook(&host, "session-start", &start).await);
    assert_eq!(started["lost"], false);
    assert!(
        started["context"]
            .as_str()
            .unwrap()
            .contains("the login form ships first"),
        "{started}"
    );
    assert!(
        ended(&mut claude_child)
            .await
            .contains("main_session_taken_over")
    );
    let (_, farewell) = next_notice(&claude_listener).await;
    assert!(
        farewell.contains("a newer main session took over this main session"),
        "{farewell}"
    );
    let late = claude_hook(
        &host,
        "user-prompt-submit",
        &claude_inbox,
        &json!({"session_id": "late", "cwd": host.root, "hook_event_name": "UserPromptSubmit", "prompt": "go on"}),
    )
    .await;
    let blocked = answer(&late);
    assert_eq!(blocked["decision"], "block");

    // The window's first fold tool call starts its `fld mcp`, which connects as the window and takes over nothing of it.
    let (omp, omp_child) = adapter(window.process(&host, &["mcp"])).await;
    list_agents(&omp).await;
    let prompt = json!({"cwd": host.root, "session_id": session, "prompt": "plan the release"});
    let through = window.hook(&host, "user-prompt-submit", &prompt).await;
    assert_eq!(text(&through.stdout), "", "the window holds the role");
    // Once omp counts the session's context past the main role's `handoff_at`, the prompt gets the hand-off note, once, and again after a `/clear`, which keeps omp's session id.
    let large = json!({"cwd": host.root, "session_id": session, "prompt": "go on", "context_tokens": 190_000, "context_window": 200_000});
    let due = answer(&window.hook(&host, "user-prompt-submit", &large).await);
    assert!(
        due["context"].as_str().unwrap().contains("write_handoff"),
        "{due}"
    );
    let once = window.hook(&host, "user-prompt-submit", &large).await;
    assert_eq!(text(&once.stdout), "");
    let clear = json!({"cwd": host.root, "session_id": session, "source": "clear"});
    let cleared = answer(&window.hook(&host, "session-start", &clear).await);
    assert_eq!(cleared["lost"], false);
    let again = answer(&window.hook(&host, "user-prompt-submit", &large).await);
    assert_eq!(again, due);
    let into_main = json!({"cwd": host.root, "session_id": session, "tool_name": "write", "path": "src/main.rs"});
    let refused = answer(&window.hook(&host, "pre-tool-use", &into_main).await);
    assert_eq!(refused["block"], true);
    let own_workspace = json!({"cwd": host.root, "session_id": session, "tool_name": "edit", "path": ".fold/ws/main/src/main.rs"});
    assert_eq!(
        text(
            &window
                .hook(&host, "pre-tool-use", &own_workspace)
                .await
                .stdout
        ),
        ""
    );
    let compacting = answer(
        &window
            .hook(
                &host,
                "pre-compact",
                &json!({"cwd": host.root, "session_id": session}),
            )
            .await,
    );
    assert!(
        compacting["context"]
            .as_str()
            .unwrap()
            .contains("the login form ships first"),
        "{compacting}"
    );
    // omp may stop the window's server between calls; the window keeps the role without it.
    omp.cancel().await.unwrap();
    drop(omp_child);

    // Back to Claude Code: `fld claude` asks the omp window for its note through the window's own inbox, with the window's key, and the window's next fold tool call writes it.
    main_runtime(&host, "claude");
    let mut omp_again = None;
    let back = while_running(fld(&host, &["claude"]), async {
        let (token, notice) = next_notice(&omp_listener).await;
        assert_eq!(token, key);
        assert!(notice.contains("Call write_handoff now"), "{notice}");
        let (client, child) = adapter(window.process(&host, &["mcp"])).await;
        call(
            &client,
            "write_handoff",
            json!({"text": "Decided: omp reviews next."}),
        )
        .await;
        omp_again = Some((client, child));
    })
    .await;
    assert!(back.status.success(), "{}", text(&back.stderr));
    assert!(
        text(&back.stdout).starts_with("this session takes over the live main session of main, whose fold tools stop; to keep both connected, run `fld claude --keep-others`\n"),
        "{}",
        text(&back.stdout)
    );
    let (claude_inbox_2, _claude_listener_2) = inbox(&host, "claude-2.sock");
    let (claude, mut claude_child) = adapter(claude_adapter(&host, &claude_inbox_2)).await;
    list_agents(&claude).await;
    let (_omp, mut omp_child) = omp_again.unwrap();
    assert!(
        ended(&mut omp_child)
            .await
            .contains("main_session_taken_over")
    );
    let (_, farewell) = next_notice(&omp_listener).await;
    assert!(
        farewell.contains("a newer main session took over this main session"),
        "{farewell}"
    );

    // The omp window lost the role: its late prompt, its tool calls and a session switch in it take nothing back, and a new `fld mcp` of it is refused.
    let late = answer(&window.hook(&host, "user-prompt-submit", &prompt).await);
    assert_eq!(late["decision"], "block");
    assert!(
        late["reason"]
            .as_str()
            .unwrap()
            .starts_with("This window lost the main role at "),
        "{late}"
    );
    let read =
        json!({"cwd": host.root, "session_id": session, "tool_name": "read", "path": "README.md"});
    let tool = answer(&window.hook(&host, "pre-tool-use", &read).await);
    assert_eq!(tool["block"], true);
    let switched = answer(
        &window
            .hook(
                &host,
                "session-start",
                &json!({"cwd": host.root, "session_id": session, "source": "new"}),
            )
            .await,
    );
    assert_eq!(switched["lost"], true);
    assert!(
        switched["context"]
            .as_str()
            .unwrap()
            .contains("took over this main session"),
        "{switched}"
    );
    let mut refused = window.process(&host, &["mcp"]).spawn().unwrap();
    assert!(
        ended(&mut refused)
            .await
            .contains("main_session_taken_over")
    );
    list_agents(&claude).await;
    assert!(
        claude_child.try_wait().unwrap().is_none(),
        "the Claude Code window keeps the role"
    );

    claude.cancel().await.unwrap();
    claude_child.wait().await.unwrap();
    guard.stop().await;
}
