use std::fs::{self, Metadata};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use fold_core::accounts::{
    ACCOUNT_ENV, AccountName, AccountToken, IdentityCheck, OAUTH_TOKEN_ENV, identity_changed,
    identity_check,
};
use fold_core::layout::{AGENT_ENV, AGENT_TAGS_ENV, MAINTAIN_DIR_ENV, START_DIR_ENV};
use fold_core::{FoldError, Timestamp, codes};

use fold_core::config::{ANTHROPIC, Runtime};

use super::lifecycle::{self, LoginKey};
use super::{
    CREDENTIALS_FILE, INDEX_FILE, IndexEntry, accounts_io, check_index, io_error, is_key, lock,
    not_found, random_file, read_index, write_index,
};
use crate::push::write_private_here;

const NATIVE_PREFIX: &str = "native-";

/// A daemon started by this session must not inherit its private Claude folder.
pub const NATIVE_ACCOUNT_ENV: &str = "FOLD_NATIVE_ACCOUNT";

/// A named account's launch material. Native credentials stay entirely with Claude Code.
#[derive(Clone, PartialEq, Eq)]
pub enum Binding {
    Token(AccountToken),
    Native(PathBuf),
}

impl std::fmt::Debug for Binding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Token(_) => "Token(<redacted>)",
            Self::Native(_) => "Native(<redacted>)",
        })
    }
}

impl Binding {
    pub fn native_dir(&self) -> Option<&Path> {
        match self {
            Self::Token(_) => None,
            Self::Native(home) => Some(home),
        }
    }

    /// Apply after the launcher's environment, to this child only. A setup token retains
    /// its existing precedence; a native login must have no other provider source.
    pub fn apply(&self, command: &mut Command, name: &AccountName) {
        match self {
            Self::Token(token) => {
                command
                    .env_remove(NATIVE_ACCOUNT_ENV)
                    .env(OAUTH_TOKEN_ENV, token.expose());
            }
            Self::Native(home) => {
                native_environment(command);
                command
                    .env("CLAUDE_CONFIG_DIR", home)
                    .env(NATIVE_ACCOUNT_ENV, "1");
            }
        }
        command.env(ACCOUNT_ENV, name.as_str());
    }
}

/// Only the host's terminal, desktop login, executable search and fold routing are
/// inherited. In particular neither the host nor the login shell can supply an API
/// key, helper, token FD, cloud profile, proxy, gateway or alternate provider mode.
const HOST_ENV: &[&str] = &[
    "HOME",
    "PATH",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "LC_MESSAGES",
    "TZ",
    "TERM",
    "COLORTERM",
    "TERM_PROGRAM",
    "NO_COLOR",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "DBUS_SESSION_BUS_ADDRESS",
    "BROWSER",
    "XDG_CURRENT_DESKTOP",
    "XDG_RUNTIME_DIR",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "FOLD_SOCKET",
    "FOLD_KEEP_OTHERS",
    "CLAUDE_CODE_DISABLE_ADVISOR_TOOL",
];

fn native_environment(command: &mut Command) {
    // Preserve explicit overrides and removals, not the enclosing session's identity.
    let overrides: Vec<_> = command
        .get_envs()
        .filter_map(|(key, value)| {
            let key = key.to_str()?;
            (HOST_ENV.contains(&key)
                || matches!(
                    key,
                    AGENT_ENV
                        | AGENT_TAGS_ENV
                        | START_DIR_ENV
                        | MAINTAIN_DIR_ENV
                        | "GIT_CEILING_DIRECTORIES"
                        | "CLAUDE_CODE_PROMPT_CACHE_TTL"
                        | "CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL"
                ))
            .then(|| (key.to_owned(), value.map(ToOwned::to_owned)))
        })
        .collect();
    command.env_clear();
    for key in HOST_ENV {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    for (key, value) in overrides {
        if let Some(value) = value {
            command.env(key, value);
        } else {
            command.env_remove(key);
        }
    }
}

/// The opaque registration key, never the path of a login or a provider identifier.
pub fn native_key(dir: &Path) -> Option<&str> {
    let key = dir.file_name()?.to_str()?.strip_prefix(NATIVE_PREFIX)?;
    is_key(key).then_some(key)
}

fn supported(dir: &Path) -> Result<(), FoldError> {
    if !cfg!(target_os = "linux") {
        return Err(FoldError::new(
            codes::ACCOUNTS_IO,
            "separate native Claude logins are supported only on Linux",
        )
        .with_hint("use Claude Code's default login or add a setup token with `fld account add`"));
    }
    // A child can start in a different folder and Claude interprets paths as UTF-8.
    if !dir.is_absolute() || dir.to_str().is_none() {
        return Err(accounts_io(io::ErrorKind::InvalidInput));
    }
    Ok(())
}

fn private_directory(path: &Path) -> Result<Metadata, FoldError> {
    let meta = fs::symlink_metadata(path).map_err(|error| io_error(&error))?;
    if !meta.is_dir()
        || meta.uid() != rustix::process::getuid().as_raw()
        || meta.mode() & 0o777 != 0o700
    {
        return Err(accounts_io(io::ErrorKind::PermissionDenied));
    }
    Ok(meta)
}

/// Never open or parse Claude's login files. A symlink or additional hard link could
/// route two registrations to the same login even inside different private folders.
fn private_file(path: &Path, required: bool) -> Result<(), FoldError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if !required && error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(io_error(&error)),
    };
    if !meta.is_file()
        || meta.uid() != rustix::process::getuid().as_raw()
        || meta.nlink() != 1
        || meta.mode() & 0o777 != 0o600
        || meta.len() == 0
    {
        return Err(accounts_io(io::ErrorKind::PermissionDenied));
    }
    Ok(())
}

fn check_login(home: &Path) -> Result<Metadata, FoldError> {
    let meta = private_directory(home)?;
    private_file(&home.join(CREDENTIALS_FILE), true)?;
    for file in [
        ".claude.json",
        ".config.json",
        "settings.json",
        "settings.local.json",
    ] {
        private_file(&home.join(file), false)?;
    }
    Ok(meta)
}

/// `file` is a validated basename from the account index.
pub(super) fn checked_home(dir: &Path, file: &str) -> Result<PathBuf, FoldError> {
    supported(dir)?;
    private_directory(dir)?;
    private_file(&dir.join(INDEX_FILE), true)?;
    let home = dir.join(file);
    check_login(&home)?;
    Ok(home)
}

/// A one-use reservation next to, not inside, the empty directory Claude receives.
/// Bind the new directory's identity as well as its basename and requested name.
fn reservation(file: &str, meta: &Metadata, name: &AccountName) -> String {
    format!(".pending-{file}-{}-{}-{name}", meta.dev(), meta.ino())
}

/// Reserve a fresh, empty Claude configuration directory. Never hold the index lock
/// across interactive authentication, and never retry in a prior login's directory.
pub fn prepare_native(dir: &Path, name: &AccountName) -> Result<PathBuf, FoldError> {
    name.check_not_reserved()?;
    supported(dir)?;
    let _lock = lock(dir)?;
    check_index(&read_index(dir)?, name, false)?;
    reserve(dir, name)
}

/// [`prepare_native`] for a new sign-in of the native login `name`, which must exist: the sign-in goes into a fresh folder, so the running agents keep the old login until fold has compared the identities.
pub fn prepare_relogin(dir: &Path, name: &AccountName) -> Result<PathBuf, FoldError> {
    name.check_not_reserved()?;
    supported(dir)?;
    let _lock = lock(dir)?;
    native_entry(&read_index(dir)?.accounts, name)?;
    reserve(dir, name)
}

fn native_entry<'a>(
    entries: &'a [IndexEntry],
    name: &AccountName,
) -> Result<&'a IndexEntry, FoldError> {
    match entries.iter().find(|entry| &entry.name == name) {
        Some(entry) if entry.native() => Ok(entry),
        Some(_) => Err(FoldError::new(
            codes::ACCOUNT_EXISTS,
            format!("the account {name} holds a setup token, not a native login"),
        )
        .with_hint(format!(
            "give it a new token with `fld account update {name}`"
        ))
        .with_details([("account", serde_json::json!(name.as_str()))])),
        None => Err(not_found(name)),
    }
}

/// Moves a new sign-in of the native login `name` from the folder `staging` that [`prepare_relogin`] reserved into the account, with `identity` the digest of the identity the sign-in showed. The same identity keeps the login's folder and its sessions: only the credentials file is replaced, by a rename. Another or an unknown identity takes the new folder only when `accept`, so the agents on the login start new sessions; without it nothing changes and the new sign-in is deleted. Either way the account gets a new registration time, so a running agent restarts with the new login at its next safe boundary and the login is Not verified until it is checked. Blocking.
pub fn replace_native(
    dir: &Path,
    name: &AccountName,
    staging: &Path,
    identity: Option<String>,
    accept: bool,
    now: Timestamp,
) -> Result<IdentityCheck, FoldError> {
    supported(dir)?;
    let key = native_key(staging).ok_or_else(|| accounts_io(io::ErrorKind::InvalidInput))?;
    let file = format!("{NATIVE_PREFIX}{key}");
    if staging.as_os_str() != dir.join(&file).as_os_str() {
        return Err(accounts_io(io::ErrorKind::InvalidInput));
    }
    let _lock = lock(dir)?;
    let mut index = read_index(dir)?;
    let login = LoginKey::new(Runtime::Claude, ANTHROPIC, name);
    let check = identity_check(
        lifecycle::identity(dir, &login)?.as_deref(),
        identity.as_deref(),
    );
    let pending = reservation(&file, &check_login(staging)?, name);
    if check != IdentityCheck::Same && !accept {
        let _ = fs::remove_file(dir.join(&pending));
        let _ = fs::remove_dir_all(staging);
        return Err(identity_changed(check, ANTHROPIC, name));
    }
    let entry = index
        .accounts
        .iter_mut()
        .find(|entry| &entry.name == name && entry.native())
        .ok_or_else(|| not_found(name))?;
    let added_at = now.max(
        entry
            .added_at
            .checked_add(std::time::Duration::from_millis(1))
            .ok_or_else(|| accounts_io(io::ErrorKind::InvalidData))?,
    );
    if check == IdentityCheck::Same {
        let home = dir.join(&entry.file);
        check_login(&home)?;
        fs::rename(staging.join(CREDENTIALS_FILE), home.join(CREDENTIALS_FILE))
            .map_err(|error| io_error(&error))?;
        entry.added_at = added_at;
        write_index(dir, &index)?;
        let _ = fs::remove_file(dir.join(&pending));
        let _ = fs::remove_dir_all(staging);
    } else {
        entry.file = file;
        entry.added_at = added_at;
        fs::remove_file(dir.join(&pending)).map_err(|error| io_error(&error))?;
        write_index(dir, &index)?;
    }
    lifecycle::set_identity_locked(dir, &login, identity)?;
    Ok(check)
}

fn reserve(dir: &Path, name: &AccountName) -> Result<PathBuf, FoldError> {
    let file = random_file(NATIVE_PREFIX)?;
    let home = dir.join(&file);
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&home)
        .map_err(|error| io_error(&error))?;
    let pending = reservation(&file, &private_directory(&home)?, name);
    write_private_here(dir, &pending, b"").map_err(|error| io_error(&error))?;
    Ok(home)
}

/// Publish only after Claude's own status check has succeeded. If another change won
/// the name or the commit fails, the login is left intact and no account is replaced.
pub fn register_native(
    dir: &Path,
    name: &AccountName,
    home: &Path,
    identity: Option<String>,
    now: Timestamp,
) -> Result<(), FoldError> {
    name.check_not_reserved()?;
    supported(dir)?;
    let key = native_key(home).ok_or_else(|| accounts_io(io::ErrorKind::InvalidInput))?;
    let file = format!("{NATIVE_PREFIX}{key}");
    if home.as_os_str() != dir.join(&file).as_os_str() {
        return Err(accounts_io(io::ErrorKind::InvalidInput));
    }
    let _lock = lock(dir)?;
    let mut index = read_index(dir)?;
    check_index(&index, name, false)?;
    if index.accounts.iter().any(|entry| entry.file == file) {
        return Err(accounts_io(io::ErrorKind::AlreadyExists));
    }
    let pending = reservation(&file, &check_login(home)?, name);
    fs::remove_file(dir.join(pending)).map_err(|error| io_error(&error))?;
    index.accounts.push(IndexEntry {
        name: name.clone(),
        added_at: now,
        file,
    });
    write_index(dir, &index)?;
    lifecycle::set_identity_locked(
        dir,
        &LoginKey::new(Runtime::Claude, ANTHROPIC, name),
        identity,
    )
}
