use std::io::{self, Write};
use std::os::fd::AsFd;
use std::path::Path;

use fold_core::Clock;
use fold_core::accounts::AccountName;
use fold_core::profiles::looks_like_credential;
use fold_daemon::SystemClock;
use fold_daemon::services::agents::accounts::openai;
use hyper::Method;
use serde_json::{Value, json};

use super::{AccountError, RemoteError, UseArgs, refusal, request_project_with, used_by};
use crate::init::host_paths;
use crate::output;
use crate::serve::{Dirs, current_thread_runtime};

pub(super) fn login(
    dirs: &Dirs,
    name: &AccountName,
    terminal: bool,
    out: &mut impl Write,
) -> Result<(), AccountError> {
    if !terminal {
        return Err(AccountError::Login(
            "run `fld account login NAME --provider openai` in a terminal on the host, without piping input",
        ));
    }
    // Native login prints private URLs, the user's identity and a local path. Keep all
    // interaction on the operator's terminal, not the command's redirected outputs.
    let tty = io::stdin().as_fd().try_clone_to_owned()?;
    let (profile, command) = openai::login_command(&host_paths(dirs)?.accounts_dir(), name)?;
    let result = command
        .into_std()
        .stdout(tty.try_clone()?)
        .stderr(tty)
        .status();
    let Ok(result) = result else {
        release(&profile);
        return Err(AccountError::Login(
            "cannot run `omp login openai-codex`; check that omp is on the host PATH",
        ));
    };
    if !result.success() {
        release(&profile);
        return Err(AccountError::Login(
            "omp did not complete OpenAI sign-in. fold did not add the account.",
        ));
    }
    link(dirs, name, Some(profile), out)
}

/// The login reserved `~/.omp/profiles/<profile>`; left empty, it would refuse a retry under the same name. A profile that holds any file stays, because it can hold a login.
fn release(profile: &str) {
    if let Some(home) = std::env::var_os("HOME") {
        let _ = std::fs::remove_dir(Path::new(&home).join(".omp/profiles").join(profile));
    }
}

pub(super) fn link(
    dirs: &Dirs,
    name: &AccountName,
    profile: Option<String>,
    out: &mut impl Write,
) -> Result<(), AccountError> {
    let dir = host_paths(dirs)?.accounts_dir();
    let runtime = current_thread_runtime().map_err(AccountError::Runtime)?;
    runtime.block_on(openai::link(dir, name.clone(), profile, SystemClock.now()))?;
    output::line(
        out,
        &format!(
            "linked OpenAI account {name}. To select it for a project, run `fld account use {name} --provider openai` there."
        ),
    )?;
    Ok(())
}

pub(super) fn list(dirs: &Dirs, out: &mut impl Write) -> Result<(), AccountError> {
    let host = host_paths(dirs)?;
    let listed = openai::list(&host.accounts_dir())?;
    let runtime = current_thread_runtime().map_err(AccountError::Runtime)?;
    let mut usage = runtime.block_on(openai::usage_on_host(&host))?;
    for project in usage.values_mut().flatten() {
        if looks_like_credential(project) {
            *project = "<redacted>".to_owned();
        }
    }
    for account in listed {
        let projects = usage.get(&account.name).map(Vec::as_slice).unwrap_or(&[]);
        output::line(
            out,
            &format!(
                "{} (OpenAI Codex) linked {} used by {}",
                account.name,
                output::local_time(account.added_at),
                used_by(projects),
            ),
        )?;
    }
    Ok(())
}

pub(super) fn remove(
    dirs: &Dirs,
    name: &AccountName,
    out: &mut impl Write,
) -> Result<(), AccountError> {
    let host = host_paths(dirs)?;
    let runtime = current_thread_runtime().map_err(AccountError::Runtime)?;
    runtime.block_on(openai::remove_on_host(&host, name))?;
    output::line(
        out,
        &format!(
            "unlinked OpenAI account {name} from fold. omp kept its login and files. Revoke access in your OpenAI account settings."
        ),
    )?;
    Ok(())
}

pub(super) fn select(
    args: &UseArgs,
    name: &AccountName,
    out: &mut impl Write,
) -> Result<(), AccountError> {
    if name.is_default() || looks_like_credential(name.as_str()) {
        return Err(AccountError::Login(
            "choose a named OpenAI login from `fld account list --provider openai`",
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
    // Refuse an older daemon rather than letting it interpret an OpenAI choice as Claude.
    let expected = match current.body.pointer("/openai_account/account") {
        Some(Value::String(name)) => name.as_str(),
        Some(Value::Null) => "",
        _ => {
            return Err(AccountError::Login(
                "the daemon did not report OpenAI settings; update the daemon before selecting an OpenAI login",
            ));
        }
    };
    let body =
        json!({ "provider": "openai", "account": name.as_str(), "expected_account": expected });
    let selected = request(Method::PUT, "account", Some(&body))?;
    refusal(&selected)?;
    if selected.body["account"] != name.as_str() {
        return Err(RemoteError::Answer.into());
    }
    output::line(
        out,
        &format!(
            "selected OpenAI account {name} for this project. A change of login starts a new session for the same assignment between turns. Claude accounts are unchanged."
        ),
    )?;
    Ok(())
}
