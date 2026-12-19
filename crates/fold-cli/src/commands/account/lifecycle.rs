use std::io::{self, BufRead as _, Write};
use std::path::Path;

use clap::Args;
use fold_core::accounts::{AccountName, LoginState, LoginUse, TokenCheck, removal_refused};
use fold_core::config::{ANTHROPIC, Runtime};
use fold_core::layout::AGENT_ENV;
use fold_core::policy::{Starter, account_step};
use fold_core::{Clock, FoldError, Timestamp};
use fold_daemon::SystemClock;
use fold_daemon::services::agents::accounts::lifecycle::{self, LoginKey, LoginStatus};
use fold_daemon::services::agents::accounts::{self, check, omp as omp_accounts};
use hyper::Method;
use serde_json::Value;

use super::{AccountError, NativeArgs, checked_provider};
use crate::init::host_paths;
use crate::output;
use crate::serve::{Dirs, current_thread_runtime};
use fold_cli::daemon_client::{ClientConfig, ClientError, DaemonClient};

#[derive(Args, Debug)]
pub(super) struct TargetArgs {
    #[command(flatten)]
    pub(super) account: NativeArgs,
    /// Only the account's login of this harness; every login of the account without it
    #[arg(long, value_parser = ["claude", "omp"])]
    pub(super) runtime: Option<String>,
}

#[derive(Args, Debug)]
pub(super) struct VerifyArgs {
    #[command(flatten)]
    pub(super) login: TargetArgs,
    /// Run the paid check of a Claude Code login without asking first
    #[arg(long)]
    pub(super) yes: bool,
}

/// Whether to run the paid check of a new token: the flag, else the person's answer at a terminal, else no check.
#[derive(Args, Debug, Default)]
pub(super) struct VerifyChoice {
    /// Check the token with one small paid Claude Code turn before fold stores it
    #[arg(long, conflicts_with = "no_verify")]
    pub(super) verify: bool,
    /// Store the token without a check; it shows as Not verified until `fld account verify`
    #[arg(long)]
    pub(super) no_verify: bool,
}

impl VerifyChoice {
    pub(super) fn wanted(&self, terminal: bool) -> Result<bool, AccountError> {
        if self.verify || self.no_verify {
            return Ok(self.verify);
        }
        if !terminal {
            return Ok(false);
        }
        confirm(PAID_QUESTION)
    }
}

const PAID_QUESTION: &str = "check the login now with one small paid Claude Code turn? It uses the login's subscription [y/N]";

/// Asks `question` on stderr and reads the answer from the terminal: only y or yes agrees.
pub(super) fn confirm(question: &str) -> Result<bool, AccountError> {
    let mut stderr = io::stderr().lock();
    write!(stderr, "{question} ").map_err(AccountError::Write)?;
    stderr.flush().map_err(AccountError::Write)?;
    let mut answer = String::new();
    io::stdin()
        .lock()
        .read_line(&mut answer)
        .map_err(AccountError::Read)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// The keys of the logins that `args` names, each with its registration time; refused when the account has none of them.
fn logins(dir: &Path, args: &TargetArgs) -> Result<Vec<(LoginKey, Timestamp)>, AccountError> {
    let provider = checked_provider(&args.account.provider)?;
    let name = AccountName::parse(&args.account.name)?;
    name.check_not_reserved()?;
    let wanted = args.runtime.as_deref().map(|runtime| {
        if runtime == "omp" {
            Runtime::Omp
        } else {
            Runtime::Claude
        }
    });
    let mut found = Vec::new();
    for runtime in Runtime::ALL {
        if wanted.is_some_and(|wanted| wanted != runtime) {
            continue;
        }
        let added_at = match runtime {
            Runtime::Claude if provider == ANTHROPIC => accounts::list(dir)?
                .into_iter()
                .find(|entry| entry.name == name)
                .map(|entry| entry.added_at),
            Runtime::Claude => None,
            Runtime::Omp => omp_accounts::find(dir, provider, &name)?
                .and_then(|binding| binding.stamp)
                .map(|stamp| stamp.added_at),
        };
        if let Some(added_at) = added_at {
            found.push((LoginKey::new(runtime, provider, &name), added_at));
        }
    }
    if found.is_empty() {
        return Err(accounts::not_found(&name).into());
    }
    Ok(found)
}

fn label(runtime: Runtime) -> &'static str {
    match runtime {
        Runtime::Claude => "Claude Code login",
        Runtime::Omp => "omp login",
    }
}

/// `fld account verify`: checks each login the arguments name and records it as verified when the check passed. A Claude Code check is one small paid turn, which the person confirms; an omp check sends no prompt.
pub(super) fn verify(
    dirs: &Dirs,
    args: &VerifyArgs,
    terminal: bool,
    out: &mut impl Write,
) -> Result<(), AccountError> {
    let dir = host_paths(dirs)?.accounts_dir();
    for (key, _) in logins(&dir, &args.login)? {
        verify_one(&dir, &key, args.yes, terminal, out)?;
    }
    Ok(())
}

/// Checks one login; `Ok(true)` when it passed.
fn verify_one(
    dir: &Path,
    key: &LoginKey,
    yes: bool,
    terminal: bool,
    out: &mut impl Write,
) -> Result<bool, AccountError> {
    let name = &key.name;
    match key.runtime {
        Runtime::Claude => {
            if !yes && !(terminal && confirm(PAID_QUESTION)?) {
                return Err(FoldError::new(
                    fold_core::codes::PAID_CHECK_UNCONFIRMED,
                    format!("fold did not check the Claude Code login {name}: its check is one small paid turn"),
                )
                .with_hint(format!("run `fld account verify {name} --yes` to confirm the paid check"))
                .into());
            }
            match check::verify_claude(dir, Path::new("claude"), name, SystemClock.now())? {
                TokenCheck::Works => {
                    output::line(out, &format!("verified the Claude Code login {name}"))?;
                    Ok(true)
                }
                TokenCheck::Unchecked(why) => {
                    output::line(
                        out,
                        &format!(
                            "warning: fold could not check the Claude Code login {name} now: {}. It stays Not verified",
                            why.words()
                        ),
                    )?;
                    output::line(out, &format!("hint: {}", why.hint(name)))?;
                    Ok(false)
                }
                TokenCheck::Rejected => Err(check::login_rejected(name).into()),
            }
        }
        Runtime::Omp => {
            let binding = omp_accounts::binding(dir, &key.provider, name)?;
            let runtime = current_thread_runtime().map_err(AccountError::Runtime)?;
            runtime.block_on(omp_accounts::verify_status(&binding))?;
            let added_at = binding
                .stamp
                .as_ref()
                .map(|stamp| stamp.added_at)
                .ok_or_else(|| accounts::not_found(name))?;
            lifecycle::mark_verified(dir, key, added_at, SystemClock.now(), None)?;
            output::line(
                out,
                &format!("verified the omp login {name} for {}", key.provider),
            )?;
            Ok(true)
        }
    }
}

/// `fld account drain` and `disable`: set the state of each login the arguments name, then tell a running daemon, which ends the processes on a disabled login at once.
pub(super) fn set_state(
    dirs: &Dirs,
    args: &TargetArgs,
    state: LoginState,
    out: &mut impl Write,
) -> Result<(), AccountError> {
    let dir = host_paths(dirs)?.accounts_dir();
    for (key, _) in logins(&dir, args)? {
        lifecycle::set_state(&dir, &key, state, SystemClock.now())?;
        let line = match state {
            LoginState::Draining => format!(
                "the {} {} drains: agents that run on it keep it until their work ends, and nothing new starts on it",
                label(key.runtime),
                key.name
            ),
            LoginState::Disabled => format!(
                "the {} {} is disabled: fold makes no call with it, and its agents wait for a login. Revoke it at the provider if it leaked; `fld account enable {}` checks it before fold uses it again",
                label(key.runtime),
                key.name,
                key.name
            ),
            LoginState::Active => String::new(),
        };
        output::line(out, &line)?;
    }
    apply(dirs, out)
}

/// `fld account enable`: checks each login the arguments name, and makes it active only when the check passed. A running daemon applies the logins made active also when a later one of them is refused.
pub(super) fn enable(
    dirs: &Dirs,
    args: &VerifyArgs,
    terminal: bool,
    out: &mut impl Write,
) -> Result<(), AccountError> {
    let dir = host_paths(dirs)?.accounts_dir();
    let mut enabled = false;
    let result = enable_each(&dir, args, terminal, out, &mut enabled);
    if enabled {
        apply(dirs, out)?;
    }
    result
}

fn enable_each(
    dir: &Path,
    args: &VerifyArgs,
    terminal: bool,
    out: &mut impl Write,
    enabled: &mut bool,
) -> Result<(), AccountError> {
    for (key, _) in logins(dir, &args.login)? {
        let seen = lifecycle::statuses(dir)?.seen(&key);
        if !verify_one(dir, &key, args.yes, terminal, out)? {
            return Err(FoldError::new(
                fold_core::codes::ACCOUNT_DISABLED,
                format!(
                    "fold could not verify the {} {}, so it keeps its state",
                    label(key.runtime),
                    key.name
                ),
            )
            .with_hint(format!(
                "run `fld account enable {}` again once the check can run",
                key.name
            ))
            .into());
        }
        // A drain or a disable that came during the check wins over this enable.
        if let Err(state) =
            lifecycle::set_state_if(dir, &key, seen, LoginState::Active, SystemClock.now())?
        {
            return Err(fold_core::accounts::login_refused(
                state,
                &key.provider,
                &key.name,
                &format!(
                    "the state of the {} {} changed during its check, so fold kept the new state; run `fld account enable {}` again to make it active",
                    label(key.runtime),
                    key.name,
                    key.name
                ),
            )
            .into());
        }
        *enabled = true;
        output::line(
            out,
            &format!("the {} {} is active", label(key.runtime), key.name),
        )?;
    }
    Ok(())
}

/// Tells a running daemon to apply the host's login states now, and prints what changed. Without a daemon no agent runs, and the next start applies them. A daemon that cannot be told is a warning, since the host's state changed already.
pub(super) fn apply(dirs: &Dirs, out: &mut impl Write) -> Result<(), AccountError> {
    let body = match host_request(dirs, Method::POST, "/api/v1/accounts/apply") {
        Ok(Some(body)) => body,
        Ok(None) => {
            output::line(
                out,
                "fold found no running daemon on this host, so no agent runs now; its next start applies the change",
            )?;
            return Ok(());
        }
        Err(error) => {
            output::line(
                out,
                &format!(
                    "warning: fold could not tell the running daemon about the change ({error}); agents keep their processes until it is told. Restart the daemon to apply the change"
                ),
            )?;
            return Ok(());
        }
    };
    output::line(out, "the running daemon applied the change")?;
    for project in body["projects"].as_array().into_iter().flatten() {
        let slug = project["project"].as_str().unwrap_or_default();
        for (key, words) in [
            ("parked", "wait for a login without a process"),
            ("resumed", "run again"),
        ] {
            let agents = names(&project[key]);
            if !agents.is_empty() {
                output::line(out, &format!("{slug}: {} {words}", agents.join(", ")))?;
            }
        }
    }
    let failed = names(&body["failed"]);
    if !failed.is_empty() {
        output::line(
            out,
            &format!(
                "warning: the projects {} could not apply the change; restart the daemon to apply it there",
                failed.join(", ")
            ),
        )?;
    }
    Ok(())
}

fn names(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// A request to the daemon that runs now over its socket, never starting one: `None` when none runs. Account administration goes only to the owner's socket.
fn host_request(dirs: &Dirs, method: Method, path: &str) -> Result<Option<Value>, AccountError> {
    // Without a socket location, as without XDG_RUNTIME_DIR, no daemon of the default place can run.
    let Ok(config) = crate::serve::client_config(None, dirs) else {
        return Ok(None);
    };
    let client = DaemonClient::new(
        ClientConfig::running(config.socket),
        crate::fold_name::current(),
    );
    let runtime = current_thread_runtime().map_err(AccountError::Runtime)?;
    match runtime.block_on(client.request(method, path, None)) {
        Ok(response) => {
            super::refusal(&response)?;
            Ok(Some(response.body))
        }
        Err(ClientError::NoDaemon { .. }) => Ok(None),
        Err(error) => Err(super::RemoteError::from(error).into()),
    }
}

/// The agents of the running daemon's projects that depend on `key`; `None` when no daemon runs, so no agent does.
pub(super) fn login_use(
    dirs: &Dirs,
    key: &LoginKey,
) -> Result<Option<Vec<LoginUse>>, AccountError> {
    let path = format!(
        "/api/v1/accounts/use?provider={}&account={}&runtime={}",
        key.provider,
        key.name,
        key.runtime.as_str()
    );
    let Some(body) = host_request(dirs, Method::GET, &path)? else {
        return Ok(None);
    };
    let uses = body["uses"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| LoginUse {
            project: entry["project"].as_str().unwrap_or_default().to_owned(),
            running: names(&entry["running"]),
            waiting: names(&entry["waiting"]),
            starts: names(&entry["starts"]),
        })
        .collect();
    Ok(Some(uses))
}

/// The removal refusal while agents run on or wait for a login, with the step that whoever runs the command can take: a human drains and moves the work, an agent asks a human.
pub(super) fn refuse_removal_in_use(
    dirs: &Dirs,
    provider: &str,
    name: &AccountName,
    runtime: Option<Runtime>,
) -> Result<(), AccountError> {
    let dir = host_paths(dirs)?.accounts_dir();
    let args = TargetArgs {
        account: NativeArgs {
            name: name.to_string(),
            provider: provider.to_owned(),
        },
        runtime: runtime.map(|runtime| runtime.as_str().to_owned()),
    };
    let Ok(keys) = logins(&dir, &args) else {
        return Ok(());
    };
    let mut uses: Vec<LoginUse> = Vec::new();
    for (key, _) in keys {
        for found in login_use(dirs, &key)?.unwrap_or_default() {
            match uses.iter_mut().find(|known| known.project == found.project) {
                Some(known) => {
                    known.running.extend(found.running);
                    known.waiting.extend(found.waiting);
                    known.starts.extend(found.starts);
                }
                None => uses.push(found),
            }
        }
    }
    if uses.iter().all(LoginUse::is_empty) {
        return Ok(());
    }
    let starter = if std::env::var_os(AGENT_ENV).is_some() {
        Starter::ShortLived
    } else {
        Starter::Human
    };
    Err(removal_refused(provider, name, &uses, &removal_step(&starter, name)).into())
}

/// The step that frees a login for removal, for whoever was refused: an agent asks a human, since only a human manages the logins.
fn removal_step(starter: &Starter, name: &AccountName) -> String {
    account_step(
        starter,
        &format!(
            "drain the login with `fld account drain {name}`, select another login for those projects in Settings → Accounts, and remove it once `fld account inspect {name}` lists no agent"
        ),
    )
}

fn status_words(kind: &str, status: &LoginStatus) -> String {
    let verified = match status.verified_at {
        Some(at) => format!("verified {}", output::local_time(at)),
        None => "Not verified".to_owned(),
    };
    let state = match status.state {
        LoginState::Active => String::new(),
        state => format!(
            " · {}{}",
            state.as_str(),
            status
                .state_at
                .map(|at| format!(" since {}", output::local_time(at)))
                .unwrap_or_default()
        ),
    };
    format!("{kind} · {verified}{state}")
}

/// The words `fld account list` adds to a login: how fold holds it, whether fold verified it, and its state.
pub(super) fn list_words(
    dir: &Path,
    runtime: Runtime,
    provider: &str,
    name: &AccountName,
    added_at: Timestamp,
    kind: &str,
) -> String {
    let status = lifecycle::status(dir, &LoginKey::new(runtime, provider, name), added_at)
        .unwrap_or(LoginStatus {
            state: LoginState::Disabled,
            ..LoginStatus::default()
        });
    status_words(kind, &status)
}

/// `fld account inspect`: each login of the account with its state, the projects that select it, and the agents of the running daemon that run on it, wait for it or would start on it.
pub(super) fn inspect(
    dirs: &Dirs,
    args: &TargetArgs,
    out: &mut impl Write,
) -> Result<(), AccountError> {
    let host = host_paths(dirs)?;
    let dir = host.accounts_dir();
    let keys = logins(&dir, args)?;
    let name = &keys[0].0.name;
    let provider = &keys[0].0.provider;
    output::line(out, &format!("{name} ({provider})"))?;
    for (key, added_at) in &keys {
        let kind = match key.runtime {
            Runtime::Claude => {
                if accounts::native_dir(&dir, name).ok().flatten().is_some() {
                    "native Claude Code login"
                } else {
                    "stored setup token"
                }
            }
            Runtime::Omp => "omp profile login",
        };
        let status = lifecycle::status(&dir, key, *added_at)?;
        output::line(
            out,
            &format!("  {}: {}", label(key.runtime), status_words(kind, &status)),
        )?;
    }
    let runtime = current_thread_runtime().map_err(AccountError::Runtime)?;
    let selecting = if provider == ANTHROPIC {
        runtime.block_on(accounts::usage_on_host(&host))?
    } else {
        runtime.block_on(omp_accounts::usage_on_host(&host))?
    };
    let projects = selecting.get(name).cloned().unwrap_or_default();
    output::line(
        out,
        &format!("  selected by: {}", super::used_by(&projects)),
    )?;
    let mut any = false;
    let mut daemon = true;
    for (key, _) in &keys {
        let uses = match login_use(dirs, key) {
            Ok(Some(uses)) => uses,
            Ok(None) => {
                daemon = false;
                continue;
            }
            Err(error) => {
                output::line(
                    out,
                    &format!("  fold could not ask the running daemon about its agents ({error})"),
                )?;
                return Ok(());
            }
        };
        for found in uses.iter().filter(|found| !found.is_empty()) {
            any = true;
            let mut parts = Vec::new();
            for (words, agents) in [
                ("running", &found.running),
                ("waiting", &found.waiting),
                ("queued starts", &found.starts),
            ] {
                if !agents.is_empty() {
                    parts.push(format!("{words} {}", agents.join(", ")));
                }
            }
            output::line(
                out,
                &format!(
                    "  {} on the {}: {}",
                    found.project,
                    label(key.runtime),
                    parts.join("; ")
                ),
            )?;
        }
    }
    if !daemon {
        output::line(
            out,
            "  the daemon is not running, so no agent runs on it now",
        )?;
    } else if !any {
        output::line(out, "  no agent runs on it, waits for it or starts on it")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_removal_hint_names_the_step_a_human_takes_and_an_agent_asks_for() {
        let name = AccountName::parse("work-a").unwrap();
        let human = removal_step(&Starter::Human, &name);
        assert!(human.starts_with("drain the login with `fld account drain work-a`"));
        for starter in [Starter::ShortLived, Starter::ReviewLead, Starter::MainAgent] {
            assert_eq!(
                removal_step(&starter, &name),
                format!("ask a human to {human}")
            );
        }
    }

    #[test]
    fn a_status_names_how_fold_holds_the_login_its_check_and_its_state() {
        let at = Timestamp::from_millis(1_700_000_000_000).unwrap();
        assert_eq!(
            status_words("stored setup token", &LoginStatus::default()),
            "stored setup token · Not verified"
        );
        let drained = status_words(
            "native Claude Code login",
            &LoginStatus {
                state: LoginState::Draining,
                state_at: Some(at),
                verified_at: Some(at),
                identity: None,
            },
        );
        assert!(
            drained.starts_with("native Claude Code login · verified "),
            "{drained}"
        );
        assert!(drained.contains(" · draining since "), "{drained}");
    }
}
