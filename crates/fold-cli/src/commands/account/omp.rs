use std::io::{self, Write};
use std::os::fd::AsFd;
use std::path::Path;

use fold_core::Clock;
use fold_core::accounts::AccountName;
use fold_core::config::ANTHROPIC;
use fold_core::profiles::looks_like_credential;
use fold_daemon::SystemClock;
use fold_daemon::services::agents::accounts::omp;
use hyper::Method;
use serde_json::json;

use super::{AccountError, RemoteError, UseArgs, refusal, request_project_with, used_by};
use crate::init::host_paths;
use crate::output;
use crate::serve::{Dirs, current_thread_runtime};

/// Sign omp in to `provider` in a new private profile at the host terminal, then register that login under `name`.
pub(super) fn login(
    dirs: &Dirs,
    provider: &str,
    name: &AccountName,
    terminal: bool,
    out: &mut impl Write,
) -> Result<(), AccountError> {
    if !terminal {
        return Err(AccountError::Login(
            "run `fld account login NAME --provider PROVIDER --runtime omp` in a terminal on the host, without piping input",
        ));
    }
    // Native login prints private URLs, the user's identity and a local path. Keep all
    // interaction on the operator's terminal, not the command's redirected outputs.
    let tty = io::stdin().as_fd().try_clone_to_owned()?;
    let (profile, command) = omp::login_command(&host_paths(dirs)?.accounts_dir(), provider, name)?;
    let result = command
        .into_std()
        .stdout(tty.try_clone()?)
        .stderr(tty)
        .status();
    let Ok(result) = result else {
        release(&profile);
        return Err(AccountError::Login(
            "cannot run `omp login`; check that omp is on the host PATH",
        ));
    };
    if !result.success() {
        release(&profile);
        return Err(AccountError::Login(
            "omp did not complete the sign-in. fold did not add the account.",
        ));
    }
    link(dirs, provider, name, profile, out)
}

/// Signs the omp login `name` of `provider` in again into a fresh profile at the host terminal, then moves the login to it when its identity is the recorded one, or when the person accepts the other one with `accept` or at the terminal. The running agents keep the old login until then.
pub(super) fn relogin(
    dirs: &Dirs,
    provider: &str,
    name: &AccountName,
    accept: bool,
    terminal: bool,
    out: &mut impl Write,
) -> Result<(), AccountError> {
    if !terminal {
        return Err(AccountError::Login(
            "run `fld account login NAME --provider PROVIDER --runtime omp --again` in a terminal on the host, without piping input",
        ));
    }
    let dir = host_paths(dirs)?.accounts_dir();
    let tty = io::stdin().as_fd().try_clone_to_owned()?;
    let (profile, command) = omp::relogin_command(&dir, provider, name)?;
    let result = command
        .into_std()
        .stdout(tty.try_clone()?)
        .stderr(tty)
        .status();
    if !result.is_ok_and(|status| status.success()) {
        release(&profile);
        return Err(AccountError::Login(
            "omp did not complete the new sign-in. fold kept the old login.",
        ));
    }
    let runtime = current_thread_runtime().map_err(AccountError::Runtime)?;
    let relink = |accept| {
        runtime.block_on(omp::relink(
            dir.clone(),
            provider.to_owned(),
            name.clone(),
            profile.clone(),
            accept,
            SystemClock.now(),
        ))
    };
    let linked = match relink(accept) {
        Err(refused) if refused.code() == fold_core::codes::ACCOUNT_IDENTITY_CHANGED => {
            match super::lifecycle::confirm(&format!(
                "{} Use the new sign-in for {name}? Its agents start new sessions [y/N]",
                refused.message()
            )) {
                Ok(true) => relink(true).map_err(AccountError::from),
                Ok(false) => Err(refused.into()),
                Err(unread) => Err(unread),
            }
        }
        other => other.map_err(AccountError::from),
    };
    let check = match linked {
        Ok(check) => check,
        Err(refused) => {
            forget_profile(&profile);
            return Err(refused);
        }
    };
    let effect = if check == fold_core::accounts::IdentityCheck::Same {
        "the same identity"
    } else {
        "another identity, which you accepted"
    };
    output::line(
        out,
        &format!(
            "signed the omp login {name} for {provider} in again with {effect}: each agent on it starts a new session for the same assignment at its next safe boundary. It is Not verified until `fld account verify {name} --provider {provider} --runtime omp`"
        ),
    )?;
    Ok(())
}

/// Deletes the profile of a new sign-in that fold did not take: it holds a credential that no registration names. Only a profile that [`omp::relogin_command`] made for this sign-in comes here.
fn forget_profile(profile: &str) {
    if let Some(home) = std::env::var_os("HOME") {
        let _ = std::fs::remove_dir_all(Path::new(&home).join(".omp/profiles").join(profile));
    }
}

/// The login reserved `~/.omp/profiles/<profile>`; left empty, it would refuse a retry under the same name. A profile that holds any file stays, because it can hold a login.
fn release(profile: &str) {
    if let Some(home) = std::env::var_os("HOME") {
        let _ = std::fs::remove_dir(Path::new(&home).join(".omp/profiles").join(profile));
    }
}

pub(super) fn link(
    dirs: &Dirs,
    provider: &str,
    name: &AccountName,
    profile: String,
    out: &mut impl Write,
) -> Result<(), AccountError> {
    let dir = host_paths(dirs)?.accounts_dir();
    let runtime = current_thread_runtime().map_err(AccountError::Runtime)?;
    runtime.block_on(omp::link(
        dir,
        provider.to_owned(),
        name.clone(),
        profile,
        SystemClock.now(),
    ))?;
    output::line(
        out,
        &format!(
            "linked the omp login {name} for {provider}. To select it for a project, run `fld account use {name} --provider {provider}` there."
        ),
    )?;
    Ok(())
}

/// The omp logins of `provider`. For Anthropic they follow the Claude Code accounts.
pub(super) fn list(dirs: &Dirs, provider: &str, out: &mut impl Write) -> Result<(), AccountError> {
    let host = host_paths(dirs)?;
    let listed = omp::list(&host.accounts_dir())?;
    let runtime = current_thread_runtime().map_err(AccountError::Runtime)?;
    let mut usage = runtime.block_on(omp::usage_on_host(&host))?;
    for project in usage.values_mut().flatten() {
        if looks_like_credential(project) {
            *project = "<redacted>".to_owned();
        }
    }
    if provider != ANTHROPIC {
        output::line(
            out,
            &format!(
                "default omp's own login for {provider}, used by every project that selects no other"
            ),
        )?;
    }
    let dir = host.accounts_dir();
    for account in listed
        .into_iter()
        .filter(|login| login.provider == provider)
    {
        let projects = usage.get(&account.name).map(Vec::as_slice).unwrap_or(&[]);
        output::line(
            out,
            &format!(
                "{} (omp login for {}) linked {} used by {}; {}",
                account.name,
                account.provider,
                output::local_time(account.added_at),
                used_by(projects),
                super::lifecycle::list_words(
                    &dir,
                    fold_core::config::Runtime::Omp,
                    &account.provider,
                    &account.name,
                    account.added_at,
                    "omp profile login",
                ),
            ),
        )?;
    }
    Ok(())
}

/// Select `name`, or `default` for omp's own login, as the project's account of a provider other than Anthropic.
pub(super) fn select(
    args: &UseArgs,
    provider: &str,
    name: &AccountName,
    out: &mut impl Write,
) -> Result<(), AccountError> {
    if looks_like_credential(name.as_str()) {
        return Err(AccountError::Login(
            "choose a login from `fld account list --provider PROVIDER`, or default",
        ));
    }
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
    // Refuse an older daemon rather than letting it read the choice as Anthropic's.
    let Some(providers) = current.body["providers"].as_array() else {
        return Err(AccountError::Login(
            "the daemon did not report the providers' accounts; update the daemon before selecting a login for another provider",
        ));
    };
    let mut body = super::selection_body(provider, name, &current.body);
    // A provider the daemon does not list has no selection yet: its own login.
    if !providers.iter().any(|entry| entry["provider"] == provider) {
        body["expected_account"] = json!(fold_core::accounts::DEFAULT_ACCOUNT);
    }
    let selected = request(Method::PUT, "account", Some(&body))?;
    refusal(&selected)?;
    if selected.body["account"] != name.as_str() {
        return Err(RemoteError::Answer.into());
    }
    output::line(
        out,
        &format!(
            "selected the account {name} for {provider} in this project. A change of login starts a new session for the same assignment between turns. The accounts of other providers are unchanged."
        ),
    )?;
    Ok(())
}
