use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use fold_core::ProjectConfig;
use serde_json::Value;
use tempfile::TempDir;

const TOKEN_A: &str = "sk-ant-oat01-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TOKEN_B: &str = "sk-ant-oat01-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// HOME and the XDG directories in one temporary directory.
#[cfg(test)]
struct Sandbox {
    dir: TempDir,
    fixtures_only: bool,
}

#[cfg(test)]
impl Sandbox {
    fn new() -> Self {
        let sandbox = Self {
            dir: TempDir::new().unwrap(),
            fixtures_only: false,
        };
        fs::create_dir_all(sandbox.path("config/fold")).unwrap();
        fs::set_permissions(
            sandbox.path("config/fold"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        fs::write(
            sandbox.path("config/fold/daemon.toml"),
            "listen = \"127.0.0.1:0\"\n",
        )
        .unwrap();
        sandbox.fake_claude();
        sandbox
    }

    /// A stand-in for `claude` first on the sandbox's `PATH`, so no test runs the real one. For the token check's turn it writes the result in `check-result.json`, or one the model answered, and appends one line per run to `check-runs`: which test token its environment held, whether a variable that outranks the token was left, whether it ran in a temporary folder outside the sandbox's home, whether any argument holds a token, and the MCP config it was given.
    fn fake_claude(&self) {
        fs::create_dir_all(self.path("bin")).unwrap();
        let script = format!(
            r#"#!/bin/sh
if [ "$*" = --version ]; then
  echo '2.1.348 (Claude Code)'
  exit 0
fi
if [ "$1" = auth ]; then
  fixture='{fixture}'
  echo "$*" >> "$fixture/auth-runs"
  case "$CLAUDE_CONFIG_DIR" in "$fixture"/data/fold/accounts/native-*) ;; *) exit 11 ;; esac
  [ "$CLAUDE_CONFIG_DIR" = "$(pwd -P)" ] || exit 12
  [ -z "$ANTHROPIC_API_KEY$ANTHROPIC_AUTH_TOKEN$CLAUDE_CODE_OAUTH_TOKEN$ANTHROPIC_BASE_URL$CLAUDE_CODE_USE_VERTEX$CLAUDE_CODE_USE_BEDROCK$CLAUDE_CODE_USE_FOUNDRY$CLAUDE_CODE_SESSION_ID" ] || exit 13
  [ "$FOLD_NATIVE_ACCOUNT" = 1 ] && [ "$FOLD_ACCOUNT" = work ] || exit 14
  case "$*" in
    "auth login")
      [ -t 0 ] && [ ! -e .credentials.json ] || exit 15
      umask 077
      if [ ! -f "$fixture/no-credentials" ]; then
        echo '{{"fixture":"{TOKEN_A}"}}' > .credentials.json
      fi
      if [ -f "$fixture/cancel" ]; then exit 1; fi ;;
    "auth status --json")
      if [ -t 0 ]; then exit 16; fi
      echo '{TOKEN_B}' >&2
      if [ -f "$fixture/status" ]; then
        IFS= read -r status < "$fixture/status"
        printf '%s\n' "$status"
      else
        echo '{{"loggedIn":true,"authMethod":"claude.ai","email":"{TOKEN_A}"}}'
      fi
      if [ -f "$fixture/status-failed" ]; then exit 1; fi ;;
    *) exit 17 ;;
  esac
  exit 0
fi
case "$CLAUDE_CODE_OAUTH_TOKEN" in
  {TOKEN_A}) token=A ;;
  {TOKEN_B}) token=B ;;
  *) token=none ;;
esac
outranked=no
[ -n "$ANTHROPIC_API_KEY$ANTHROPIC_AUTH_TOKEN" ] && outranked=yes
case "$CLAUDE_CONFIG_DIR" in
  "$(pwd -P)"/*) config=temp ;;
  *) config=other ;;
esac
argument=no
mcp=none
previous=
for arg in "$@"; do
  case "$arg" in *sk-ant-*) argument=yes ;; esac
  [ "$previous" = "--mcp-config" ] && mcp=$(tr -d ' \n' < "$arg")
  previous=$arg
done
echo "token=$token outranked=$outranked config=$config argument=$argument mcp=$mcp args=$*" >> '{runs}'
if [ -f '{result}' ]; then
  cat '{result}'
  if [ -f '{exit}' ]; then exit "$(cat '{exit}')"; fi
else
  echo '{{"type":"result","subtype":"success","is_error":false,"result":"ok","usage":{{"input_tokens":12,"output_tokens":2}}}}'
fi
"#,
            fixture = self.dir.path().canonicalize().unwrap().display(),
            runs = self.path("check-runs").display(),
            result = self.path("check-result.json").display(),
            exit = self.path("check-exit").display(),
        );
        let program = self.path("bin/claude");
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn fake_omp(&mut self) {
        self.fixtures_only = true;
        // The Claude fixture uses these two programs, never an ambient provider CLI.
        std::os::unix::fs::symlink("/bin/cat", self.path("bin/cat")).unwrap();
        std::os::unix::fs::symlink("/usr/bin/tr", self.path("bin/tr")).unwrap();
        std::os::unix::fs::symlink("/usr/bin/readlink", self.path("bin/readlink")).unwrap();
        fs::create_dir_all(self.path("home")).unwrap();
        fs::set_permissions(self.path("home"), fs::Permissions::from_mode(0o700)).unwrap();
        let program = self.path("bin/omp");
        fs::write(
            &program,
            r#"#!/bin/sh
case "$*" in *"--mode rpc"*|*"models --json"*) [ -f offline.yml ] || exit 1 ;; *) [ "$PWD" = / ] || exit 1 ;; esac
[ -z "$OPENAI_API_KEY$OPENAI_BASE_URL$OMP_PROFILE$OMP_AUTH_BROKER_TOKEN$OMP_AUTH_BROKER_URL$OMP_AUTH_GATEWAY_URL$PI_CODING_AGENT_DIR$FOLD_HUMAN" ] || exit 2
if [ "$1" = --profile ]; then
  profile=$2
  shift 2
fi
if [ "$1" = login ]; then
  [ -z "$XDG_DATA_HOME$PI_NATIVES_DIR" ] || exit 2
else
  # Every other command runs on fold's settings alone: HOME is fold's folder with an empty config.yml,
  # and omp's data folder links to the login's own agent folder in the person's home.
  real=${0%/bin/omp}/home
  agent=$real/.omp/agent link=$XDG_DATA_HOME/omp settings=$HOME/.omp/agent/config.yml
  if [ -n "$profile" ]; then
    agent=$real/.omp/profiles/$profile/agent link=$link/profiles/$profile settings=$HOME/.omp/profiles/$profile/agent/config.yml
  fi
  [ "$(readlink "$link")" = "$agent" ] && [ "$(cat "$settings")" = '{}' ] || exit 12
  [ "$PI_NATIVES_DIR" = "$real/.omp/natives" ] || exit 12
  case "$HOME" in "${real%/home}/data/fold/accounts/omp-settings/"*) ;; *) exit 12 ;; esac
  HOME=$real
fi
echo "$profile:$1" >> "$HOME/omp-runs"
case "$*" in
  "models --json --no-extensions --config offline.yml")
    echo '{"models":[{"provider":"anthropic","kind":"chat","id":"claude-x","selector":"anthropic/claude-x","name":"X","pricingStatus":"fixed"},{"provider":"openai-codex","kind":"chat","id":"gpt-6.3-astra","selector":"openai-codex/gpt-6.3-astra","name":"Astra","pricingStatus":"unknown"}]}' ;;
  "--mode rpc --model "*"--no-tools "*"--no-session "*)
    provider=${4%%/*}
    echo '{"type":"ready","protocolVersion":1}'
    IFS= read -r request || exit 9
    [ "$request" = "{\"id\":\"preflight\",\"type\":\"get_logout_accounts\",\"providerId\":\"$provider\"}" ] || exit 10
    if IFS= read -r extra; then exit 11; fi
    id=1
    label=operator@example.invalid
    more=''
    if [ -f "$HOME/replaced" ]; then id=2; fi
    if [ -f "$HOME/swapped" ]; then label=another@example.invalid; fi
    if [ -f "$HOME/api-key" ]; then more=",{\"provider\":\"$provider\",\"type\":\"api_key\",\"credentialId\":3}"; fi
    printf '{"type":"response","command":"get_logout_accounts","id":"preflight","success":true,"data":{"accounts":[{"provider":"%s","type":"oauth","credentialId":%s,"label":"%s","detail":"account private-id"}%s]}}\n' "$provider" "$id" "$label" "$more" ;;
  "login "*)
    # The profile fold-work, or the fresh profile of a new sign-in of the login work.
    case "$profile" in fold-work|fold-work-????????) ;; *) exit 3 ;; esac
    [ -t 0 ] && [ -t 1 ] && [ -t 2 ] || exit 3
    echo operator@example.invalid
    echo 'authorized' > "$HOME/.omp/profiles/$profile/native-login" ;;
  "usage accounts --json --provider "*" --no-extensions")
    provider=$5
    if [ -t 0 ]; then exit 4; fi
    echo 'operator@example.invalid' >&2
    case "$profile" in
      fold-work|fold-work-????????) [ -f "$HOME/.omp/profiles/$profile/native-login" ] || exit 5 ;;
      ""|office) ;;
      *) exit 6 ;;
    esac
    if [ -f "$HOME/response" ]; then
      IFS= read -r response < "$HOME/response"
      printf '%s\n' "$response"
    else
      echo "{\"accounts\":[{\"provider\":\"$provider\",\"identityKey\":\"email:operator@example.invalid|org:private-id\",\"orgName\":\"Example Org\"}]}"
    fi
    if [ -f "$HOME/failed" ]; then exit 7; fi ;;
  *) exit 8 ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Makes the stand-in's next check turns end in Claude Code's error `text`, which reached no model.
    fn check_ends_in(&self, text: &str) {
        let result = serde_json::json!({
            "type": "result",
            "subtype": "success",
            "is_error": true,
            "result": text,
            "usage": {"input_tokens": 0, "output_tokens": 0},
        });
        fs::write(self.path("check-result.json"), format!("{result}\n")).unwrap();
    }

    /// The lines the stand-in wrote, one per check turn.
    fn check_runs(&self) -> Vec<String> {
        fs::read_to_string(self.path("check-runs"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().canonicalize().unwrap().join(name)
    }

    fn accounts(&self) -> PathBuf {
        self.path("data/fold/accounts")
    }

    /// Claude Code's own login in the sandbox's home, as `claude auth login` leaves it.
    fn claude_login(&self) {
        fs::create_dir_all(self.path("home/.claude")).unwrap();
        fs::write(self.path("home/.claude/.credentials.json"), "{}\n").unwrap();
    }

    fn socket(&self) -> PathBuf {
        self.path("fold.sock")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_fld"));
        command
            .args(args)
            .current_dir(self.dir.path())
            .env_clear()
            .env("HOME", self.path("home"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("FOLD_HUMAN", "ana")
            .env(
                "PATH",
                if self.fixtures_only {
                    self.path("bin").into_os_string()
                } else {
                    format!("{}:{}", self.path("bin").display(), system_path()).into()
                },
            )
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
            command.env("LLVM_PROFILE_FILE", profile);
        }
        command
    }

    fn fold(&self, args: &[&str]) -> Output {
        self.command(args).stdin(Stdio::null()).output().unwrap()
    }

    #[cfg(target_os = "linux")]
    fn login(&self) -> Output {
        self.login_with(&["account", "login", "work"])
    }

    #[cfg(target_os = "linux")]
    fn login_with(&self, args: &[&str]) -> Output {
        // The stand-in checks for a terminal but never reads it. Only the fixture is on PATH.
        let terminal = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/ptmx")
            .unwrap();
        let output = self
            .command(args)
            .env("PATH", self.path("bin"))
            .env("FOLD_ACCOUNT", "other")
            .env("CLAUDE_CONFIG_DIR", self.path("home/.claude"))
            .env("ANTHROPIC_API_KEY", TOKEN_B)
            .env("ANTHROPIC_AUTH_TOKEN", TOKEN_B)
            .env("CLAUDE_CODE_OAUTH_TOKEN", TOKEN_B)
            .env("ANTHROPIC_BASE_URL", "https://example.invalid")
            .env("CLAUDE_CODE_USE_VERTEX", "1")
            .env("CLAUDE_CODE_USE_BEDROCK", "1")
            .env("CLAUDE_CODE_USE_FOUNDRY", "1")
            .env("CLAUDE_CODE_SESSION_ID", "other")
            .stdin(terminal)
            .output()
            .unwrap();
        holds_no_token(&output);
        output
    }

    /// `fld <args>` with `input` on its stdin, a pipe.
    fn fold_with_input(&self, args: &[&str], input: &str) -> Output {
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    /// A plain project `app`, registered in the sandbox.
    fn project(&self) -> PathBuf {
        self.named_project("app")
    }

    fn named_project(&self, name: &str) -> PathBuf {
        let project = self.path(name);
        fs::create_dir(&project).unwrap();
        let init = self
            .command(&["init"])
            .current_dir(&project)
            .output()
            .unwrap();
        assert!(init.status.success(), "{init:?}");
        project
    }

    fn preview(&self, plan: Option<&str>) -> Value {
        let mut command = self.command(&["account", "preview", "--json"]);
        if let Some(plan) = plan {
            command.args(["--plan", plan]);
        }
        let output = command.output().unwrap();
        holds_no_token(&output);
        assert!(output.status.success(), "{}", stderr(&output));
        serde_json::from_slice(&output.stdout).unwrap()
    }

    /// `fld serve` on the sandbox socket, its log in `daemon.log`, stopped when the guard drops.
    fn serve(&self) -> Daemon {
        let socket = self.socket();
        let log = fs::File::create(self.path("daemon.log")).unwrap();
        let child = self
            .command(&["serve", "--socket", socket.to_str().unwrap()])
            .env("XDG_RUNTIME_DIR", self.path("run"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap();
        let daemon = Daemon(child);
        let deadline = Instant::now() + Duration::from_secs(20);
        while std::os::unix::net::UnixStream::connect(&socket).is_err() {
            assert!(
                Instant::now() < deadline,
                "the daemon did not open its socket"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        daemon
    }

    fn use_account(&self, project: &Path, name: &str) -> Output {
        let socket = self.socket();
        self.fold(&[
            "account",
            "use",
            name,
            "--socket",
            socket.to_str().unwrap(),
            "--project",
            project.to_str().unwrap(),
        ])
    }
}

#[cfg(test)]
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(test)]
fn system_path() -> String {
    std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned())
}

#[cfg(test)]
fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[cfg(test)]
fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[cfg(test)]
fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// Neither output of `output` holds a token; the check names no token when it fails.
#[cfg(test)]
fn holds_no_token(output: &Output) {
    for token in [TOKEN_A, TOKEN_B] {
        assert!(
            !stdout(output).contains(token) && !stderr(output).contains(token),
            "an output holds a token"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_failed_omp_sign_in_releases_its_empty_profile_so_the_same_name_can_retry() {
    let mut host = Sandbox::new();
    host.fake_omp();
    // The fixture signs in only the profile fold-work, so this name fails inside omp.
    let args = ["account", "login", "other", "--provider", "openai-codex"];
    let login = || {
        let tty = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/ptmx")
            .unwrap();
        host.command(&args).stdin(tty).output().unwrap()
    };
    for _ in 0..2 {
        let failed = login();
        assert!(!failed.status.success());
        assert!(
            stderr(&failed).contains("omp did not complete the sign-in"),
            "{}",
            stderr(&failed)
        );
        assert!(!host.path("home/.omp/profiles/fold-other").exists());
    }
    assert!(!host.accounts().join("omp.json").exists());
    let kept = host.path("home/.omp/profiles/fold-other");
    fs::create_dir_all(&kept).unwrap();
    fs::set_permissions(&kept, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(kept.join("native-login"), "partial").unwrap();
    let refused = login();
    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("delete it, or choose another name"),
        "{}",
        stderr(&refused)
    );
    assert!(kept.join("native-login").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn omp_login_uses_a_fresh_private_profile_and_unlinks_without_removing_native_state() {
    let mut host = Sandbox::new();
    host.fake_omp();
    let args = ["account", "login", "work", "--provider", "openai-codex"];
    assert!(!host.fold(&args).status.success());
    assert!(!host.path("home/omp-runs").exists());
    let login = || {
        let tty = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/ptmx")
            .unwrap();
        host.command(&args)
            .stdin(tty)
            .env("OMP_PROFILE", "other")
            .env("OPENAI_API_KEY", TOKEN_B)
            .env("OPENAI_BASE_URL", "https://example.invalid")
            .env("OMP_AUTH_BROKER_TOKEN", TOKEN_A)
            .env("OMP_AUTH_GATEWAY_URL", "https://example.invalid")
            .env("PI_CODING_AGENT_DIR", host.path("other"))
            .output()
            .unwrap()
    };
    let added = login();
    assert!(added.status.success(), "{}", stderr(&added));
    holds_no_token(&added);
    assert!(!stdout(&added).contains("operator@example.invalid"));
    assert!(!stderr(&added).contains("operator@example.invalid"));
    let profile = host.path("home/.omp/profiles/fold-work");
    let index = host.accounts().join("omp.json");
    assert_eq!(mode(&profile), 0o700);
    assert_eq!(mode(&host.accounts()), 0o700);
    assert_eq!(mode(&index), 0o600);
    let registered = fs::read_to_string(&index).unwrap();
    assert!(!registered.contains("operator@example.invalid"));
    assert!(!registered.contains("private-id"));
    assert!(!registered.contains("Example Org"));
    assert!(!registered.contains(host.path("home").to_str().unwrap()));
    let record: Value = serde_json::from_str(&registered).unwrap();
    assert_eq!(record["accounts"][0]["profile"], "fold-work");
    assert_eq!(record["accounts"][0]["provider"], "openai-codex");
    let listed = host.fold(&["account", "list", "--provider", "openai-codex"]);
    assert!(
        stdout(&listed).contains("\nwork (omp login for openai-codex) linked "),
        "{}",
        stdout(&listed)
    );
    assert!(stdout(&listed).starts_with("default omp's own login for openai-codex"));
    assert!(!stdout(&listed).contains("fold-work"));
    assert!(stdout(&host.fold(&["account", "list"])).is_empty());
    assert!(!login().status.success());
    let settings = host.accounts().join("omp-settings/profile-fold-work");
    assert_eq!(mode(&settings), 0o700);
    // A folder that cannot be removed keeps the registration, so the removal can be tried again.
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o500)).unwrap();
    let refused = host.fold(&["account", "remove", "work", "--provider", "openai-codex"]);
    assert!(!refused.status.success());
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o700)).unwrap();
    let listed = host.fold(&["account", "list", "--provider", "openai-codex"]);
    assert!(stdout(&listed).contains("\nwork (omp login for openai-codex) linked "));
    let detached = host.fold(&["account", "remove", "work", "--provider", "openai-codex"]);
    assert!(detached.status.success(), "{}", stderr(&detached));
    assert!(profile.join("native-login").exists());
    assert!(!settings.exists());
    assert!(
        !login().status.success(),
        "an existing native profile must not be overwritten"
    );
    assert_eq!(
        fs::read_to_string(host.path("home/omp-runs")).unwrap(),
        "fold-work:login\nfold-work:models\nfold-work:usage\nfold-work:--mode\nfold-work:usage\n"
    );
}

#[test]
fn omp_link_rejects_ambiguous_and_mismatched_logins_and_ignores_personal_settings_without_exposing_identity()
 {
    let mut host = Sandbox::new();
    host.fake_omp();
    let args = [
        "account",
        "link",
        "work",
        "--provider",
        "openai-codex",
        "--profile",
        "office",
    ];
    let rejected = || {
        let output = host.fold(&args);
        assert!(!output.status.success());
        assert!(!stdout(&output).contains("operator@example.invalid"));
        assert!(!stderr(&output).contains("operator@example.invalid"));
        assert!(!host.accounts().join("omp.json").exists());
    };
    // omp's own login is the account default and is never linked under a name.
    assert!(
        !host
            .fold(&["account", "link", "work", "--provider", "openai-codex"])
            .status
            .success()
    );
    for bad in [
        r#"{"accounts":[]}"#,
        r#"{"accounts":[{"provider":"openai-codex","identityKey":null}]}"#,
        r#"{"accounts":[{"provider":"openai-codex","identityKey":" "}]}"#,
        r#"{"accounts":[{"provider":"openai","identityKey":"operator@example.invalid"}]}"#,
        r#"{"accounts":[{"provider":"openai-codex","identityKey":"one"},{"provider":"openai-codex","identityKey":"two"}]}"#,
        "operator@example.invalid",
    ] {
        fs::write(host.path("home/response"), bad).unwrap();
        rejected();
    }
    fs::remove_file(host.path("home/response")).unwrap();
    fs::write(host.path("home/failed"), "").unwrap();
    rejected();
    fs::remove_file(host.path("home/failed")).unwrap();
    fs::create_dir_all(host.path("home/.omp/profiles/office/agent")).unwrap();
    for dir in [
        "home/.omp",
        "home/.omp/profiles",
        "home/.omp/profiles/office",
        "home/.omp/profiles/office/agent",
    ] {
        fs::set_permissions(host.path(dir), fs::Permissions::from_mode(0o700)).unwrap();
    }
    // The person's own settings, overrides and dotenv files beside the login never reach fold's omp, so they refuse nothing.
    for file in [
        "home/.env",
        "home/.omp/profiles/office/.env",
        "home/.omp/profiles/office/agent/.env",
        "home/.omp/profiles/office/agent/models.yaml",
    ] {
        fs::write(host.path(file), TOKEN_B).unwrap();
    }
    fs::write(
        host.path("home/.omp/profiles/office/agent/config.yml"),
        "auth:\n  broker:\n    url: https://example.invalid\n",
    )
    .unwrap();
    fs::write(host.path("home/api-key"), "").unwrap();
    rejected();
    fs::remove_file(host.path("home/api-key")).unwrap();
    let added = host.fold(&args);
    assert!(added.status.success(), "{}", stderr(&added));
    assert!(
        !host
            .fold(&[
                "account",
                "link",
                "again",
                "--provider",
                "openai-codex",
                "--profile",
                "office"
            ])
            .status
            .success()
    );
    let index = host.accounts().join("omp.json");
    fs::set_permissions(index, fs::Permissions::from_mode(0o644)).unwrap();
    let unsafe_index = host.fold(&["account", "list", "--provider", "openai-codex"]);
    assert!(!unsafe_index.status.success());
    assert!(stdout(&unsafe_index).is_empty());
}

/// `fld <args>` on a new pseudo-terminal whose first line of input is `answer`, as a person types it.
#[cfg(test)]
#[cfg(target_os = "linux")]
fn at_terminal(host: &Sandbox, args: &[&str], answer: &str) -> Output {
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    let controller = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    grantpt(&controller).unwrap();
    unlockpt(&controller).unwrap();
    let name = ptsname(&controller, Vec::new()).unwrap();
    let terminal = {
        use std::os::unix::fs::OpenOptionsExt as _;
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(rustix::fs::OFlags::NOCTTY.bits() as i32)
            .open(name.to_str().unwrap())
            .unwrap()
    };
    rustix::io::write(&controller, format!("{answer}\n").as_bytes()).unwrap();
    let output = host.command(args).stdin(terminal).output().unwrap();
    holds_no_token(&output);
    output
}

#[cfg(target_os = "linux")]
#[test]
fn an_omp_login_signed_in_again_keeps_its_identity_or_needs_a_yes_and_never_keeps_a_refused_profile()
 {
    let mut host = Sandbox::new();
    host.fake_omp();
    let add = ["account", "login", "work", "--provider", "openai-codex"];
    assert!(at_terminal(&host, &add, "").status.success());
    let again = [
        "account",
        "login",
        "work",
        "--provider",
        "openai-codex",
        "--again",
    ];
    let index = host.accounts().join("omp.json");
    let record =
        || -> Value { serde_json::from_str(&fs::read_to_string(&index).unwrap()).unwrap() };
    let profiles = || {
        let mut names: Vec<String> = fs::read_dir(host.path("home/.omp/profiles"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let first = record()["accounts"][0].clone();

    let same = at_terminal(&host, &again, "");
    assert!(same.status.success(), "{}", stderr(&same));
    assert!(
        stdout(&same).contains("the same identity"),
        "{}",
        stdout(&same)
    );
    let kept = record()["accounts"][0].clone();
    let fresh = kept["profile"].as_str().unwrap().to_owned();
    assert!(fresh.starts_with("fold-work-"), "a fresh profile: {fresh}");
    assert_eq!(kept["identity"], first["identity"]);
    assert_ne!(kept["key"], first["key"], "its agents start new sessions");

    // Another identity is refused at the terminal's no: nothing changes and the new profile is gone.
    fs::write(
        host.path("home/response"),
        r#"{"accounts":[{"provider":"openai-codex","identityKey":"someone-else"}]}"#,
    )
    .unwrap();
    let before = profiles();
    let refused = at_terminal(&host, &again, "n");
    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("account_identity_changed"),
        "{}",
        stderr(&refused)
    );
    assert!(!stderr(&refused).contains("someone-else"));
    assert_eq!(record()["accounts"][0], kept, "fold kept the old login");
    assert_eq!(profiles(), before, "the refused sign-in's profile is gone");

    let accepted = at_terminal(
        &host,
        &[&again[..], &["--accept-new-identity"]].concat(),
        "",
    );
    assert!(accepted.status.success(), "{}", stderr(&accepted));
    assert!(stdout(&accepted).contains("another identity"));
    let moved = record()["accounts"][0].clone();
    assert_ne!(moved["identity"], kept["identity"]);
    assert_ne!(moved["profile"], kept["profile"]);
    let listed = stdout(&host.fold(&["account", "list", "--provider", "openai-codex"]));
    assert!(listed.contains("Not verified"), "{listed}");
    let registered = fs::read_to_string(&index).unwrap();
    assert!(
        !registered.contains("someone-else") && !registered.contains("operator@example.invalid")
    );
}

#[test]
fn omp_selection_rechecks_the_linked_identity_and_guards_removal_for_that_provider_only() {
    let mut host = Sandbox::new();
    host.fake_omp();
    let project = host.project();
    let added = host.fold_with_input(&["account", "add", "work"], TOKEN_A);
    assert!(added.status.success(), "{}", stderr(&added));
    let linked = host.fold(&[
        "account",
        "link",
        "work",
        "--provider",
        "openai-codex",
        "--profile",
        "office",
    ]);
    assert!(linked.status.success(), "{}", stderr(&linked));
    let _daemon = host.serve();
    let select = || {
        host.fold(&[
            "account",
            "use",
            "work",
            "--provider",
            "openai-codex",
            "--socket",
            host.socket().to_str().unwrap(),
            "--project",
            project.to_str().unwrap(),
        ])
    };
    let read = || {
        ProjectConfig::from_toml(&fs::read_to_string(project.join(".fold/config.toml")).unwrap())
            .unwrap()
    };
    fs::write(
        host.path("home/response"),
        r#"{"accounts":[{"provider":"openai-codex","identityKey":"different"}]}"#,
    )
    .unwrap();
    let rejected = select();
    assert!(!rejected.status.success());
    assert!(!stderr(&rejected).contains("operator@example.invalid"));
    assert!(read().account_for("openai-codex").is_none());
    fs::remove_file(host.path("home/response")).unwrap();
    for marker in ["home/api-key", "home/replaced", "home/swapped"] {
        fs::write(host.path(marker), "").unwrap();
        let rejected = select();
        assert!(!rejected.status.success(), "{marker}");
        assert!(!stderr(&rejected).contains("@example.invalid"));
        assert!(read().account_for("openai-codex").is_none());
        fs::remove_file(host.path(marker)).unwrap();
    }
    let selected = select();
    assert!(selected.status.success(), "{}", stderr(&selected));
    let config = read();
    assert_eq!(config.account_for("openai-codex").unwrap().as_str(), "work");
    assert!(config.account.is_none());
    let listed = stdout(&host.fold(&["account", "list", "--provider", "openai-codex"]));
    assert!(
        listed.ends_with(" used by app; omp profile login · Not verified\n"),
        "{listed}"
    );
    let refused = host.fold(&["account", "remove", "work", "--provider", "openai-codex"]);
    assert!(!refused.status.success());
    assert!(stderr(&refused).contains("account_in_use"));
    assert!(host.fold(&["account", "remove", "work"]).status.success());
}

#[cfg(target_os = "linux")]
#[test]
fn an_anthropic_account_holds_one_login_of_each_harness_and_loses_one_at_a_time() {
    let mut host = Sandbox::new();
    host.fake_omp();
    let added = host.fold_with_input(&["account", "add", "work"], TOKEN_A);
    assert!(added.status.success(), "{}", stderr(&added));
    let omp_login = || {
        let tty = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/ptmx")
            .unwrap();
        host.command(&[
            "account",
            "login",
            "work",
            "--provider",
            "anthropic",
            "--runtime",
            "omp",
        ])
        .stdin(tty)
        .output()
        .unwrap()
    };
    // The omp login joins the Claude Code token under the same name.
    let joined = omp_login();
    assert!(joined.status.success(), "{}", stderr(&joined));
    let listed = stdout(&host.fold(&["account", "list"]));
    assert!(listed.contains("work added "), "{listed}");
    assert!(
        listed.contains("\nwork (omp login for anthropic) linked "),
        "{listed}"
    );
    // A second login of the same harness is refused, with the step that frees its place.
    let again = omp_login();
    assert!(!again.status.success());
    assert!(
        stderr(&again).contains("account_exists"),
        "{}",
        stderr(&again)
    );
    assert!(
        stderr(&again).contains("fld account remove work --provider anthropic --runtime omp"),
        "{}",
        stderr(&again)
    );
    let token = host.fold_with_input(&["account", "add", "work"], TOKEN_B);
    assert!(!token.status.success());
    assert!(stderr(&token).contains("account_exists"));
    assert!(
        stderr(&token).contains("fld account remove work --runtime claude"),
        "{}",
        stderr(&token)
    );
    holds_no_token(&token);
    let refused = host.fold(&[
        "account",
        "remove",
        "work",
        "--provider",
        "openai-codex",
        "--runtime",
        "claude",
    ]);
    assert!(!refused.status.success());
    assert!(stderr(&refused).contains("invalid_request"));
    // An omp settings folder that cannot be removed keeps both logins, so the removal can be tried again.
    let settings = host.accounts().join("omp-settings/profile-fold-work");
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o500)).unwrap();
    let held = host.fold(&["account", "remove", "work"]);
    assert!(!held.status.success());
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o700)).unwrap();
    let listed = stdout(&host.fold(&["account", "list"]));
    assert!(listed.contains("work added "), "{listed}");
    assert!(
        listed.contains("\nwork (omp login for anthropic) linked "),
        "{listed}"
    );

    // A project that selects the account keeps each login that one of its roles runs on.
    let project = host.project();
    fs::write(project.join(".fold/config.toml"), "account = \"work\"\n").unwrap();
    for args in [
        &["account", "remove", "work"][..],
        &["account", "remove", "work", "--runtime", "claude"][..],
    ] {
        let in_use = host.fold(args);
        assert!(!in_use.status.success(), "{args:?}");
        assert!(
            stderr(&in_use).contains("account_in_use"),
            "{}",
            stderr(&in_use)
        );
    }
    let dropped = host.fold(&["account", "remove", "work", "--runtime", "omp"]);
    assert!(dropped.status.success(), "{}", stderr(&dropped));
    assert_eq!(
        stdout(&dropped),
        "unlinked the omp login of account work for anthropic from fold. omp kept its login and files. Revoke access in the provider's account settings.\n"
    );
    let listed = stdout(&host.fold(&["account", "list"]));
    assert!(listed.contains("work added "), "{listed}");
    assert!(!listed.contains("omp login"), "{listed}");
    let gone = host.fold(&["account", "remove", "work", "--runtime", "omp"]);
    assert!(
        stderr(&gone).contains("account_not_found"),
        "{}",
        stderr(&gone)
    );

    // The reverse: a Claude Code token joins an account that has only an omp login.
    fs::create_dir_all(host.path("home/.omp/profiles/office/agent")).unwrap();
    for dir in [
        "home/.omp",
        "home/.omp/profiles",
        "home/.omp/profiles/office",
        "home/.omp/profiles/office/agent",
    ] {
        fs::set_permissions(host.path(dir), fs::Permissions::from_mode(0o700)).unwrap();
    }
    let linked = host.fold(&[
        "account",
        "link",
        "solo",
        "--provider",
        "anthropic",
        "--profile",
        "office",
    ]);
    assert!(linked.status.success(), "{}", stderr(&linked));
    // Doctor and preview read both logins: an account with only an omp login is not missing, but Claude Code roles cannot use it.
    fs::write(project.join(".fold/config.toml"), "account = \"solo\"\n").unwrap();
    let doctor = || {
        let output = host
            .command(&["doctor", "--socket", host.socket().to_str().unwrap()])
            .env("PATH", host.path("empty-bin"))
            .output()
            .unwrap();
        holds_no_token(&output);
        stdout(&output)
    };
    let report = doctor();
    assert!(
        report.contains("fail account: the project names the account solo, which has only an omp login on this host"),
        "{report}"
    );
    let account = &host.preview(None)["projects"][0]["account"];
    assert_eq!(
        (&account["kind"], &account["omp_login"]),
        (&serde_json::json!("omp"), &serde_json::json!(true))
    );
    let joined = host.fold_with_input(&["account", "add", "solo"], TOKEN_B);
    assert!(joined.status.success(), "{}", stderr(&joined));
    let report = doctor();
    assert!(
        report.contains("ok   account: the workers and fld claude use the account solo: its Claude Code login and its omp login"),
        "{report}"
    );
    let account = &host.preview(None)["projects"][0]["account"];
    assert_eq!(
        (&account["kind"], &account["omp_login"]),
        (&serde_json::json!("named"), &serde_json::json!(true))
    );
    assert!(
        stdout(&host.fold(&["account", "preview"])).contains(
            "account solo (named account with a setup token and an omp login, unverified)"
        )
    );
    fs::write(project.join(".fold/config.toml"), "").unwrap();
    let removed = host.fold(&["account", "remove", "solo"]);
    assert!(removed.status.success(), "{}", stderr(&removed));
    assert!(
        stdout(&removed).starts_with("removed the token of account solo\nunlinked the omp login of account solo for anthropic"),
        "{}",
        stdout(&removed)
    );
    let listed = stdout(&host.fold(&["account", "list"]));
    assert!(!listed.contains("solo"), "{listed}");
}

#[cfg(target_os = "linux")]
#[test]
fn login_registers_a_separate_native_profile_without_a_turn_and_remove_only_detaches_it() {
    let sandbox = Sandbox::new();
    sandbox.claude_login();
    let project = sandbox.project();
    let signed_in = sandbox.login();
    assert!(signed_in.status.success(), "{}", stderr(&signed_in));
    assert!(stdout(&signed_in).contains("fld account use work"));
    let name = fold_core::accounts::AccountName::parse("work").unwrap();
    let home = fold_daemon::services::agents::accounts::native_dir(&sandbox.accounts(), &name)
        .unwrap()
        .unwrap();
    assert_eq!(mode(&home), 0o700);
    let credential = home.join(".credentials.json");
    assert_eq!(mode(&credential), 0o600);
    let initial = fs::read(&credential).unwrap();
    let config = project.join(".fold/config.toml");
    let selection = || {
        ProjectConfig::from_toml(&fs::read_to_string(&config).unwrap())
            .unwrap()
            .account
    };
    assert_eq!(selection(), None, "connecting does not select an account");
    let duplicate = sandbox.login();
    assert!(!duplicate.status.success());
    assert!(stderr(&duplicate).contains("account_exists"));
    // The status names the email, here a token value; fold keeps only a digest keyed by the host.
    let key = sandbox.accounts().join("identity.key");
    assert_eq!(mode(&key), 0o600);
    assert_eq!(fs::read(&key).unwrap().len(), 32);
    let logins = || fs::read_to_string(sandbox.accounts().join("logins.json")).unwrap();
    let recorded: Value = serde_json::from_str(&logins()).unwrap();
    let identity = recorded["logins"][0]["identity"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(identity.len(), 64);
    assert!(!logins().contains(TOKEN_A), "logins.json holds the email");
    let again = sandbox.login_with(&["account", "login", "work", "--again"]);
    assert!(again.status.success(), "{}", stderr(&again));
    assert!(
        stdout(&again).contains("the same identity"),
        "{}",
        stdout(&again)
    );
    assert_eq!(
        fold_daemon::services::agents::accounts::native_dir(&sandbox.accounts(), &name)
            .unwrap()
            .as_ref(),
        Some(&home),
        "the same folder and its sessions"
    );
    let recorded: Value = serde_json::from_str(&logins()).unwrap();
    assert_eq!(recorded["logins"][0]["identity"], identity.as_str());
    let update = sandbox.fold_with_input(&["account", "update", "work"], TOKEN_B);
    assert!(!update.status.success());
    holds_no_token(&update);

    let _daemon = sandbox.serve();
    let used = sandbox.use_account(&project, "work");
    assert!(used.status.success(), "{}", stderr(&used));
    assert_eq!(selection().as_ref(), Some(&name));
    let listed = sandbox.fold(&["account", "list"]);
    holds_no_token(&listed);
    assert!(stdout(&listed).contains("work (native Claude login)"));
    assert!(
        stdout(&listed).contains(" used by app; native Claude login · Not verified\n"),
        "{}",
        stdout(&listed)
    );
    let preview = sandbox.preview(None);
    let account = &preview["projects"][0]["account"];
    assert_eq!(account["kind"], "native");
    assert_eq!(account["status"], "unverified");
    let text = sandbox.fold(&["account", "preview"]);
    holds_no_token(&text);
    assert!(stdout(&text).contains("work (native Claude login, unverified)"));
    for report in [stdout(&listed), stdout(&text), preview.to_string()] {
        assert!(!report.contains(home.to_str().unwrap()));
    }
    let in_use = sandbox.fold(&["account", "remove", "work"]);
    assert!(stderr(&in_use).contains("account_in_use"));
    assert!(sandbox.use_account(&project, "default").status.success());
    let removed = sandbox.fold(&["account", "remove", "work"]);
    assert!(removed.status.success(), "{}", stderr(&removed));
    assert!(stdout(&removed).contains("unlinked the Claude Code login of account work"));
    assert!(stdout(&removed).contains("revoke access"));
    assert_eq!(fs::read(&credential).unwrap(), initial);
    assert_eq!(
        fs::read(sandbox.path("home/.claude/.credentials.json")).unwrap(),
        b"{}\n"
    );
    assert!(!stdout(&sandbox.fold(&["account", "list"])).contains("work"));
    assert_eq!(
        fs::read_to_string(sandbox.path("auth-runs")).unwrap(),
        "auth login\nauth status --json\nauth login\nauth status --json\n"
    );
    assert!(sandbox.check_runs().is_empty());
    assert!(
        !sandbox.accounts().join("logins.json").exists() || !logins().contains("\"work\""),
        "a removal forgets the login's record"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn doctor_and_preview_reject_broken_native_logins_but_list_keeps_the_registration() {
    let sandbox = Sandbox::new();
    let project = sandbox.project();
    assert!(sandbox.login().status.success());
    fs::write(project.join(".fold/config.toml"), "account = \"work\"\n").unwrap();
    let name = fold_core::accounts::AccountName::parse("work").unwrap();
    let credential =
        fold_daemon::services::agents::accounts::native_dir(&sandbox.accounts(), &name)
            .unwrap()
            .unwrap()
            .join(".credentials.json");
    let doctor = || {
        let output = sandbox
            .command(&["doctor", "--socket", sandbox.socket().to_str().unwrap()])
            .env("PATH", sandbox.path("empty-bin"))
            .output()
            .unwrap();
        holds_no_token(&output);
        stdout(&output)
    };
    assert!(doctor().contains("ok   account: the workers and fld claude use the account work"));
    let unavailable = || {
        let report = doctor();
        assert!(report.contains("fail account: the project names the account work"));
        assert!(report.contains("check the native login files and their permissions"));
        assert!(!report.contains("every project uses Claude Code's own login"));
        let preview = sandbox.preview(None);
        let account = &preview["projects"][0]["account"];
        assert_eq!(account["name"], "work");
        assert_eq!(account["status"], "unavailable");
        let text = sandbox.fold(&["account", "preview"]);
        holds_no_token(&text);
        assert!(stdout(&text).contains("work (missing or unusable on this host, unavailable)"));
        let listed = sandbox.fold(&["account", "list"]);
        holds_no_token(&listed);
        assert!(stdout(&listed).contains("work (native Claude login)"));
    };
    fs::set_permissions(&credential, fs::Permissions::from_mode(0o644)).unwrap();
    unavailable();
    fs::remove_file(&credential).unwrap();
    unavailable();
    assert_eq!(
        fs::read_to_string(sandbox.path("auth-runs")).unwrap(),
        "auth login\nauth status --json\n"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn login_refuses_noninteractive_input_cancelled_unverified_and_credentialless_logins() {
    let sandbox = Sandbox::new();
    let noninteractive = sandbox.fold(&["account", "login", "work"]);
    assert!(!noninteractive.status.success());
    assert!(stderr(&noninteractive).contains("terminal"));
    assert!(!sandbox.path("auth-runs").exists());
    fs::write(sandbox.path("cancel"), []).unwrap();
    assert!(!sandbox.login().status.success());
    assert_eq!(
        fs::read_to_string(sandbox.path("auth-runs")).unwrap(),
        "auth login\n"
    );
    fs::remove_file(sandbox.path("cancel")).unwrap();
    for marker in ["status-failed", "no-credentials"] {
        fs::write(sandbox.path(marker), []).unwrap();
        let result = sandbox.login();
        assert!(!result.status.success(), "{marker}");
        fs::remove_file(sandbox.path(marker)).unwrap();
    }
    for status in [
        r#"{"loggedIn":false,"authMethod":"claude.ai"}"#,
        r#"{"loggedIn":true,"authMethod":"api_key"}"#,
        r#"{"loggedIn":true}"#,
        r#"{"loggedIn":true,"authMethod":"claude.ai","loggedIn":false}"#,
        TOKEN_A,
    ] {
        fs::write(sandbox.path("status"), status).unwrap();
        let result = sandbox.login();
        assert!(!result.status.success());
        assert!(stderr(&result).contains("did not confirm"));
    }
    let listed = sandbox.fold(&["account", "list"]);
    assert!(listed.status.success() && listed.stdout.is_empty());
    assert!(sandbox.check_runs().is_empty());
    fs::remove_file(sandbox.path("status")).unwrap();
    assert!(
        sandbox.login().status.success(),
        "failed attempts do not reserve the name"
    );
}

#[test]
fn add_reads_the_token_from_stdin_into_a_private_file_and_list_never_shows_it() {
    let sandbox = Sandbox::new();
    let empty = sandbox.fold(&["account", "list"]);
    assert!(empty.status.success(), "{empty:?}");
    assert_eq!(
        stdout(&empty),
        "",
        "without a login of Claude Code there is no default"
    );
    sandbox.claude_login();
    let default = sandbox.fold(&["account", "list"]);
    assert_eq!(
        stdout(&default),
        "default Claude Code's own login used by no project\n"
    );
    let added = sandbox.fold_with_input(&["account", "add", "work-a"], &format!("{TOKEN_A}\n"));
    assert!(added.status.success(), "{}", stderr(&added));
    holds_no_token(&added);
    assert!(stdout(&added).starts_with("added account work-a;"));
    let dir = sandbox.accounts();
    assert_eq!(mode(&dir), 0o700);
    let mut holding = 0;
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        assert_eq!(mode(&path), 0o600, "{}", path.display());
        if fs::read_to_string(&path).unwrap().contains(TOKEN_A) {
            holding += 1;
        }
    }
    assert_eq!(holding, 1, "one file holds the token");
    let listed = sandbox.fold(&["account", "list"]);
    assert!(listed.status.success(), "{listed:?}");
    holds_no_token(&listed);
    let text = stdout(&listed);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].starts_with("default "), "default comes first");
    assert!(lines[1].starts_with("work-a added "), "{lines:?}");
    assert!(
        lines[1].ends_with(" used by no project; stored setup token · Not verified"),
        "{lines:?}"
    );

    let again = sandbox.fold_with_input(&["account", "add", "work-a"], TOKEN_B);
    assert!(!again.status.success());
    assert!(stderr(&again).contains("account_exists: "), "{again:?}");
    assert!(stderr(&again).contains("fld account update work-a"));
    holds_no_token(&again);
    let missing = sandbox.fold_with_input(&["account", "update", "work-b"], TOKEN_B);
    assert!(
        stderr(&missing).contains("account_not_found: "),
        "{missing:?}"
    );
    let renewed = sandbox.fold_with_input(&["account", "update", "work-a"], TOKEN_B);
    assert!(renewed.status.success(), "{}", stderr(&renewed));
    holds_no_token(&renewed);
    assert!(stdout(&renewed).starts_with("account work-a has the new token"));
    assert!(stdout(&renewed).contains("before its next turn"));
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        assert_eq!(mode(&path), 0o600, "{}", path.display());
    }
    let files: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap_or_default())
        .collect();
    assert!(
        !files.iter().any(|text| text.contains(TOKEN_A)),
        "the old token is gone"
    );
    assert!(files.iter().any(|text| text.contains(TOKEN_B)));

    let removed = sandbox.fold(&["account", "remove", "work-a"]);
    assert!(removed.status.success(), "{removed:?}");
    assert_eq!(stdout(&removed), "removed the token of account work-a\n");
    for entry in fs::read_dir(&dir).unwrap() {
        let text = fs::read_to_string(entry.unwrap().path()).unwrap_or_default();
        assert!(!text.contains(TOKEN_B), "a file still holds the token");
    }
}

#[test]
fn a_token_comes_only_from_stdin_and_a_bad_one_is_refused_with_its_reason() {
    let sandbox = Sandbox::new();
    let argument = sandbox.fold(&["account", "add", "work-a", TOKEN_A]);
    assert!(!argument.status.success());
    assert!(
        stderr(&argument).contains("unexpected argument"),
        "{argument:?}"
    );
    assert!(!sandbox.accounts().exists());
    for (input, reason) in [
        ("", "fld account add read no token"),
        ("hello\nworld\n", "more than one line"),
        ("short", "not a token"),
    ] {
        let refused = sandbox.fold_with_input(&["account", "add", "work-a"], input);
        assert!(!refused.status.success(), "{input:?}");
        let text = stderr(&refused);
        assert!(text.contains("invalid_account_token: "), "{text}");
        assert!(text.contains(reason), "{text}");
        assert!(text.contains("hint: run `claude setup-token`"), "{text}");
    }
    let bad_name = sandbox.fold_with_input(&["account", "add", "Work A"], TOKEN_A);
    assert!(
        stderr(&bad_name).contains("invalid_account_name: "),
        "{bad_name:?}"
    );
    holds_no_token(&bad_name);
    let unknown = sandbox.fold(&["account", "remove", "work-a"]);
    assert!(
        stderr(&unknown).contains("account_not_found: "),
        "{unknown:?}"
    );
    assert!(stderr(&unknown).contains("hint: run `fld account list`"));
    for args in [
        &["account", "login", "default"][..],
        &["account", "login", "system-default"][..],
        &["account", "add", "default"][..],
        &["account", "add", "system-default"][..],
        &["account", "update", "system-default"][..],
        &["account", "remove", "system-default"][..],
    ] {
        let reserved = sandbox.fold_with_input(args, TOKEN_A);
        assert!(!reserved.status.success(), "{args:?}");
        let text = stderr(&reserved);
        assert!(text.contains("account_reserved: "), "{text}");
        assert!(text.contains("hint: "), "{text}");
        holds_no_token(&reserved);
    }
    let written = fs::read_dir(sandbox.accounts())
        .map(|entries| {
            entries.flatten().any(|entry| {
                fs::read_to_string(entry.path()).is_ok_and(|text| text.contains(TOKEN_A))
            })
        })
        .unwrap_or(false);
    assert!(!written, "no token was written");
}

#[test]
fn use_goes_through_the_daemon_and_remove_is_refused_while_a_project_uses_the_account() {
    let sandbox = Sandbox::new();
    let project = sandbox.project();
    let _daemon = sandbox.serve();
    let unknown = sandbox.use_account(&project, "work-a");
    assert!(!unknown.status.success());
    assert!(
        stderr(&unknown).contains("account_not_found: "),
        "{unknown:?}"
    );
    let added = sandbox.fold_with_input(&["account", "add", "work-a"], TOKEN_A);
    assert!(added.status.success(), "{added:?}");
    let used = sandbox.use_account(&project, "work-a");
    assert!(used.status.success(), "{}", stderr(&used));
    holds_no_token(&used);
    assert!(stdout(&used).starts_with("the project uses account work-a: "));
    let config = fs::read_to_string(project.join(".fold/config.toml")).unwrap();
    assert!(
        !config.contains(TOKEN_A),
        "the project folder holds the name only"
    );
    assert_eq!(
        ProjectConfig::from_toml(&config)
            .unwrap()
            .account
            .map(|name| name.to_string()),
        Some("work-a".to_owned())
    );
    let listed = sandbox.fold(&["account", "list"]);
    assert!(
        stdout(&listed).contains(" used by app; stored setup token · Not verified\n"),
        "{listed:?}"
    );
    let refused = sandbox.fold(&["account", "remove", "work-a"]);
    assert!(!refused.status.success());
    let text = stderr(&refused);
    assert!(text.contains("account_in_use: "), "{text}");
    assert!(text.contains("project app"), "{text}");
    assert!(text.contains("hint: choose another account"), "{text}");
    assert!(sandbox.fold(&["account", "list"]).status.success());
    let refused = sandbox.use_account(&project, "default");
    assert!(!refused.status.success());
    let text = stderr(&refused);
    assert!(text.contains("account_not_found: "), "{text}");
    assert!(
        text.contains("sign in with `claude auth login`, then run `fld account use default`"),
        "{text}"
    );
    sandbox.claude_login();
    let back = sandbox.use_account(&project, "default");
    assert!(back.status.success(), "{}", stderr(&back));
    let config = fs::read_to_string(project.join(".fold/config.toml")).unwrap();
    assert_eq!(ProjectConfig::from_toml(&config).unwrap().account, None);
    assert!(!config.contains("account ="), "default removes the key");
    let listed = sandbox.fold(&["account", "list"]);
    assert!(
        stdout(&listed).starts_with("default Claude Code's own login used by app\n"),
        "{listed:?}"
    );
    let reserved = sandbox.fold(&["account", "remove", "system-default"]);
    assert!(
        stderr(&reserved).contains("account_reserved: "),
        "the reserved name is refused before its use: {reserved:?}"
    );
    let log = fs::read_to_string(sandbox.path("daemon.log")).unwrap();
    assert!(!log.contains(TOKEN_A), "the daemon's log holds the token");
}

#[test]
fn add_and_update_check_the_token_with_one_turn_that_holds_it_only_in_its_environment() {
    let sandbox = Sandbox::new();
    let added = sandbox
        .command(&["account", "add", "work-a", "--verify"])
        .env("ANTHROPIC_API_KEY", "sk-ant-api03-cccccccccccccccccccccccc")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child.stdin.take().unwrap().write_all(TOKEN_A.as_bytes())?;
            child.wait_with_output()
        })
        .unwrap();
    assert!(added.status.success(), "{}", stderr(&added));
    holds_no_token(&added);
    assert!(
        !stdout(&added).contains("warning"),
        "a token the model answered needs no warning"
    );
    let runs = sandbox.check_runs();
    assert_eq!(runs.len(), 1, "one turn per check");
    assert!(
        runs[0].starts_with("token=A outranked=no config=temp argument=no "),
        "{}",
        runs[0]
    );
    for flag in [
        "-p",
        "--model haiku",
        "--tools  --strict-mcp-config --mcp-config ",
        "--no-session-persistence",
        "--max-turns 1",
        "--output-format json",
    ] {
        assert!(runs[0].contains(flag), "{flag}: {}", runs[0]);
    }
    assert!(
        runs[0].contains(r#" mcp={"mcpServers":{}} "#),
        "no MCP server: {}",
        runs[0]
    );
    let updated = sandbox.fold_with_input(&["account", "update", "work-a", "--verify"], TOKEN_B);
    assert!(updated.status.success(), "{}", stderr(&updated));
    assert!(sandbox.check_runs()[1].starts_with("token=B "));

    let missing = sandbox.fold_with_input(&["account", "update", "work-b", "--verify"], TOKEN_B);
    assert!(stderr(&missing).contains("account_not_found: "));
    let twice = sandbox.fold_with_input(&["account", "add", "work-a", "--verify"], TOKEN_B);
    assert!(stderr(&twice).contains("account_exists: "));
    assert_eq!(
        sandbox.check_runs().len(),
        2,
        "a change that is refused anyway spends no turn"
    );
}

#[test]
fn a_token_the_api_refuses_is_refused_with_its_code_and_nothing_is_stored() {
    let sandbox = Sandbox::new();
    for text in [
        "Invalid API key · Please run /login",
        "API Error: 401 Invalid authentication credentials",
        "Failed to authenticate: OAuth token revoked",
    ] {
        sandbox.check_ends_in(text);
        let refused = sandbox.fold_with_input(&["account", "add", "work-a", "--verify"], TOKEN_A);
        assert!(!refused.status.success(), "{text}");
        holds_no_token(&refused);
        let shown = stderr(&refused);
        assert!(shown.contains("account_token_rejected: "), "{shown}");
        assert!(shown.contains("fold stored nothing"), "{shown}");
        assert!(
            shown.contains("hint: run `claude setup-token` for a new token, then `fld account add work-a` with it on stdin"),
            "{shown}"
        );
        assert!(
            !sandbox.accounts().exists(),
            "{text}: a refused token leaves no accounts folder"
        );
    }

    fs::remove_file(sandbox.path("check-result.json")).unwrap();
    let added = sandbox.fold_with_input(&["account", "add", "work-a", "--verify"], TOKEN_A);
    assert!(added.status.success(), "{}", stderr(&added));
    sandbox.check_ends_in(
        "OAuth token has expired. Please obtain a new token or refresh your existing token.",
    );
    let refused = sandbox.fold_with_input(&["account", "update", "work-a", "--verify"], TOKEN_B);
    assert!(!refused.status.success());
    let shown = stderr(&refused);
    assert!(shown.contains("account_token_rejected: "), "{shown}");
    assert!(shown.contains("keeps its token"), "{shown}");
    assert!(shown.contains("`fld account update work-a`"), "{shown}");
    let (_, kept) = fold_daemon::services::agents::accounts::token(
        &sandbox.accounts(),
        &fold_core::accounts::AccountName::parse("work-a").unwrap(),
    )
    .unwrap()
    .unwrap();
    assert!(kept.expose() == TOKEN_A, "the account keeps its old token");
    let holding_b = fs::read_dir(sandbox.accounts())
        .unwrap()
        .flatten()
        .filter(|entry| fs::read_to_string(entry.path()).is_ok_and(|text| text.contains(TOKEN_B)))
        .count();
    assert_eq!(holding_b, 0, "no file holds the refused token");
}

#[test]
fn a_token_fold_cannot_check_now_is_stored_with_a_warning() {
    let sandbox = Sandbox::new();
    for (name, text, why) in [
        (
            "work-a",
            "API Error: Can't reach the API server — check your internet connection",
            "Claude Code could not reach the model",
        ),
        (
            "work-b",
            "You've hit your weekly limit · resets Mon 12:00am",
            "the account is at a usage limit",
        ),
        (
            "work-c",
            "API Error: 529 Overloaded",
            "Claude Code ended the turn without an answer of the model, with an error that fold does not know",
        ),
    ] {
        sandbox.check_ends_in(text);
        let added = sandbox.fold_with_input(&["account", "add", name, "--verify"], TOKEN_A);
        assert!(added.status.success(), "{}", stderr(&added));
        holds_no_token(&added);
        let lines: Vec<String> = stdout(&added).lines().map(str::to_owned).collect();
        assert!(
            lines[0].starts_with(&format!("added account {name};")),
            "{lines:?}"
        );
        assert_eq!(
            lines[1],
            format!(
                "warning: fold could not check the token now: {why}. fold stored it; a worker whose login the API refuses waits for a working login, and Needs you names the account"
            )
        );
        assert!(lines[2].starts_with("hint: "), "{lines:?}");
        assert!(lines[2].contains(name), "{lines:?}");
    }
    fs::remove_file(sandbox.path("bin/claude")).unwrap();
    let without = sandbox
        .command(&["account", "add", "work-d", "--verify"])
        .env("PATH", sandbox.path("bin"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child.stdin.take().unwrap().write_all(TOKEN_A.as_bytes())?;
            child.wait_with_output()
        })
        .unwrap();
    assert!(without.status.success(), "{}", stderr(&without));
    assert!(
        stdout(&without)
            .contains("warning: fold could not check the token now: fold found no `claude` program on the PATH"),
        "a host without claude keeps the token"
    );
    assert!(
        stdout(&without).contains("hint: install Claude Code"),
        "{}",
        stdout(&without)
    );
    let listed = sandbox.fold(&["account", "list"]);
    assert_eq!(stdout(&listed).lines().count(), 4, "{}", stdout(&listed));
}

/// The result Claude Code printed for the check's turn with an invalid token, recorded once, with fixed ids.
#[cfg(test)]
const RECORDED_REFUSAL: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../fold-daemon/tests/fixtures/claude/login_refused_result.json"
));

#[test]
fn the_recorded_refusal_with_exit_code_1_is_refused_and_stores_nothing() {
    let sandbox = Sandbox::new();
    fs::write(sandbox.path("check-result.json"), RECORDED_REFUSAL).unwrap();
    fs::write(sandbox.path("check-exit"), "1").unwrap();
    let refused = sandbox.fold_with_input(&["account", "add", "work-a", "--verify"], TOKEN_A);
    assert!(!refused.status.success());
    holds_no_token(&refused);
    let shown = stderr(&refused);
    assert!(shown.contains("account_token_rejected: "), "{shown}");
    assert!(shown.contains("hint: run `claude setup-token`"), "{shown}");
    assert!(!sandbox.accounts().exists(), "nothing is stored");
    assert_eq!(sandbox.check_runs().len(), 1);

    fs::remove_file(sandbox.path("check-result.json")).unwrap();
    fs::remove_file(sandbox.path("check-exit")).unwrap();
    let added = sandbox.fold_with_input(&["account", "add", "work-a", "--verify"], TOKEN_A);
    assert!(added.status.success(), "{}", stderr(&added));
    fs::write(sandbox.path("check-result.json"), RECORDED_REFUSAL).unwrap();
    fs::write(sandbox.path("check-exit"), "1").unwrap();
    let update = sandbox.fold_with_input(&["account", "update", "work-a", "--verify"], TOKEN_B);
    assert!(stderr(&update).contains("account_token_rejected: "));
    let (_, kept) = fold_daemon::services::agents::accounts::token(
        &sandbox.accounts(),
        &fold_core::accounts::AccountName::parse("work-a").unwrap(),
    )
    .unwrap()
    .unwrap();
    assert!(kept.expose() == TOKEN_A, "the account keeps its token");
}

#[cfg(test)]
fn role<'a>(project: &'a Value, name: &str) -> &'a Value {
    project["roles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["role"] == name)
        .unwrap()
}

#[test]
fn preview_does_not_make_a_registry_or_start_a_service() {
    let sandbox = Sandbox::new();
    assert_eq!(sandbox.preview(None)["projects"], serde_json::json!([]));
    let text = sandbox.fold(&["account", "preview"]);
    assert!(text.status.success());
    assert!(stdout(&text).contains("No registered projects"));
    assert!(!sandbox.path("data/fold").exists());
    assert!(sandbox.check_runs().is_empty());
}

#[test]
fn preview_refuses_an_incomplete_registry_wal_without_creating_shared_memory() {
    let sandbox = Sandbox::new();
    sandbox.project();
    let shm = sandbox.path("data/fold/registry.db-shm");
    if shm.exists() {
        fs::remove_file(&shm).unwrap();
    }
    fs::write(sandbox.path("data/fold/registry.db-wal"), []).unwrap();
    let output = sandbox.fold(&["account", "preview", "--json"]);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(stderr(&output).contains("no shared-memory file"));
    assert!(!shm.exists());
}

#[test]
fn preview_redacts_credential_shaped_slugs_and_account_names_in_both_formats() {
    let sandbox = Sandbox::new();
    let app = sandbox.named_project(&TOKEN_A.to_ascii_uppercase());
    let name = "sk-ant-api03-abcdef123456";
    fs::write(
        app.join(".fold/config.toml"),
        format!("account = \"{name}\""),
    )
    .unwrap();
    let json = sandbox.preview(None);
    let project = &json["projects"][0];
    assert_eq!(project["slug"], "[redacted]");
    assert_eq!(project["account"]["name"], "[redacted]");
    assert_eq!(project["account"]["kind"], "missing");
    assert!(!json.to_string().contains(name));
    let text = sandbox.fold(&["account", "preview"]);
    assert!(text.status.success());
    holds_no_token(&text);
    assert!(!stdout(&text).contains(name) && !stderr(&text).contains(name));
    assert!(stdout(&text).contains("account [redacted]"));
    assert!(stdout(&text).contains(project["fingerprint"].as_str().unwrap()));
}

#[test]
fn preview_distinguishes_native_missing_and_unreadable_accounts_without_guessing_a_login() {
    let sandbox = Sandbox::new();
    let project = sandbox.project();
    let config = project.join(".fold/config.toml");
    fs::remove_file(&config).unwrap();
    let inventory = sandbox.preview(None);
    let app = &inventory["projects"][0];
    assert_eq!(app["slug"], "app");
    assert_eq!(app["account"]["name"], "default");
    assert_eq!(app["account"]["status"], "unverified");
    assert_eq!(role(app, "main")["status"], "interactive");
    assert_eq!(
        role(app, "area_lead")["current_model"],
        fold_core::roles::DEFAULT_LEAD_MODEL
    );
    assert_eq!(
        role(app, "task_worker")["current_model"],
        fold_core::roles::DEFAULT_TASK_WORKER_MODEL
    );
    assert!(!config.exists());

    fs::write(
        &config,
        format!("account = \"work-b\"\n[roles.reviewer]\nmodel = \"{TOKEN_A}\"\n"),
    )
    .unwrap();
    let other = sandbox.named_project("other");
    fs::write(
        other.join(".fold/config.toml"),
        format!("auth_source = \"{TOKEN_B}\"\n"),
    )
    .unwrap();
    let inventory = sandbox.preview(None);
    let edited = &inventory["projects"][0];
    assert_eq!(edited["fingerprint"], app["fingerprint"]);
    assert_eq!(edited["account"]["name"], "work-b");
    assert_eq!(edited["account"]["kind"], "missing");
    assert_eq!(edited["account"]["status"], "unavailable");
    assert_eq!(role(edited, "reviewer")["current_model"], "[redacted]");
    let invalid = &inventory["projects"][1];
    assert!(invalid["account"].is_null());
    assert!(
        invalid["issue"]
            .as_str()
            .unwrap()
            .contains("invalid .fold/config.toml")
    );
    let text = sandbox.fold(&["account", "preview"]);
    holds_no_token(&text);
    assert!(stdout(&text).contains("work-b (missing or unusable on this host, unavailable)"));

    fs::remove_file(&config).unwrap();
    let outside = sandbox.path("outside.toml");
    fs::write(&outside, "account = \"other\"\n").unwrap();
    std::os::unix::fs::symlink(&outside, &config).unwrap();
    let refused = sandbox.preview(None);
    assert!(refused["projects"][0]["account"].is_null());
    assert!(
        refused["projects"][0]["issue"]
            .as_str()
            .unwrap()
            .contains("cannot read")
    );
}

fn host_plan(fingerprint: &str) -> String {
    format!(
        r#"
[connections.first]
owner = "team:engineering"
provider = "anthropic"
auth_source = "private-primary"
billing_scope = "build"

[connections.second]
owner = "team:engineering"
provider = "anthropic"
auth_source = "private-secondary"
billing_scope = "build"

[connections.reviews]
owner = "team:engineering"
provider = "openai"
auth_source = "private-review"
billing_scope = "review"

[account_groups.build]
connections = ["first", "second"]
initial = "second"
switch = "manual"

[profiles.worker]
runtime = "claude"
model = "claude-sonnet-5-5"
effort = "medium"
account_group = "build"

[profiles.analysis]
runtime = "omp"
model = "openai/gpt-6.3-astra"
effort = "high"
connection = "reviews"

[grants.{fingerprint}]
task_worker = ["worker"]
reviewer = ["analysis"]
main = ["analysis"]
"#
    )
}

#[test]
fn preview_binds_roles_to_one_registration_and_reports_choices_without_applying_the_plan() {
    let sandbox = Sandbox::new();
    let app = sandbox.project();
    let copy = sandbox.named_project("copy");
    let account = sandbox.fold_with_input(&["account", "add", "work-a"], TOKEN_A);
    assert!(account.status.success());
    let config = "account = \"work-a\"\n[roles.reviewer]\nmodel = \"opus\"\n";
    fs::write(app.join(".fold/config.toml"), config).unwrap();
    fs::write(copy.join(".fold/config.toml"), config).unwrap();
    std::os::unix::fs::symlink("claude", sandbox.path("bin/omp")).unwrap();
    let checks = sandbox.check_runs();
    let registry = sandbox.path("data/fold/registry.db");
    let registry_before = fs::read(&registry).unwrap();
    let index = fold_daemon::services::agents::accounts::index_path(&sandbox.accounts());
    let index_before = fs::read(&index).unwrap();
    let inventory = sandbox.preview(None);
    let fingerprint = inventory["projects"][0]["fingerprint"].as_str().unwrap();
    let plan = host_plan(fingerprint);
    let path = sandbox.path("config/fold/trial.toml");
    fs::write(&path, &plan).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        role(&sandbox.preview(None)["projects"][0], "reviewer")["status"],
        "unconfigured"
    );
    let preview = sandbox.preview(Some("trial.toml"));
    assert_eq!(
        preview["plan"]["profiles"],
        serde_json::json!(["analysis", "worker"])
    );
    assert_eq!(
        preview["plan"]["grant_fingerprints"],
        serde_json::json!([fingerprint])
    );
    let first = &preview["projects"][0];
    assert_eq!(first["account"]["name"], "work-a");
    assert_eq!(first["account"]["kind"], "named");
    assert_eq!(first["account"]["status"], "unverified");
    let reviewer = role(first, "reviewer");
    assert_eq!(reviewer["current_model"], "opus");
    assert_eq!(reviewer["status"], "unverified");
    assert_eq!(reviewer["route"]["profile"], "analysis");
    assert_eq!(reviewer["route"]["runtime"], "omp");
    assert_eq!(reviewer["route"]["model"], "openai/gpt-6.3-astra");
    assert_eq!(reviewer["route"]["billing_scope"], "review");
    assert_eq!(reviewer["route"]["verified"], false);
    let worker = &role(first, "task_worker")["route"];
    assert_eq!(worker["account_group"], "build");
    assert_eq!(worker["connection"], "second");
    assert_eq!(worker["alternatives"], serde_json::json!(["first"]));
    assert_eq!(role(first, "review_lead")["status"], "unconfigured");
    assert_eq!(role(first, "main")["status"], "interactive");
    let second = &preview["projects"][1];
    assert_ne!(first["fingerprint"], second["fingerprint"]);
    assert_eq!(role(second, "reviewer")["status"], "unconfigured");
    assert!(role(second, "task_worker")["route"].is_null());
    let output = sandbox.fold(&["account", "preview", "--plan", path.to_str().unwrap()]);
    holds_no_token(&output);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains(fingerprint));
    assert!(text.contains("manual group build, alternatives: first"));
    assert!(text.contains("profile analysis (unverified)"));
    for report in [text, preview.to_string()] {
        assert!(!report.contains("private-"));
        assert!(!report.contains("auth_source"));
        assert!(!report.contains("team:engineering"));
    }
    assert_eq!(sandbox.check_runs(), checks);
    assert_eq!(fs::read(&registry).unwrap(), registry_before);
    assert_eq!(fs::read(index).unwrap(), index_before);
    assert_eq!(fs::read_to_string(&path).unwrap(), plan);
    assert_eq!(
        fs::read_to_string(app.join(".fold/config.toml")).unwrap(),
        config
    );
    assert_eq!(
        fs::read_to_string(copy.join(".fold/config.toml")).unwrap(),
        config
    );

    fs::write(app.join(".fold/config.toml"), "[main]\nsupervised = true\n").unwrap();
    let supervised = sandbox.preview(Some("trial.toml"));
    assert_eq!(
        role(&supervised["projects"][0], "main")["route"]["profile"],
        "analysis"
    );
}

#[test]
fn preview_refuses_project_plans_links_unsafe_permissions_and_slug_grants_without_printing_input() {
    let sandbox = Sandbox::new();
    let app = sandbox.project();
    let fingerprint = sandbox.preview(None)["projects"][0]["fingerprint"]
        .as_str()
        .unwrap()
        .to_owned();
    let plan = host_plan(&fingerprint);
    let outside = app.join("trial.toml");
    let inside = sandbox.path("config/fold/trial.toml");
    fs::write(&outside, &plan).unwrap();
    std::os::unix::fs::symlink(&outside, &inside).unwrap();
    let refuse = |path: &str| {
        let output = sandbox.fold(&["account", "preview", "--plan", path, "--json"]);
        holds_no_token(&output);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(stderr(&output).contains("invalid_config: "));
        assert!(stderr(&output).contains("hint: "));
        assert!(!stderr(&output).contains("private-"));
    };
    refuse(outside.to_str().unwrap());
    refuse("../../app/trial.toml");
    refuse("trial.toml");
    fs::remove_file(&inside).unwrap();
    fs::write(&inside, &plan).unwrap();
    fs::set_permissions(&inside, fs::Permissions::from_mode(0o666)).unwrap();
    refuse("trial.toml");
    fs::set_permissions(&inside, fs::Permissions::from_mode(0o600)).unwrap();
    for bad_plan in [
        host_plan("app"),
        plan.replace("initial = \"second\"", "initial = \"reviews\""),
        plan.replace("private-primary", TOKEN_A),
        format!("token = \"{TOKEN_B}\"\n{plan}"),
        format!("{plan}\nmalformed = \"{TOKEN_B}"),
    ] {
        fs::write(&inside, bad_plan).unwrap();
        refuse("trial.toml");
    }
    fs::create_dir(app.join("fold")).unwrap();
    fs::set_permissions(app.join("fold"), fs::Permissions::from_mode(0o700)).unwrap();
    let file = app.join("fold/trial.toml");
    fs::write(&file, plan).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
    let refuse_nested = || {
        let nested = sandbox
            .command(&["account", "preview", "--plan", "trial.toml"])
            .env("XDG_CONFIG_HOME", &app)
            .output()
            .unwrap();
        assert!(!nested.status.success());
        assert!(stderr(&nested).contains("a project cannot supply the host plan"));
    };
    refuse_nested();
    fs::remove_file(app.join(".fold/fold.db")).unwrap();
    refuse_nested();
}

#[test]
fn a_piped_token_is_stored_not_verified_until_a_confirmed_verify() {
    let sandbox = Sandbox::new();
    let added = sandbox.fold_with_input(&["account", "add", "work-a"], TOKEN_A);
    assert!(added.status.success(), "{}", stderr(&added));
    holds_no_token(&added);
    assert!(
        sandbox.check_runs().is_empty(),
        "no paid turn without consent"
    );
    assert!(
        stdout(&added).contains("work-a is Not verified: `fld account verify work-a`"),
        "{}",
        stdout(&added)
    );
    let listed = sandbox.fold(&["account", "list"]);
    assert!(stdout(&listed).contains("; stored setup token · Not verified"));

    let unconfirmed = sandbox.fold(&["account", "verify", "work-a"]);
    assert!(!unconfirmed.status.success());
    assert!(
        stderr(&unconfirmed).contains("paid_check_unconfirmed: "),
        "{}",
        stderr(&unconfirmed)
    );
    assert!(stderr(&unconfirmed).contains("fld account verify work-a --yes"));
    assert!(sandbox.check_runs().is_empty());

    let verified = sandbox.fold(&["account", "verify", "work-a", "--yes"]);
    assert!(verified.status.success(), "{}", stderr(&verified));
    holds_no_token(&verified);
    assert_eq!(sandbox.check_runs().len(), 1, "one paid turn");
    let listed = sandbox.fold(&["account", "list"]);
    assert!(
        stdout(&listed).contains("; stored setup token · verified "),
        "{}",
        stdout(&listed)
    );
    let skipped = sandbox.fold_with_input(&["account", "update", "work-a", "--no-verify"], TOKEN_B);
    assert!(skipped.status.success(), "{}", stderr(&skipped));
    assert_eq!(sandbox.check_runs().len(), 1, "--no-verify runs no turn");
    let listed = sandbox.fold(&["account", "list"]);
    assert!(
        stdout(&listed).contains("; stored setup token · Not verified"),
        "a new token is a new registration: {}",
        stdout(&listed)
    );
    let both = sandbox.fold_with_input(
        &["account", "add", "work-b", "--verify", "--no-verify"],
        TOKEN_B,
    );
    assert!(!both.status.success(), "the flags exclude each other");
}

#[test]
fn acceptance_ac07_drain_disable_and_enable_change_the_state_that_list_and_inspect_show() {
    let sandbox = Sandbox::new();
    let added = sandbox.fold_with_input(&["account", "add", "work-a", "--verify"], TOKEN_A);
    assert!(added.status.success(), "{}", stderr(&added));
    let drained = sandbox.fold(&["account", "drain", "work-a"]);
    assert!(drained.status.success(), "{}", stderr(&drained));
    assert!(stdout(&drained).contains("Claude Code login work-a drains"));
    let inspected = sandbox.fold(&["account", "inspect", "work-a"]);
    assert!(inspected.status.success(), "{}", stderr(&inspected));
    let text = stdout(&inspected);
    assert!(text.starts_with("work-a (anthropic)\n"), "{text}");
    assert!(
        text.contains("  Claude Code login: stored setup token · verified "),
        "{text}"
    );
    assert!(text.contains(" · draining since "), "{text}");
    assert!(text.contains("  selected by: no project"), "{text}");
    assert!(
        text.contains("the daemon is not running, so no agent runs on it now"),
        "{text}"
    );

    let disabled = sandbox.fold(&["account", "disable", "work-a"]);
    assert!(disabled.status.success(), "{}", stderr(&disabled));
    assert!(stdout(&disabled).contains("fold makes no call with it"));
    let listed = sandbox.fold(&["account", "list"]);
    assert!(
        stdout(&listed).contains("; stored setup token · Not verified · disabled since "),
        "a disable forgets the verification: {}",
        stdout(&listed)
    );
    let unconfirmed = sandbox.fold(&["account", "enable", "work-a"]);
    assert!(!unconfirmed.status.success(), "an enable checks first");
    assert!(stdout(&sandbox.fold(&["account", "list"])).contains(" · disabled since "));
    let enabled = sandbox.fold(&["account", "enable", "work-a", "--yes"]);
    assert!(enabled.status.success(), "{}", stderr(&enabled));
    assert!(stdout(&enabled).contains("the Claude Code login work-a is active"));
    let listed = sandbox.fold(&["account", "list"]);
    let text = stdout(&listed);
    assert!(text.contains("; stored setup token · verified "), "{text}");
    assert!(!text.contains("disabled"), "{text}");
    for output in [
        &drained,
        &inspected,
        &disabled,
        &unconfirmed,
        &enabled,
        &listed,
    ] {
        holds_no_token(output);
    }
    let unknown = sandbox.fold(&["account", "disable", "work-z"]);
    assert!(stderr(&unknown).contains("account_not_found: "));
}
