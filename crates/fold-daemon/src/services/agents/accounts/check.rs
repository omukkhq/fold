use std::io::{self, Read as _};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use fold_core::accounts::{
    ACCOUNT_ENV, AccountName, OAUTH_TOKEN_ENV, OVERRIDING_ENV, TOKEN_CHECK_PROMPT,
    TOKEN_CHECK_TIMEOUT, TokenCheck, TokenCheckRun, Unchecked, token_check,
};
use fold_core::config::{ANTHROPIC, Runtime};
use fold_core::{FoldError, Timestamp, codes};

use super::lifecycle::{self, LoginKey};
use super::{Binding, binding, not_found};

/// The variables of a Claude Code session, or of an omp main window, that a check's turn never takes, besides the ones that rank above the token ([`OVERRIDING_ENV`]): the check is no session of the caller's, and a token of an account fold gave the caller is not the one it checks.
const CHECK_DROPPED_ENV: [&str; 11] = [
    ACCOUNT_ENV,
    "FOLD_NATIVE_ACCOUNT",
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "FOLD_OMP_INBOX",
    "FOLD_OMP_INBOX_KEY",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_SSE_PORT",
    "CLAUDE_CONFIG_DIR",
];

/// The most bytes fold reads of the check's output: its result is one short JSON object.
const MAX_CHECK_OUTPUT: u64 = 1024 * 1024;

/// Runs the one small paid turn that checks a Claude Code login (see [`token_check`]): the smallest model, no tools, no MCP server, no saved session, a temporary working folder and [`TOKEN_CHECK_TIMEOUT`]. A setup token goes only into the process's environment, with a temporary Claude Code folder; a native login runs in its own folder. A `claude` that cannot run, or that runs too long, leaves the login unchecked. Blocking.
pub fn check_with_claude(claude: &Path, login: &Binding, name: &AccountName) -> TokenCheck {
    let Ok(dir) = tempfile::Builder::new()
        .prefix("fold-token-check-")
        .tempdir()
    else {
        return TokenCheck::Unchecked(Unchecked::NoAnswer);
    };
    let output = dir.path().join("result.json");
    let mcp = dir.path().join("mcp.json");
    if std::fs::write(&mcp, b"{\"mcpServers\":{}}\n").is_err() {
        return TokenCheck::Unchecked(Unchecked::NoAnswer);
    }
    let mut command = Command::new(claude);
    command
        .args([
            "-p",
            "--output-format",
            "json",
            "--model",
            "haiku",
            "--tools",
            "",
            "--strict-mcp-config",
            "--mcp-config",
        ])
        .arg(&mcp)
        .args(["--no-session-persistence", "--max-turns", "1"])
        .arg(TOKEN_CHECK_PROMPT)
        .current_dir(dir.path())
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    for variable in OVERRIDING_ENV.iter().chain(CHECK_DROPPED_ENV.iter()) {
        command.env_remove(variable);
    }
    match login {
        Binding::Token(token) => {
            let config = dir.path().join("claude");
            if std::fs::create_dir(&config).is_err() {
                return TokenCheck::Unchecked(Unchecked::NoAnswer);
            }
            command
                .env("CLAUDE_CONFIG_DIR", &config)
                .env(OAUTH_TOKEN_ENV, token.expose());
        }
        Binding::Native(_) => login.apply(&mut command, name),
    }
    match run_bounded(&mut command, &output, TOKEN_CHECK_TIMEOUT) {
        Ok(run) => token_check(run.as_ref()),
        Err(why) => TokenCheck::Unchecked(why),
    }
}

/// The result of `command` as `--output-format json` writes it into the file `output`, `None` when it wrote no result; an error when it cannot start or runs past `timeout`, which kills its process group. The output goes into a file, not a pipe, so a process that the turn left running cannot hold the read open. The exit status is not read: Claude Code exits with 1 after a result that is an error, and the result says why.
pub fn run_bounded(
    command: &mut Command,
    output: &Path,
    timeout: Duration,
) -> Result<Option<TokenCheckRun>, Unchecked> {
    use std::os::unix::process::CommandExt as _;
    let file = std::fs::File::create(output).map_err(|_| Unchecked::NoAnswer)?;
    let mut child = command
        .stdout(file)
        .process_group(0)
        .spawn()
        .map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => Unchecked::NotFound,
            _ => Unchecked::NoAnswer,
        })?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(None) => {
                kill_group(&mut child);
                return Err(Unchecked::Timeout);
            }
            Err(_) => {
                kill_group(&mut child);
                return Err(Unchecked::NoAnswer);
            }
        }
    }
    let mut bytes = Vec::new();
    std::fs::File::open(output)
        .and_then(|file| file.take(MAX_CHECK_OUTPUT).read_to_end(&mut bytes))
        .map_err(|_| Unchecked::NoAnswer)?;
    Ok(check_result(&String::from_utf8_lossy(&bytes)))
}

/// Kills a check's process and every process of its group, and reaps it. The group is the child's own (`process_group(0)`) and the child is not reaped yet, so its id still names that group.
pub fn kill_group(child: &mut std::process::Child) {
    if let Some(group) = i32::try_from(child.id())
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// The `result` object in Claude Code's output, the last one when it wrote several lines.
pub fn check_result(output: &str) -> Option<TokenCheckRun> {
    output.lines().rev().find_map(|line| {
        let value: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
        if value["type"] != "result" {
            return None;
        }
        let usage = &value["usage"];
        let tokens = [
            "input_tokens",
            "output_tokens",
            "cache_creation_input_tokens",
            "cache_read_input_tokens",
        ]
        .iter()
        .map(|field| usage[field].as_u64().unwrap_or(0))
        .fold(0_u64, u64::saturating_add);
        Some(TokenCheckRun {
            is_error: value["is_error"].as_bool().unwrap_or(true),
            text: value["result"].as_str().map(str::to_owned),
            reached_model: tokens > 0,
            refused_login: fold_core::turn_waits::is_refused_login(
                value["api_error_status"].as_u64(),
                value["api_error_type"].as_str(),
            ),
        })
    })
}

/// The refusal of a verification whose turn the provider refused. The login stays as it is, Not verified.
pub fn login_rejected(name: &AccountName) -> FoldError {
    FoldError::new(
        codes::ACCOUNT_TOKEN_REJECTED,
        format!("Claude Code's login {name} was refused by the provider; it stays Not verified"),
    )
    .with_hint(format!(
        "sign in again with `fld account login {name} --again`, or give a new token with `fld account update {name}`"
    ))
    .with_details([("account", serde_json::json!(name.as_str()))])
}

/// Runs the paid check of the Claude Code login of `name` with the program `claude`, and records the registration as verified when the model answered. A refused login is an error; an unclear result is returned, and the login stays Not verified. Blocking.
pub fn verify_claude(
    dir: &Path,
    claude: &Path,
    name: &AccountName,
    now: Timestamp,
) -> Result<TokenCheck, FoldError> {
    let (stamp, login) = binding(dir, name)?.ok_or_else(|| not_found(name))?;
    match check_with_claude(claude, &login, name) {
        TokenCheck::Rejected => Err(login_rejected(name)),
        TokenCheck::Works => {
            lifecycle::mark_verified(
                dir,
                &LoginKey::new(Runtime::Claude, ANTHROPIC, name),
                stamp.added_at,
                now,
                None,
            )?;
            Ok(TokenCheck::Works)
        }
        unclear => Ok(unclear),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_check_reads_claude_codes_result_and_its_usage() {
        let refused = r#"{"type":"result","subtype":"success","is_error":true,"result":"Invalid API key · Please run /login","usage":{"input_tokens":0,"output_tokens":0}}"#;
        assert_eq!(
            check_result(&format!("noise\n{refused}\n")),
            Some(TokenCheckRun {
                is_error: true,
                text: Some("Invalid API key · Please run /login".to_owned()),
                reached_model: false,
                refused_login: false,
            })
        );
        let recorded = check_result(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/claude/login_refused_result.json"
        )))
        .unwrap();
        assert!(recorded.refused_login && recorded.is_error && !recorded.reached_model);
        assert_eq!(token_check(Some(&recorded)), TokenCheck::Rejected);
        let unknown = check_result(
            r#"{"type":"result","is_error":true,"result":"Some new wording","api_error_status":401,"usage":{"input_tokens":0}}"#,
        );
        assert_eq!(token_check(unknown.as_ref()), TokenCheck::Rejected);
        let answered = r#"{"type":"result","is_error":false,"result":"ok","usage":{"input_tokens":3,"output_tokens":1}}"#;
        assert_eq!(
            token_check(check_result(answered).as_ref()),
            TokenCheck::Works
        );
        assert_eq!(check_result("{\"type\":\"system\"}\nnot json"), None);
    }

    #[test]
    fn a_claude_that_cannot_run_or_runs_too_long_leaves_the_login_unchecked() {
        let token =
            fold_core::accounts::check_token("sk-ant-oat01-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
                .unwrap();
        let name = AccountName::parse("work-a").unwrap();
        assert_eq!(
            check_with_claude(
                Path::new("/nonexistent/claude"),
                &Binding::Token(token),
                &name
            ),
            TokenCheck::Unchecked(Unchecked::NotFound)
        );
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("result.json");
        let started = Instant::now();
        let mut slow = Command::new("sh");
        slow.args(["-c", "sleep 30 & sleep 30"]);
        assert_eq!(
            run_bounded(&mut slow, &output, Duration::from_millis(200)),
            Err(Unchecked::Timeout)
        );
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the turn is killed at the timeout"
        );

        let started = Instant::now();
        let mut left = Command::new("sh");
        left.stderr(Stdio::null()).args([
            "-c",
            r#"sleep 15 </dev/null 2>/dev/null & echo '{"type":"result","is_error":false,"result":"ok","usage":{"input_tokens":3}}'"#,
        ]);
        let run = run_bounded(&mut left, &output, Duration::from_secs(20))
            .unwrap()
            .unwrap();
        assert!(run.reached_model && !run.is_error, "{run:?}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "a process the turn left running does not hold the read"
        );
    }
}
