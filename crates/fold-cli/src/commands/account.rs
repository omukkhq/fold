use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use clap::{Args, Subcommand};
use fold_core::accounts::{
    AccountName, AccountToken, IdentityCheck, LoginState, TokenCheck, Unchecked, check_token,
    token_rejected,
};
use fold_core::config::{ANTHROPIC, Runtime};
use fold_core::{Clock, FoldError};
use fold_daemon::SystemClock;
use fold_daemon::services::agents::accounts;
use fold_daemon::services::agents::accounts::lifecycle::{self as login_states, LoginKey};
use fold_daemon::services::agents::accounts::{check, omp as omp_accounts};
use hyper::Method;
use serde_json::json;
use thiserror::Error;

use super::remote::{RemoteError, refusal, request_project_with};
use crate::init::host_paths;
use crate::output;
use crate::serve::{Dirs, current_thread_runtime};

mod lifecycle;
mod omp;
mod preview;

/// The most bytes `fld account add` reads from a pipe: far more than a token, so a file given by mistake is refused as no token.
const MAX_INPUT: u64 = 64 * 1024;

#[derive(Args, Debug)]
pub struct AccountArgs {
    #[command(subcommand)]
    command: AccountCommand,
}

impl AccountArgs {
    /// The folder that `fld account use --project` names.
    pub(crate) fn project(&self) -> Option<&Path> {
        match &self.command {
            AccountCommand::Use(args) => args.project.as_deref(),
            AccountCommand::Add(_)
            | AccountCommand::Disable(_)
            | AccountCommand::Drain(_)
            | AccountCommand::Enable(_)
            | AccountCommand::Inspect(_)
            | AccountCommand::Verify(_)
            | AccountCommand::Login(_)
            | AccountCommand::Link { .. }
            | AccountCommand::List { .. }
            | AccountCommand::Preview(_)
            | AccountCommand::Remove(_)
            | AccountCommand::Update(_) => None,
        }
    }
}

#[derive(Subcommand, Debug)]
enum AccountCommand {
    /// Sign in at a host terminal: with Claude Code on Linux for Anthropic, or with omp in a private profile fold-NAME (`--runtime omp`, the only choice for another provider). An Anthropic account holds one login of each harness, so this adds the missing one to an existing name. Does not run a model turn
    Login(LoginArgs),
    /// Register the login a private omp profile holds for one provider, as the omp login of the account NAME, which can hold a Claude Code login of Anthropic too. omp's own login needs no link: it is the account default. Does not change the terminal login
    Link {
        name: String,
        /// The provider id as omp names it, such as anthropic or openai-codex
        #[arg(long)]
        provider: String,
        /// The omp profile that holds the login
        #[arg(long)]
        profile: String,
    },
    /// Add a Claude subscription with a `claude setup-token` token from stdin. With --verify, or when you agree at a terminal, one small paid Claude Code turn checks the token first; without a check it shows as Not verified
    Add(TokenArgs),
    /// Check a login now and record it as verified when the check passes. A Claude Code check is one small paid turn, which you confirm; an omp check sends no prompt
    Verify(lifecycle::VerifyArgs),
    /// Stop new starts on a login: agents that run on it keep it until their work ends. Removal stays refused while agents use it
    Drain(lifecycle::TargetArgs),
    /// Stop every use of a login now: fold ends the processes on it and its agents wait for a login, never on another one. Revoke the login at the provider too if it leaked
    Disable(lifecycle::TargetArgs),
    /// Make a drained or disabled login active again, after it passes a new check
    Enable(lifecycle::VerifyArgs),
    /// Show a login's state, the projects that select it, and the agents that run on it, wait for it or would start on it
    Inspect(lifecycle::TargetArgs),
    /// List the provider's registered accounts and the projects that use each
    List {
        /// The provider id as omp names it
        #[arg(long, default_value = ANTHROPIC)]
        provider: String,
    },
    /// Show registered projects, their accounts and role models, and optional host profile mappings without changing anything or contacting a provider
    Preview(preview::PreviewArgs),
    /// Remove an account, or with --runtime only its login of one harness. This deletes a setup token but only unlinks a native login. Revoke access at the provider
    Remove(RemoveArgs),
    /// Select the project's account for one provider; default is the own login of whichever harness a role runs on. Workers switch between turns. A change of native login starts a new session
    Use(UseArgs),
    /// Give an account a new token from stdin, as for an expired or revoked one; with --verify, or when you agree at a terminal, one small paid Claude Code turn checks the token first
    Update(TokenArgs),
}

#[derive(Args, Debug)]
struct TokenArgs {
    /// The account's name, such as work-a
    name: String,
    #[command(flatten)]
    check: lifecycle::VerifyChoice,
}

#[derive(Args, Debug)]
pub(super) struct NativeArgs {
    /// The account's name, such as work-a
    pub(super) name: String,
    /// The provider id as omp names it, such as anthropic or openai-codex
    #[arg(long, default_value = ANTHROPIC)]
    pub(super) provider: String,
}

#[derive(Args, Debug)]
struct RemoveArgs {
    #[command(flatten)]
    account: NativeArgs,
    /// Remove only the account's login of this harness and keep its other login
    #[arg(long, value_parser = ["claude", "omp"])]
    runtime: Option<String>,
}

#[derive(Args, Debug)]
struct LoginArgs {
    #[command(flatten)]
    account: NativeArgs,
    /// The harness whose login this is; Claude Code by default for Anthropic, omp for every other provider
    #[arg(long, value_parser = ["claude", "omp"])]
    runtime: Option<String>,
    /// Sign in again to an existing login in place: fold compares the new identity with the recorded one before the agents on it use the new sign-in
    #[arg(long)]
    again: bool,
    /// With --again, take a new sign-in whose identity differs from the recorded one, or that fold cannot match; the agents on the login start new sessions
    #[arg(long, requires = "again")]
    accept_new_identity: bool,
}

pub(super) fn checked_provider(provider: &str) -> Result<&str, AccountError> {
    omp_accounts::check_provider(provider)?;
    Ok(provider)
}

#[derive(Args, Debug)]
struct UseArgs {
    #[command(flatten)]
    account: NativeArgs,
    /// Unix socket of the daemon; overrides daemon.toml (default $XDG_RUNTIME_DIR/fold/fold.sock)
    #[arg(long)]
    socket: Option<PathBuf>,
    /// The project directory or a directory inside it; defaults to the current directory
    #[arg(long, value_name = "DIR")]
    project: Option<PathBuf>,
}

#[derive(Debug, Error)]
pub enum AccountError {
    #[error(transparent)]
    Fold(#[from] FoldError),
    #[error(transparent)]
    Daemon(#[from] RemoteError),
    #[error("{0}")]
    Login(&'static str),
    #[error("cannot read the token from stdin: {0}")]
    Read(io::Error),
    #[error("cannot start the async runtime: {0}")]
    Runtime(io::Error),
    #[error("cannot write the output: {0}")]
    Write(#[from] io::Error),
}

impl AccountError {
    /// The stable code of the errors that have one.
    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Fold(error) => Some(error.code()),
            Self::Daemon(error) => error.code(),
            Self::Login(_) | Self::Read(_) | Self::Runtime(_) | Self::Write(_) => None,
        }
    }

    /// The hint that names the next step, when a refusal carries one.
    pub fn hint(&self) -> Option<&str> {
        match self {
            Self::Fold(error) => error.hint(),
            Self::Daemon(error) => error.hint(),
            _ => None,
        }
    }
}

/// Host provisioning works while the daemon is down. Only `use` goes through the daemon to change the project's selection.
pub fn run(
    args: &AccountArgs,
    dirs: &Dirs,
    input: &mut impl Read,
    terminal: bool,
    out: &mut impl Write,
) -> Result<(), AccountError> {
    match &args.command {
        AccountCommand::Link {
            name,
            provider,
            profile,
        } => {
            omp::link(
                dirs,
                checked_provider(provider)?,
                &AccountName::parse(name)?,
                profile.clone(),
                out,
            )?;
        }
        AccountCommand::Login(args)
            if args.account.provider != ANTHROPIC || args.runtime.as_deref() == Some("omp") =>
        {
            if args.runtime.as_deref() == Some("claude") {
                return Err(AccountError::Login(
                    "Claude Code signs in to Anthropic only; use --runtime omp for another provider",
                ));
            }
            let provider = checked_provider(&args.account.provider)?;
            let name = AccountName::parse(&args.account.name)?;
            if args.again {
                omp::relogin(
                    dirs,
                    provider,
                    &name,
                    args.accept_new_identity,
                    terminal,
                    out,
                )?;
                lifecycle::apply(dirs, out)?;
            } else {
                omp::login(dirs, provider, &name, terminal, out)?;
            }
        }
        AccountCommand::Login(login_args) => {
            let args = &login_args.account;
            let name = AccountName::parse(&args.name)?;
            name.check_not_reserved()?;
            if !terminal {
                return Err(AccountError::Login(
                    "run `fld account login <name>` in a terminal on the host, without piping input",
                ));
            }
            if fold_core::profiles::looks_like_credential(name.as_str()) {
                return Err(AccountError::Login(
                    "use a name such as work-a, not a credential",
                ));
            }
            let dir = host_paths(dirs)?.accounts_dir();
            if login_args.again {
                let check = relogin(&dir, &name, login_args.accept_new_identity)?;
                output::line(out, &relogin_line(&name, check))?;
                lifecycle::apply(dirs, out)?;
            } else {
                login(&dir, &name)?;
                output::line(out, &added_line(&name))?;
                output::line(out, &not_verified_line(&name))?;
            }
        }
        AccountCommand::Add(args) => {
            let name = AccountName::parse(&args.name)?;
            name.check_not_reserved()?;
            let token = check_token(&read_token(input, terminal)?)?;
            let dir = host_paths(dirs)?.accounts_dir();
            accounts::check_change(&dir, &name, false)?;
            let checked = if args.check.wanted(terminal)? {
                Some(checked_token(&name, &token, false, terminal)?)
            } else {
                None
            };
            accounts::add(&dir, &name, &token, SystemClock.now())?;
            output::line(out, &added_line(&name))?;
            after_store(&dir, out, &name, checked)?;
        }
        AccountCommand::Update(args) => {
            let name = AccountName::parse(&args.name)?;
            name.check_not_reserved()?;
            let token = check_token(&read_token(input, terminal)?)?;
            let dir = host_paths(dirs)?.accounts_dir();
            accounts::check_change(&dir, &name, true)?;
            let checked = if args.check.wanted(terminal)? {
                Some(checked_token(&name, &token, true, terminal)?)
            } else {
                None
            };
            accounts::update(&dir, &name, &token, SystemClock.now())?;
            output::line(out, &updated_line(&name))?;
            after_store(&dir, out, &name, checked)?;
        }
        AccountCommand::List { provider } if provider != ANTHROPIC => {
            omp::list(dirs, checked_provider(provider)?, out)?;
        }
        AccountCommand::List { .. } => {
            let host = host_paths(dirs)?;
            let runtime = current_thread_runtime().map_err(AccountError::Runtime)?;
            let usage = runtime.block_on(accounts::usage_on_host(&host))?;
            let listed = accounts::list(&host.accounts_dir())?;
            let default = AccountName::default_account();
            if accounts::claude_login(|name| std::env::var_os(name)) {
                let projects = usage.get(&default).map(Vec::as_slice).unwrap_or(&[]);
                output::line(out, &default_line(projects))?;
            }
            let dir = host.accounts_dir();
            for account in listed {
                let projects = usage.get(&account.name).map(Vec::as_slice).unwrap_or(&[]);
                let kind = if account.native {
                    "native Claude login"
                } else {
                    "stored setup token"
                };
                output::line(
                    out,
                    &format!(
                        "{}; {}",
                        list_line(
                            &account.name,
                            account.native,
                            &output::local_time(account.added_at),
                            projects,
                        ),
                        lifecycle::list_words(
                            &dir,
                            Runtime::Claude,
                            ANTHROPIC,
                            &account.name,
                            account.added_at,
                            kind,
                        )
                    ),
                )?;
            }
            omp::list(dirs, ANTHROPIC, out)?;
        }
        AccountCommand::Preview(args) => preview::run(args, dirs, out)?,
        AccountCommand::Verify(args) => lifecycle::verify(dirs, args, terminal, out)?,
        AccountCommand::Drain(args) => {
            lifecycle::set_state(dirs, args, LoginState::Draining, out)?;
        }
        AccountCommand::Disable(args) => {
            lifecycle::set_state(dirs, args, LoginState::Disabled, out)?;
        }
        AccountCommand::Enable(args) => lifecycle::enable(dirs, args, terminal, out)?,
        AccountCommand::Inspect(args) => lifecycle::inspect(dirs, args, out)?,
        AccountCommand::Remove(args) => {
            let name = AccountName::parse(&args.account.name)?;
            let provider = checked_provider(&args.account.provider)?;
            let runtime = match args.runtime.as_deref() {
                Some("claude") => Some(Runtime::Claude),
                Some(_) => Some(Runtime::Omp),
                None => None,
            };
            name.check_not_reserved()?;
            lifecycle::refuse_removal_in_use(dirs, provider, &name, runtime)?;
            let host = host_paths(dirs)?;
            let tokio = current_thread_runtime().map_err(AccountError::Runtime)?;
            let removed =
                tokio.block_on(accounts::remove_on_host(&host, provider, &name, runtime))?;
            match removed.claude {
                Some(true) => output::line(
                    out,
                    &format!(
                        "unlinked the Claude Code login of account {name} from fold. Claude Code kept its login and files. To revoke access, disconnect Claude Code in your Claude account settings."
                    ),
                )?,
                Some(false) => {
                    output::line(out, &format!("removed the token of account {name}"))?;
                }
                None => {}
            }
            if removed.omp {
                output::line(
                    out,
                    &format!(
                        "unlinked the omp login of account {name} for {provider} from fold. omp kept its login and files. Revoke access in the provider's account settings."
                    ),
                )?;
            }
        }
        AccountCommand::Use(args) if args.account.provider != ANTHROPIC => {
            omp::select(
                args,
                checked_provider(&args.account.provider)?,
                &AccountName::parse(&args.account.name)?,
                out,
            )?;
        }
        AccountCommand::Use(args) => {
            let name = AccountName::parse(&args.account.name)?;
            let request = |method, action, body| {
                request_project_with(
                    args.socket.as_deref(),
                    args.project.as_deref(),
                    method,
                    action,
                    body,
                )
            };
            let current = request(Method::GET, "workers", None)?;
            refusal(&current)?;
            let body = selection_body(ANTHROPIC, &name, &current.body);
            let response = request(Method::PUT, "account", Some(&body))?;
            refusal(&response)?;
            output::line(out, &use_line(&name))?;
        }
    }
    Ok(())
}

fn login(dir: &Path, name: &AccountName) -> Result<(), AccountError> {
    let home = accounts::prepare_native(dir, name)?;
    let binding = accounts::Binding::Native(home.clone());
    let auth = || {
        let mut command = Command::new("claude");
        binding.apply(&mut command, name);
        command.current_dir(&home).arg("auth");
        command
    };
    // Only the interactive command inherits the terminal. Claude Code handles the whole sign-in.
    let result = auth().arg("login").status().map_err(|_| {
        AccountError::Login("cannot run `claude auth login`; check that Claude Code is on PATH")
    })?;
    if !result.success() {
        return Err(AccountError::Login(
            "Claude Code did not complete sign-in. fold did not add the account.",
        ));
    }
    let Some(identity) = signed_in(
        dir,
        auth().args(["status", "--json"]),
        Duration::from_secs(10),
    )?
    else {
        return Err(AccountError::Login(
            "`claude auth status` did not confirm a Claude.ai login. fold did not add the account. Sign in again with `fld account login <name>`.",
        ));
    };
    accounts::register_native(dir, name, &home, identity, SystemClock.now())?;
    Ok(())
}

/// Signs the native login `name` in again into a fresh folder and moves it into the account only when its identity is the recorded one, or when the person accepts the other one with `accept` or at the terminal. The running agents keep the old login until then.
fn relogin(dir: &Path, name: &AccountName, accept: bool) -> Result<IdentityCheck, AccountError> {
    let staging = accounts::prepare_relogin(dir, name)?;
    let binding = accounts::Binding::Native(staging.clone());
    let auth = || {
        let mut command = Command::new("claude");
        binding.apply(&mut command, name);
        command.current_dir(&staging).arg("auth");
        command
    };
    let result = auth().arg("login").status().map_err(|_| {
        AccountError::Login("cannot run `claude auth login`; check that Claude Code is on PATH")
    })?;
    let identity = if result.success() {
        signed_in(
            dir,
            auth().args(["status", "--json"]),
            Duration::from_secs(10),
        )
        .inspect_err(|_| {
            let _ = std::fs::remove_dir_all(&staging);
        })?
    } else {
        None
    };
    let Some(identity) = identity else {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(AccountError::Login(
            "Claude Code did not confirm the new sign-in. fold kept the old login.",
        ));
    };
    let recorded = login_states::identity(dir, &LoginKey::new(Runtime::Claude, ANTHROPIC, name))?;
    let check = fold_core::accounts::identity_check(recorded.as_deref(), identity.as_deref());
    let accept = accept
        || (check != IdentityCheck::Same
            && lifecycle::confirm(&format!(
                "{} Use the new sign-in for {name}? Its agents start new sessions [y/N]",
                fold_core::accounts::identity_changed(check, ANTHROPIC, name).message()
            ))?);
    Ok(accounts::replace_native(
        dir,
        name,
        &staging,
        identity,
        accept,
        SystemClock.now(),
    )?)
}

fn relogin_line(name: &AccountName, check: IdentityCheck) -> String {
    let effect = if check == IdentityCheck::Same {
        "the same identity: each agent on it continues in its own session at its next safe boundary"
    } else {
        "another identity, which you accepted: each agent on it starts a new session for the same assignment at its next safe boundary"
    };
    format!(
        "signed {name} in again with {effect}. It is Not verified until `fld account verify {name}`"
    )
}

fn not_verified_line(name: &AccountName) -> String {
    format!(
        "{name} is Not verified: `fld account verify {name}` checks it with one small paid turn"
    )
}

/// Keep status output off disk and out of diagnostics. A helper can hold the pipe open even after Claude Code exits, so the deadline covers both EOF and exit. `Some` with the host-keyed digest of the login's identity in `dir`, when the status names one, once Claude Code confirms a Claude.ai login.
fn signed_in(
    dir: &Path,
    command: &mut Command,
    timeout: Duration,
) -> Result<Option<Option<String>>, AccountError> {
    let Some(status) = confirmed_status(command, timeout) else {
        return Ok(None);
    };
    Ok(Some(login_states::claude_identity_of(dir, &status)?))
}

/// The output of `claude auth status --json` when it confirms a Claude.ai login.
fn confirmed_status(command: &mut Command, timeout: Duration) -> Option<Vec<u8>> {
    use std::os::unix::process::CommandExt as _;

    let Ok(mut child) = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
    else {
        return None;
    };
    match read_status(&mut child, timeout) {
        Ok(verified) => verified,
        Err(_) => {
            check::kill_group(&mut child);
            None
        }
    }
}

fn read_status(child: &mut std::process::Child, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
    const MAX_STATUS: u64 = 64 * 1024;
    let stdout = child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
    rustix::fs::fcntl_setfl(&stdout, rustix::fs::OFlags::NONBLOCK)?;
    let mut pipe = stdout.take(MAX_STATUS + 1);
    let mut bytes = Vec::new();
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        match pipe.read_to_end(&mut bytes) {
            _ if pipe.limit() == 0 => return Err(io::ErrorKind::InvalidData.into()),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
            Ok(_) => {
                if let Some(exit) = child.try_wait()? {
                    let confirmed = exit.success()
                        && serde_json::from_slice::<
                            fold_daemon::services::agents::claude::AuthStatus,
                        >(&bytes)
                        .is_ok_and(|status| {
                            status.logged_in && status.auth_method.as_deref() == Some("claude.ai")
                        });
                    return Ok(confirmed.then_some(bytes));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(io::ErrorKind::TimedOut.into())
}

/// Refuses `token` for the account `name` when the check's turn shows that the API refuses it; otherwise gives what the check found, which the caller stores the token after. `update` names the command in the refusal.
fn checked_token(
    name: &AccountName,
    token: &AccountToken,
    update: bool,
    terminal: bool,
) -> Result<TokenCheck, AccountError> {
    if terminal {
        let _ = output::line(
            &mut io::stderr().lock(),
            "fold checks the token with one small Claude Code turn…",
        );
    }
    match check::check_with_claude(
        Path::new("claude"),
        &accounts::Binding::Token(token.clone()),
        name,
    ) {
        TokenCheck::Rejected => Err(token_rejected(name, update).into()),
        checked => Ok(checked),
    }
}

/// The lines after a stored token: verified when the check's turn worked, else why fold could not check it, or that fold ran no check.
fn after_store(
    dir: &Path,
    out: &mut impl Write,
    name: &AccountName,
    checked: Option<TokenCheck>,
) -> Result<(), AccountError> {
    match checked {
        Some(TokenCheck::Works) => {
            if let Some(stamp) = accounts::stamp(dir, name)? {
                login_states::mark_verified(
                    dir,
                    &LoginKey::new(Runtime::Claude, ANTHROPIC, name),
                    stamp.added_at,
                    SystemClock.now(),
                    None,
                )?;
            }
            output::line(out, &format!("verified the token of {name}"))?;
        }
        Some(checked) => warn_unchecked(out, name, checked)?,
        None => output::line(out, &not_verified_line(name))?,
    }
    Ok(())
}

/// The lines after a change whose token fold could not check: why, and what the person can do.
fn warn_unchecked(
    out: &mut impl Write,
    name: &AccountName,
    checked: TokenCheck,
) -> Result<(), AccountError> {
    if let TokenCheck::Unchecked(why) = checked {
        output::line(out, &unchecked_line(why))?;
        output::line(out, &format!("hint: {}", why.hint(name)))?;
    }
    Ok(())
}

fn unchecked_line(why: Unchecked) -> String {
    format!(
        "warning: fold could not check the token now: {}. fold stored it; a worker whose login the API refuses waits for a working login, and Needs you names the account",
        why.words()
    )
}

fn added_line(name: &AccountName) -> String {
    format!(
        "added account {name}; run `fld account use {name}` in a project folder to give its workers this subscription"
    )
}

fn updated_line(name: &AccountName) -> String {
    format!(
        "account {name} has the new token: each running worker of a project that uses it restarts in its own session with it before its next turn, a working one when its current turn ends, and every worker that starts or resumes from now on starts with it"
    )
}

fn used_by(projects: &[String]) -> String {
    if projects.is_empty() {
        "no project".to_owned()
    } else {
        projects.join(", ")
    }
}

fn default_line(projects: &[String]) -> String {
    format!(
        "{} Claude Code's own login used by {}",
        fold_core::accounts::DEFAULT_ACCOUNT,
        used_by(projects)
    )
}

fn list_line(name: &AccountName, native: bool, added: &str, projects: &[String]) -> String {
    let kind = if native { " (native Claude login)" } else { "" };
    format!("{name}{kind} added {added} used by {}", used_by(projects))
}

/// The token: one hidden line on a terminal, else everything the pipe gives.
fn read_token(input: &mut impl Read, terminal: bool) -> Result<String, AccountError> {
    if terminal {
        read_hidden_line()
    } else {
        read_piped(input)
    }
}

/// The selection of `name` for `provider`, with the selection the daemon reported in `workers` as `expected_account`, so a change made since is refused as stale. A daemon that reports no `providers` reports Anthropic's selection as `account`; a label that is no account name, as a redacted one, sends no expectation.
fn selection_body(
    provider: &str,
    name: &AccountName,
    workers: &serde_json::Value,
) -> serde_json::Value {
    let reported = workers["providers"]
        .as_array()
        .and_then(|providers| providers.iter().find(|entry| entry["provider"] == provider))
        .map(|entry| &entry["account"])
        .or_else(|| (provider == ANTHROPIC).then(|| &workers["account"]["account"]))
        .and_then(serde_json::Value::as_str)
        .filter(|label| AccountName::parse(label).is_ok());
    let mut body = json!({ "provider": provider, "account": name.as_str() });
    if let Some(expected) = reported {
        body["expected_account"] = json!(expected);
    }
    body
}

fn use_line(name: &AccountName) -> String {
    format!(
        "the project uses account {name}: workers switch between turns. A change of native login starts a new session with the same assignment. A running `fld claude` keeps its account until you start it again."
    )
}

/// Everything a pipe or a file gives, up to [`MAX_INPUT`] bytes.
fn read_piped(input: &mut impl Read) -> Result<String, AccountError> {
    let mut bytes = Vec::new();
    input
        .take(MAX_INPUT + 1)
        .read_to_end(&mut bytes)
        .map_err(AccountError::Read)?;
    if bytes.len() as u64 > MAX_INPUT {
        bytes.clear();
        bytes.extend_from_slice(b"\n\n");
    }
    String::from_utf8(bytes).map_err(|_| AccountError::Read(io::ErrorKind::InvalidData.into()))
}

/// One line from the terminal, which does not show what the person pastes, after a prompt on stderr. The terminal reads byte by byte without echo and without signals, so Ctrl-C ends the read here and the terminal's own settings come back before the line is checked; Ctrl-C and Ctrl-D on an empty line end it without a token.
fn read_hidden_line() -> Result<String, AccountError> {
    use rustix::termios::{LocalModes, OptionalActions, SpecialCodeIndex, tcgetattr, tcsetattr};
    let stdin = io::stdin();
    let mut stderr = io::stderr().lock();
    output::line(
        &mut stderr,
        "paste the token that `claude setup-token` printed, then press Enter:",
    )
    .map_err(AccountError::Write)?;
    let saved = tcgetattr(&stdin).ok();
    if let Some(saved) = &saved {
        let mut quiet = saved.clone();
        quiet
            .local_modes
            .remove(LocalModes::ECHO | LocalModes::ICANON | LocalModes::ISIG);
        quiet.special_codes[SpecialCodeIndex::VMIN] = 1;
        quiet.special_codes[SpecialCodeIndex::VTIME] = 0;
        let _ = tcsetattr(&stdin, OptionalActions::Now, &quiet);
    }
    let read = hidden_line(&mut stdin.lock());
    if let Some(saved) = &saved {
        let _ = tcsetattr(&stdin, OptionalActions::Now, saved);
    }
    let _ = output::line(&mut stderr, "");
    read
}

const CTRL_C: u8 = 0x03;
const CTRL_D: u8 = 0x04;
const BACKSPACE: u8 = 0x08;
const DELETE: u8 = 0x7f;

/// The line the person types or pastes into a terminal without line editing: Enter ends it, Backspace and Delete take back a character, Ctrl-C cancels, and Ctrl-D or the end of input end it.
fn hidden_line(input: &mut impl Read) -> Result<String, AccountError> {
    let mut line = Vec::new();
    let mut byte = [0_u8; 1];
    loop {
        if input.read(&mut byte).map_err(AccountError::Read)? == 0 {
            break;
        }
        match byte[0] {
            b'\n' | b'\r' | CTRL_D => break,
            CTRL_C => return Err(AccountError::Read(io::ErrorKind::Interrupted.into())),
            BACKSPACE | DELETE => {
                line.pop();
            }
            other => line.push(other),
        }
        if line.len() as u64 > MAX_INPUT {
            return Ok("\n\n".to_owned());
        }
    }
    String::from_utf8(line).map_err(|_| AccountError::Read(io::ErrorKind::InvalidData.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(text: &str) -> AccountName {
        AccountName::parse(text).unwrap()
    }

    #[test]
    fn the_lines_name_accounts_and_projects_and_never_a_token() {
        assert_eq!(
            list_line(&name("work-a"), false, "2026-11-14 10:00", &[]),
            "work-a added 2026-11-14 10:00 used by no project"
        );
        assert_eq!(
            list_line(
                &name("work-a"),
                false,
                "2026-11-14 10:00",
                &["demo".to_owned(), "shop".to_owned()]
            ),
            "work-a added 2026-11-14 10:00 used by demo, shop"
        );
        assert!(added_line(&name("work-a")).contains("fld account use work-a"));
        assert!(updated_line(&name("work-a")).contains("before its next turn"));
        assert_eq!(
            default_line(&["app".to_owned()]),
            "default Claude Code's own login used by app"
        );
        assert!(use_line(&name("work-b")).contains("fld claude"));
    }

    #[test]
    fn a_selection_expects_the_reported_selection_of_its_provider() {
        let view = json!({
            "account": {"account": "work-a"},
            "providers": [
                {"provider": "anthropic", "account": "work-a"},
                {"provider": "openai-codex", "account": "default"},
            ],
        });
        assert_eq!(
            selection_body(ANTHROPIC, &name("work-b"), &view),
            json!({"provider": "anthropic", "account": "work-b", "expected_account": "work-a"})
        );
        assert_eq!(
            selection_body("openai-codex", &name("codex"), &view)["expected_account"],
            "default"
        );
        let older = json!({"account": {"account": "default"}});
        assert_eq!(
            selection_body(ANTHROPIC, &name("work-b"), &older)["expected_account"],
            "default"
        );
        let redacted = json!({"account": {"account": "[redacted]"}});
        assert_eq!(
            selection_body(ANTHROPIC, &name("work-b"), &redacted),
            json!({"provider": "anthropic", "account": "work-b"})
        );
        assert!(
            selection_body("openai-codex", &name("codex"), &older)
                .get("expected_account")
                .is_none()
        );
    }

    #[test]
    fn an_unchecked_token_names_why_and_the_next_step() {
        assert!(unchecked_line(Unchecked::Network).starts_with(
            "warning: fold could not check the token now: Claude Code could not reach the model."
        ));
        let mut out = Vec::new();
        warn_unchecked(
            &mut out,
            &AccountName::parse("work-a").unwrap(),
            TokenCheck::Unchecked(Unchecked::Timeout),
        )
        .unwrap();
        let shown = String::from_utf8(out).unwrap();
        assert!(
            shown.contains("the turn did not end within 60 seconds")
                && shown.contains("\nhint: `fld account update work-a`"),
            "{shown}"
        );
        assert!(not_verified_line(&name("work-a")).contains("fld account verify work-a"));
        assert!(relogin_line(&name("work-a"), IdentityCheck::Same).contains("its own session"));
        assert!(relogin_line(&name("work-a"), IdentityCheck::Different).contains("new session"));
    }

    #[test]
    fn a_status_probe_never_accepts_truncated_output_or_waits_for_a_lingering_helper() {
        for script in [
            r#"echo '{"loggedIn":true,"authMethod":"claude.ai"}'; printf '%70000s' ' '"#,
            r#"echo '{"loggedIn":true,"authMethod":"claude.ai"}'; sleep 30 &"#,
        ] {
            let mut probe = Command::new("sh");
            probe.args(["-c", script]);
            let started = Instant::now();
            assert!(confirmed_status(&mut probe, Duration::from_millis(250)).is_none());
            assert!(started.elapsed() < Duration::from_secs(5));
        }
    }

    #[test]
    fn a_hidden_line_ends_at_enter_takes_back_a_character_and_cancels_at_ctrl_c() {
        let mut typed: &[u8] = b"sk-ant-oat01-aaaaaaaaaaaaaaaaaaaaaaaX\x7f\rrest";
        assert_eq!(
            hidden_line(&mut typed).unwrap(),
            "sk-ant-oat01-aaaaaaaaaaaaaaaaaaaaaaa"
        );
        let mut cancelled: &[u8] = b"sk-ant\x03";
        assert!(matches!(
            hidden_line(&mut cancelled),
            Err(AccountError::Read(error)) if error.kind() == io::ErrorKind::Interrupted
        ));
        let mut ended: &[u8] = b"abc\x04def";
        assert_eq!(hidden_line(&mut ended).unwrap(), "abc");
        let mut empty: &[u8] = b"";
        assert_eq!(hidden_line(&mut empty).unwrap(), "");
        let huge = vec![b'a'; 70_000];
        assert_eq!(
            check_token(&hidden_line(&mut huge.as_slice()).unwrap())
                .unwrap_err()
                .code(),
            fold_core::codes::INVALID_ACCOUNT_TOKEN
        );
    }

    #[test]
    fn a_pipe_gives_its_text_and_a_huge_one_gives_no_token() {
        let mut small: &[u8] = b"sk-ant-oat01-aaaaaaaaaaaaaaaaaaaaaaaa\n";
        assert_eq!(
            read_piped(&mut small).unwrap(),
            "sk-ant-oat01-aaaaaaaaaaaaaaaaaaaaaaaa\n"
        );
        let big = vec![b'a'; 70_000];
        let text = read_piped(&mut big.as_slice()).unwrap();
        assert_eq!(
            check_token(&text).unwrap_err().code(),
            fold_core::codes::INVALID_ACCOUNT_TOKEN
        );
        let mut broken: &[u8] = &[0xff, 0xfe];
        assert!(matches!(
            read_piped(&mut broken),
            Err(AccountError::Read(_))
        ));
    }
}
