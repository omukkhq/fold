use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use fold_core::accounts::{AccountName, AccountStamp, AccountToken, check_token};
use fold_core::config::{ANTHROPIC, Runtime};
use fold_core::{FoldError, HostPaths, ProjectConfig, ProjectPaths, Timestamp, codes};
use fold_store::{Store, projects};
use fold_vcs::atomic::EditLock;
use serde::{Deserialize, Serialize};

use crate::push::{private_folder, read_private, remove_temporary, write_private_here};
use lifecycle::LoginKey;

pub mod check;
pub mod lifecycle;
mod native;
pub mod omp;

pub use native::{
    Binding, NATIVE_ACCOUNT_ENV, native_key, prepare_native, prepare_relogin, register_native,
    replace_native,
};

/// The index holds names, dates and the basenames of token files or native login folders, never credentials. Its rename is the commit point of every change.
const INDEX_FILE: &str = "accounts.json";
/// Each token lives in a file of its own named by this prefix and random hex, so a new token never overwrites the file the index names until the index names the new one.
const TOKEN_PREFIX: &str = "token-";

/// One account as the index holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct IndexEntry {
    name: AccountName,
    added_at: Timestamp,
    file: String,
}

impl IndexEntry {
    fn native(&self) -> bool {
        native_key(Path::new(&self.file)).is_some()
    }

    fn stamp(self) -> AccountStamp {
        AccountStamp {
            name: self.name,
            added_at: self.added_at,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    accounts: Vec<IndexEntry>,
}

/// A named account as fold shows it, without its token or login folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountEntry {
    pub name: AccountName,
    pub added_at: Timestamp,
    pub native: bool,
}

fn accounts_io(kind: io::ErrorKind) -> FoldError {
    FoldError::new(
        codes::ACCOUNTS_IO,
        format!("the host's accounts could not be read or written: {kind}"),
    )
    .with_hint("check the accounts/ folder in fold's data folder: it must belong to this user and be readable only by it")
}

fn io_error(error: &io::Error) -> FoldError {
    accounts_io(error.kind())
}

/// The file in which Claude Code keeps the login of `claude login`, in its own folder.
const CREDENTIALS_FILE: &str = ".credentials.json";

/// Whether Claude Code has its own login on this host, which the account `default` stands for: the file of that login in Claude Code's folder, `CLAUDE_CONFIG_DIR` or `.claude` in the home directory as `var` gives them, or on macOS the keychain item Claude Code keeps it in. A host that runs Claude Code only on account tokens has none. The secret is never read. Blocking.
pub fn claude_login(var: impl Fn(&str) -> Option<OsString>) -> bool {
    credentials_file(var) || keychain_login()
}

/// Whether Claude Code's folder holds the file of its login.
fn credentials_file(var: impl Fn(&str) -> Option<OsString>) -> bool {
    credentials_path(var).is_some_and(|path| path.is_file())
}

/// A named session's inherited `CLAUDE_CONFIG_DIR` never counts as the default login.
fn credentials_path(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let native = var(NATIVE_ACCOUNT_ENV).is_some_and(|value| value == "1");
    let dir = match var("CLAUDE_CONFIG_DIR").filter(|dir| !native && !dir.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => var("HOME")
            .filter(|home| !home.is_empty())
            .map(|home| PathBuf::from(home).join(".claude")),
    };
    dir.map(|dir| dir.join(CREDENTIALS_FILE))
}

/// What tells one login of Claude Code from the next without reading it: the inode and time of change of its credentials file, and on macOS the time of change of the login keychain, which holds Claude Code's login there. A new `claude login` changes it; so can Claude Code's own renewal of its login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginMark {
    file: Option<(u64, std::time::SystemTime)>,
    keychain: Option<std::time::SystemTime>,
}

/// The [`LoginMark`] of Claude Code's own login as `var` gives its folders. Only the files' metadata is read, never the secret. Blocking.
pub fn login_mark(var: impl Fn(&str) -> Option<OsString>) -> LoginMark {
    use std::os::unix::fs::MetadataExt as _;
    let home = var("HOME").filter(|home| !home.is_empty());
    let file = credentials_path(var)
        .and_then(|path| std::fs::metadata(path).ok())
        .and_then(|meta| Some((meta.ino(), meta.modified().ok()?)));
    let keychain = if cfg!(target_os = "macos") {
        home.and_then(|home| {
            std::fs::metadata(PathBuf::from(home).join("Library/Keychains/login.keychain-db")).ok()
        })
        .and_then(|meta| meta.modified().ok())
    } else {
        None
    };
    LoginMark { file, keychain }
}

/// Whether the macOS keychain holds Claude Code's login, asked by the item's name only: `security` without `-w` or `-g` prints no secret, and its output is dropped.
#[cfg(target_os = "macos")]
fn keychain_login() -> bool {
    std::process::Command::new("security")
        .args(["find-generic-password", "-s", "Claude Code-credentials"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(not(target_os = "macos"))]
fn keychain_login() -> bool {
    false
}

/// The index of the accounts in `dir`, whose every change renames a new file into place.
pub fn index_path(dir: &Path) -> std::path::PathBuf {
    dir.join(INDEX_FILE)
}

/// The refusal of `default` while Claude Code has no login of its own on the host (see [`claude_login`]): the account stands for that login only.
pub fn default_not_found() -> FoldError {
    FoldError::new(
        codes::ACCOUNT_NOT_FOUND,
        "this host has no account default: Claude Code has no login of its own here",
    )
    .with_hint("sign in with `claude auth login`, then run `fld account use default`, or choose another account (`fld account list`)")
    .with_details([("account", serde_json::json!(fold_core::accounts::DEFAULT_ACCOUNT))])
}

/// The refusal of an account that has no login of the role's runtime. fold never runs the role on the account's login of the other harness instead. The hint is a step a person takes, which [`fold_core::policy::account_step`] words for whoever was refused.
pub fn runtime_mismatch(runtime: Runtime, provider: &str, name: &AccountName) -> FoldError {
    let (login, hint) = match runtime {
        Runtime::Claude => (
            "Claude Code login",
            format!(
                "add a Claude Code login to {name} (`fld account login {name}` on the host) or select default (Claude Code's own login) in Settings → Accounts"
            ),
        ),
        Runtime::Omp => (
            "omp login",
            format!(
                "add an omp login to {name} (`fld account login {name} --provider {provider} --runtime omp` on the host) or select default (omp's own login) in Settings → Accounts"
            ),
        ),
    };
    FoldError::new(
        codes::ACCOUNT_RUNTIME_MISMATCH,
        format!("the {provider} account {name} has no {login}"),
    )
    .with_hint(hint)
    .with_details([
        ("account", serde_json::json!(name.as_str())),
        ("provider", serde_json::json!(provider)),
        ("runtime", serde_json::json!(runtime.as_str())),
    ])
}

/// The logins that a named account of one provider holds on this host: a Claude Code login or setup token, for Anthropic only, and an omp login. The two host indexes join by name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Parts {
    pub claude: bool,
    pub omp: bool,
}

impl Parts {
    pub fn only(runtime: Runtime) -> Self {
        Self {
            claude: runtime == Runtime::Claude,
            omp: runtime == Runtime::Omp,
        }
    }

    pub fn has(self, runtime: Runtime) -> bool {
        match runtime {
            Runtime::Claude => self.claude,
            Runtime::Omp => self.omp,
        }
    }

    pub fn is_empty(self) -> bool {
        !self.claude && !self.omp
    }

    /// The harnesses of the parts, Claude Code first.
    pub fn runtimes(self) -> Vec<Runtime> {
        Runtime::ALL
            .into_iter()
            .filter(|runtime| self.has(*runtime))
            .collect()
    }
}

/// Whether the account `name` has a Claude Code login or setup token. It reads the Claude Code index alone, so a broken omp index never stops a Claude Code role. Blocking.
pub fn has_claude(dir: &Path, name: &AccountName) -> Result<bool, FoldError> {
    Ok(lookup(dir, name)?.is_some())
}

/// The parts of the account `name` of `provider` on this host. Blocking.
pub fn parts(dir: &Path, provider: &str, name: &AccountName) -> Result<Parts, FoldError> {
    Ok(Parts {
        claude: provider == ANTHROPIC && has_claude(dir, name)?,
        omp: omp::find(dir, provider, name)?.is_some(),
    })
}

/// The omp login of the account `name` of `provider` for an omp role, refused with [`runtime_mismatch`] when the account has only a Claude Code login. Blocking.
pub fn named_omp(
    dir: &Path,
    provider: &str,
    name: &AccountName,
) -> Result<omp::Binding, FoldError> {
    if let Some(found) = omp::find(dir, provider, name)? {
        return Ok(found);
    }
    if parts(dir, provider, name)?.claude {
        return Err(runtime_mismatch(Runtime::Omp, provider, name));
    }
    omp::binding(dir, provider, name)
}

/// The refusal for a name that the host has no account of.
pub fn not_found(name: &AccountName) -> FoldError {
    FoldError::new(
        codes::ACCOUNT_NOT_FOUND,
        format!("this host has no account {name}"),
    )
    .with_hint(format!(
        "run `fld account list`, or sign in on Linux with `fld account login {name}`; for a setup token, use `fld account add {name}` with the token on stdin"
    ))
    .with_details([("account", serde_json::json!(name.as_str()))])
}

fn read_index(dir: &Path) -> Result<Index, FoldError> {
    let index: Index =
        match read_private(&dir.join(INDEX_FILE)).map_err(|error| io_error(&error))? {
            None => return Ok(Index::default()),
            Some(bytes) => serde_json::from_slice(&bytes)
                .map_err(|_| accounts_io(io::ErrorKind::InvalidData))?,
        };
    let mut names = BTreeSet::new();
    let mut files = BTreeSet::new();
    for entry in &index.accounts {
        if entry.name.is_default()
            || !names.insert(&entry.name)
            || !files.insert(&entry.file)
            || !(is_token_file(&entry.file) || (!entry.file.contains('/') && entry.native()))
        {
            return Err(accounts_io(io::ErrorKind::InvalidData));
        }
    }
    Ok(index)
}

fn lookup(dir: &Path, name: &AccountName) -> Result<Option<IndexEntry>, FoldError> {
    Ok(read_index(dir)?
        .accounts
        .into_iter()
        .find(|entry| &entry.name == name))
}

/// Whether `name` is a token file's name as [`random_file`] makes it: the prefix and 32 hex digits, so an index never makes fold read or remove a file outside the folder.
fn is_token_file(name: &str) -> bool {
    name.strip_prefix(TOKEN_PREFIX).is_some_and(is_key)
}

fn is_key(hex: &str) -> bool {
    hex.len() == 32
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The bytes of the token file at `path`, `None` when it is gone. A file that the group or others can read is refused, because its token may have leaked already.
fn read_token_file(path: &Path, name: &AccountName) -> Result<Option<Vec<u8>>, FoldError> {
    use std::io::Read as _;
    use std::os::unix::fs::PermissionsExt as _;

    use rustix::fs::{Mode, OFlags};
    let opened = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    );
    let mut file = match opened {
        Ok(fd) => std::fs::File::from(fd),
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(io_error(&error.into())),
    };
    let meta = file.metadata().map_err(|error| io_error(&error))?;
    if !meta.is_file() {
        return Err(accounts_io(io::ErrorKind::InvalidData));
    }
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(FoldError::new(
            codes::ACCOUNTS_IO,
            format!("the token file of the account {name} can be read by other users of this host"),
        )
        .with_hint(format!(
            "the token may have leaked: run `claude setup-token` for a new one, then `fld account update {name}` with it on stdin, which writes a file only you can read"
        ))
        .with_details([("account", serde_json::json!(name.as_str()))]));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|error| io_error(&error))?;
    Ok(Some(bytes))
}

fn write_index(dir: &Path, index: &Index) -> Result<(), FoldError> {
    let mut bytes =
        serde_json::to_vec_pretty(index).map_err(|_| accounts_io(io::ErrorKind::InvalidData))?;
    bytes.push(b'\n');
    write_private_here(dir, INDEX_FILE, &bytes).map_err(|error| io_error(&error))
}

/// Takes the lock that serialises every change of the accounts, the CLI's and the daemon's, after making the folder private. Only the accounts folder is narrowed: its parent is fold's data folder, which the registry's open already narrows and a person may keep behind a link.
fn lock(dir: &Path) -> Result<EditLock, FoldError> {
    private_folder(dir).map_err(|error| io_error(&error))?;
    EditLock::acquire(&dir.join(INDEX_FILE)).map_err(|error| io_error(&error))
}

fn random_file(prefix: &str) -> Result<String, FoldError> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| {
        FoldError::new(
            codes::INTERNAL_ERROR,
            "the system could not give random bytes",
        )
    })?;
    Ok(format!("{prefix}{:032x}", u128::from_be_bytes(bytes)))
}

fn remove_file(path: &Path) -> Result<(), FoldError> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(io_error(&error)),
        _ => Ok(()),
    }
}

/// Removes, under the lock, the temporary files of writes that stopped before their rename and each token file the index does not name: what a stop between the writes of a change left, which can hold a token.
fn remove_leftovers_locked(dir: &Path, index: &Index) -> Result<(), FoldError> {
    remove_temporary(dir).map_err(|error| io_error(&error))?;
    let named: BTreeSet<&str> = index
        .accounts
        .iter()
        .map(|entry| entry.file.as_str())
        .collect();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(io_error(&error)),
    };
    for entry in entries {
        let entry = entry.map_err(|error| io_error(&error))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(TOKEN_PREFIX) && !named.contains(name.as_ref()) {
            remove_file(&entry.path())?;
        }
    }
    Ok(())
}

/// All registrations, including broken native logins the host operator can unlink.
pub fn list(dir: &Path) -> Result<Vec<AccountEntry>, FoldError> {
    listed(dir, false)
}

/// Choices to offer a project. A broken native login must not hide working alternatives.
pub fn available(dir: &Path) -> Result<Vec<AccountEntry>, FoldError> {
    listed(dir, true)
}

fn listed(dir: &Path, available_only: bool) -> Result<Vec<AccountEntry>, FoldError> {
    let mut accounts: Vec<AccountEntry> = read_index(dir)?
        .accounts
        .into_iter()
        .filter(|entry| {
            !available_only || !entry.native() || native::checked_home(dir, &entry.file).is_ok()
        })
        .map(|entry| AccountEntry {
            native: entry.native(),
            name: entry.name,
            added_at: entry.added_at,
        })
        .collect();
    accounts.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(accounts)
}

/// The stamp of the account `name`, `None` when the host has none of that name. Blocking.
pub fn stamp(dir: &Path, name: &AccountName) -> Result<Option<AccountStamp>, FoldError> {
    let Some(entry) = lookup(dir, name)? else {
        return Ok(None);
    };
    if entry.native() {
        native::checked_home(dir, &entry.file)?;
    }
    Ok(Some(entry.stamp()))
}

/// Looks up a native folder for transcript resolution, without opening a setup token.
pub fn native_dir(dir: &Path, name: &AccountName) -> Result<Option<PathBuf>, FoldError> {
    lookup(dir, name)?
        .filter(IndexEntry::native)
        .map(|entry| native::checked_home(dir, &entry.file))
        .transpose()
}

/// Resolve the stamp and launch material from the same index snapshot. A concurrent token
/// replacement may remove the token between reads, so look up the account once more then.
pub fn binding(
    dir: &Path,
    name: &AccountName,
) -> Result<Option<(AccountStamp, Binding)>, FoldError> {
    let mut retry = true;
    loop {
        let Some(entry) = lookup(dir, name)? else {
            return Ok(None);
        };
        let binding = if entry.native() {
            Binding::Native(native::checked_home(dir, &entry.file)?)
        } else {
            let Some(bytes) = read_token_file(&dir.join(&entry.file), name)? else {
                if retry {
                    retry = false;
                    continue;
                }
                return Err(accounts_io(io::ErrorKind::NotFound));
            };
            let text =
                std::str::from_utf8(&bytes).map_err(|_| accounts_io(io::ErrorKind::InvalidData))?;
            Binding::Token(check_token(text).map_err(|_| accounts_io(io::ErrorKind::InvalidData))?)
        };
        return Ok(Some((entry.stamp(), binding)));
    }
}

/// Read a setup token, never the contents of a native credential file.
pub fn token(
    dir: &Path,
    name: &AccountName,
) -> Result<Option<(AccountStamp, AccountToken)>, FoldError> {
    match binding(dir, name)? {
        Some((stamp, Binding::Token(token))) => Ok(Some((stamp, token))),
        Some((_, Binding::Native(_))) | None => Ok(None),
    }
}

/// The refusal of an add of a name the host has already.
fn exists(name: &AccountName) -> FoldError {
    FoldError::new(
        codes::ACCOUNT_EXISTS,
        format!("the account {name} has a Claude Code token already"),
    )
    .with_hint(format!(
        "to give it a new token, run `fld account update {name}` with the token on stdin; for a login instead, remove that part first with `fld account remove {name} --runtime claude`; to keep both, add the new one under another name"
    ))
    .with_details([("account", serde_json::json!(name.as_str()))])
}

/// Adds the account `name` with `token`, refused for a name the host has already ([`codes::ACCOUNT_EXISTS`]) and for `default`. See [`put`] for the order of the writes. Blocking.
pub fn add(
    dir: &Path,
    name: &AccountName,
    token: &AccountToken,
    now: Timestamp,
) -> Result<(), FoldError> {
    name.check_not_reserved()?;
    put(dir, name, token, now, false)
}

/// Replaces a setup token. The new stamp must follow the old one even when the clock hasn't advanced. See [`put`]. Blocking.
pub fn update(
    dir: &Path,
    name: &AccountName,
    token: &AccountToken,
    now: Timestamp,
) -> Result<(), FoldError> {
    name.check_not_reserved()?;
    put(dir, name, token, now, true)
}

/// Refuses a change of `name` that [`add`] (`replace` false) or [`update`] (`replace` true) would refuse for the accounts in `dir` now, without a write, so a check of the new token runs only for a change that can happen. Blocking.
pub fn check_change(dir: &Path, name: &AccountName, replace: bool) -> Result<(), FoldError> {
    name.check_not_reserved()?;
    check_index(&read_index(dir)?, name, replace)
}

fn check_index(index: &Index, name: &AccountName, replace: bool) -> Result<(), FoldError> {
    match index.accounts.iter().find(|found| &found.name == name) {
        Some(found) if found.native() => Err(FoldError::new(
            codes::ACCOUNT_EXISTS,
            format!("the account {name} has a Claude Code login already"),
        )
        .with_hint(format!(
            "remove that login first with `fld account remove {name} --runtime claude`, or choose a new account name; a token cannot replace a native login"
        ))
        .with_details([("account", serde_json::json!(name.as_str()))])),
        Some(_) if !replace => Err(exists(name)),
        None if replace => Err(not_found(name)),
        _ => Ok(()),
    }
}

/// Writes the token into a new file first; the index's rename then makes the change, and only after it the old token file goes. A stop before the rename keeps the accounts as they were and leaves a token file that the next change removes; a stop after it leaves the old token file, which the next change removes too. `replace` says whether the account must exist or must not.
fn put(
    dir: &Path,
    name: &AccountName,
    token: &AccountToken,
    now: Timestamp,
    replace: bool,
) -> Result<(), FoldError> {
    let _lock = lock(dir)?;
    let mut index = read_index(dir)?;
    check_index(&index, name, replace)?;
    remove_leftovers_locked(dir, &index)?;
    let previous = index.accounts.iter_mut().find(|found| &found.name == name);
    // Workers compare stamps to detect a replacement, including while the daemon was offline.
    let added_at = match &previous {
        Some(entry) => now.max(
            entry
                .added_at
                .checked_add(std::time::Duration::from_millis(1))
                .ok_or_else(|| accounts_io(io::ErrorKind::InvalidData))?,
        ),
        None => now,
    };
    let file = random_file(TOKEN_PREFIX)?;
    write_private_here(dir, &file, token.expose().as_bytes()).map_err(|error| io_error(&error))?;
    #[cfg(feature = "failpoints")]
    fail::fail_point!("accounts_after_token_file", |_| Err(accounts_io(
        io::ErrorKind::Interrupted
    )));
    let entry = IndexEntry {
        name: name.clone(),
        added_at,
        file,
    };
    let old = match previous {
        Some(found) => Some(std::mem::replace(found, entry)),
        None => {
            index.accounts.push(entry);
            None
        }
    };
    if let Err(error) = write_index(dir, &index) {
        if let Ok(current) = read_index(dir) {
            let _ = remove_leftovers_locked(dir, &current);
        }
        return Err(error);
    }
    #[cfg(feature = "failpoints")]
    fail::fail_point!("accounts_after_index", |_| Err(accounts_io(
        io::ErrorKind::Interrupted
    )));
    if let Some(old) = old {
        remove_file(&dir.join(old.file))?;
    }
    Ok(())
}

/// Unlinks the account's Claude Code part and returns its native folder, if any. Only fold-owned setup tokens are deleted, after the index commit. Claude owns its own login files.
pub fn remove(dir: &Path, name: &AccountName) -> Result<Option<PathBuf>, FoldError> {
    name.check_not_reserved()?;
    let _lock = lock(dir)?;
    remove_locked(dir, name)
}

fn remove_locked(dir: &Path, name: &AccountName) -> Result<Option<PathBuf>, FoldError> {
    let mut index = read_index(dir)?;
    let Some(at) = index.accounts.iter().position(|entry| &entry.name == name) else {
        return Err(not_found(name));
    };
    let gone = index.accounts.remove(at);
    write_index(dir, &index)?;
    #[cfg(feature = "failpoints")]
    fail::fail_point!("accounts_after_index", |_| Err(accounts_io(
        io::ErrorKind::Interrupted
    )));
    if gone.native() {
        return Ok(Some(dir.join(gone.file)));
    }
    remove_file(&dir.join(gone.file))?;
    Ok(None)
}

/// The slugs of the registered projects whose `.fold/config.toml` names each account, `default` for a config that names none, read without a running daemon. A project whose config cannot be read is left out; a host without a registry has no project.
pub async fn usage_on_host(
    host: &HostPaths,
) -> Result<BTreeMap<AccountName, Vec<String>>, FoldError> {
    usage_by(
        host,
        |config| Some(config.account.unwrap_or_else(AccountName::default_account)),
        false,
    )
    .await
}

async fn usage_by(
    host: &HostPaths,
    selected: impl Fn(ProjectConfig) -> Option<AccountName> + Send + 'static,
    require_readable: bool,
) -> Result<BTreeMap<AccountName, Vec<String>>, FoldError> {
    if !tokio::fs::try_exists(host.registry_db())
        .await
        .map_err(|error| io_error(&error))?
    {
        return Ok(BTreeMap::new());
    }
    let registry = Store::open_registry(&host.registry_db())
        .await
        .map_err(|error| {
            FoldError::new(
                codes::INTERNAL_ERROR,
                format!("cannot open the host registry: {}", error.log_code()),
            )
        })?;
    let rows = projects::list_projects(registry.read()).await;
    let _ = registry.close().await;
    let rows = rows.map_err(|error| {
        FoldError::new(
            codes::INTERNAL_ERROR,
            format!("cannot read the host registry: {}", error.log_code()),
        )
    })?;
    tokio::task::spawn_blocking(move || {
        let mut usage: BTreeMap<AccountName, Vec<String>> = BTreeMap::new();
        for row in rows {
            let path = ProjectPaths::new(&row.root).config();
            let config = match std::fs::read_to_string(&path) {
                Ok(text) => ProjectConfig::from_toml(&text).ok(),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    Some(ProjectConfig::default())
                }
                Err(_) => None,
            };
            if require_readable && config.is_none() {
                return Err(FoldError::new(
                    codes::ACCOUNTS_IO,
                    "cannot rule out account use by a project with an unreadable configuration",
                )
                .with_hint(
                    "repair the registered project's configuration before removing a login",
                ));
            }
            if let Some(name) = config.and_then(&selected) {
                usage.entry(name).or_default().push(row.slug);
            }
        }
        Ok(usage)
    })
    .await
    .map_err(|_| FoldError::new(codes::INTERNAL_ERROR, "the read of the projects stopped"))?
}

/// What [`remove_on_host`] removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removed {
    /// The Claude Code part, `Some(true)` for a native login whose files stay with Claude Code.
    pub claude: Option<bool>,
    pub omp: bool,
}

/// `fld account remove`: the parts of the account `name` of `provider` that `runtime` names, every part without one. Removing every part is refused while a registered project selects the account for `provider`, since its workers could not start; removing one part is refused only while such a project has a role on `provider` that runs on that part's harness. Refused for `default`.
pub async fn remove_on_host(
    host: &HostPaths,
    provider: &str,
    name: &AccountName,
    runtime: Option<Runtime>,
) -> Result<Removed, FoldError> {
    name.check_not_reserved()?;
    omp::check_provider(provider)?;
    if provider != ANTHROPIC && runtime == Some(Runtime::Claude) {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            format!("an account of {provider} has no Claude Code login: Claude Code reaches Anthropic only"),
        )
        .with_hint(format!("run `fld account remove {name} --provider {provider}`")));
    }
    let (guard, found) = {
        let (dir, provider, name) = (host.accounts_dir(), provider.to_owned(), name.clone());
        on_host(move || {
            let guard = lock(&dir)?;
            let found = parts(&dir, &provider, &name)?;
            Ok((guard, found))
        })
        .await?
    };
    let targets = match runtime {
        None => found,
        Some(runtime) if found.has(runtime) => Parts::only(runtime),
        Some(runtime) => return Err(missing_part(runtime, provider, name)),
    };
    if targets.is_empty() {
        return Err(if provider == ANTHROPIC {
            not_found(name)
        } else {
            omp::missing(provider, name)
        });
    }
    let whole = targets == found;
    let needed = (!whole).then(|| targets.runtimes());
    let selecting = {
        let (provider, name) = (provider.to_owned(), name.clone());
        usage_by(
            host,
            move |config| {
                config
                    .account_for(&provider)
                    .filter(|selected| **selected == name)
                    .filter(|_| {
                        needed.as_ref().is_none_or(|needed| {
                            config
                                .provider_runtimes(&provider)
                                .iter()
                                .any(|runtime| needed.contains(runtime))
                        })
                    })
                    .cloned()
            },
            true,
        )
        .await?
    };
    if let Some(projects) = selecting.get(name) {
        let hint = if whole {
            format!(
                "choose another account for {provider} in that project's Settings, or run `fld account use NAME --provider {provider}` in its folder, then remove it"
            )
        } else {
            format!(
                "choose another account for {provider} in that project's Settings, or move its roles on {provider} to the other harness, then remove this login"
            )
        };
        return Err(FoldError::new(
            codes::ACCOUNT_IN_USE,
            format!(
                "the account {name} is the {provider} account of the project {}",
                projects.join(", ")
            ),
        )
        .with_hint(hint)
        .with_details([("projects", serde_json::json!(projects))]));
    }
    let (dir, provider, name) = (host.accounts_dir(), provider.to_owned(), name.clone());
    on_host(move || {
        let _lock = guard;
        // The omp part goes first: its settings folder is the step that can fail, and a failure then leaves both logins for another try.
        if targets.omp {
            omp::remove_locked(&dir, &provider, &name)?;
            lifecycle::forget_locked(&dir, &LoginKey::new(Runtime::Omp, &provider, &name))?;
        }
        let claude = if targets.claude {
            let native = remove_locked(&dir, &name)?.is_some();
            lifecycle::forget_locked(&dir, &LoginKey::new(Runtime::Claude, ANTHROPIC, &name))?;
            Some(native)
        } else {
            None
        };
        Ok(Removed {
            claude,
            omp: targets.omp,
        })
    })
    .await
}

fn missing_part(runtime: Runtime, provider: &str, name: &AccountName) -> FoldError {
    let login = match runtime {
        Runtime::Claude => "Claude Code login",
        Runtime::Omp => "omp login",
    };
    FoldError::new(
        codes::ACCOUNT_NOT_FOUND,
        format!("the {provider} account {name} has no {login} on this host"),
    )
    .with_hint(format!("run `fld account list --provider {provider}`"))
    .with_details([("account", serde_json::json!(name.as_str()))])
}

async fn on_host<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T, FoldError> + Send + 'static,
) -> Result<T, FoldError> {
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|_| FoldError::new(codes::INTERNAL_ERROR, "the removal stopped"))?
}

/// Removes what a stopped change left in `dir`, for the daemon's start. A host without accounts has no folder, and none is made. Blocking.
pub fn remove_leftovers(dir: &Path) -> Result<(), FoldError> {
    if !dir.is_dir() {
        return Ok(());
    }
    let _lock = lock(dir)?;
    let index = read_index(dir)?;
    remove_leftovers_locked(dir, &index)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    #[cfg(target_os = "linux")]
    use fold_core::accounts::IdentityCheck;

    const TOKEN_A: &str = "sk-ant-oat01-aaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const TOKEN_B: &str = "sk-ant-oat01-bbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn name(text: &str) -> AccountName {
        AccountName::parse(text).unwrap()
    }

    fn at(millis: i64) -> Timestamp {
        Timestamp::from_millis(millis).unwrap()
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn tokens_live_in_private_files_and_the_index_holds_none() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let dir = temp.path().join("accounts");
        assert_eq!(list(&dir).unwrap(), Vec::new());
        let given = check_token(TOKEN_A).unwrap();
        add(&dir, &name("work-a"), &given, at(10)).unwrap();
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(temp.path()), 0o755, "the data folder keeps its mode");
        let index = std::fs::read_to_string(dir.join(INDEX_FILE)).unwrap();
        assert!(!index.contains(TOKEN_A));
        for file in files(&dir) {
            assert_eq!(mode(&dir.join(&file)), 0o600, "{file}");
        }
        let (stamp, read) = token(&dir, &name("work-a")).unwrap().unwrap();
        assert!(read.expose() == TOKEN_A);
        assert_eq!(stamp.added_at, at(10));
        assert_eq!(super::stamp(&dir, &name("work-a")).unwrap(), Some(stamp));
        assert_eq!(token(&dir, &name("other")).unwrap(), None);
        assert_eq!(
            list(&dir).unwrap(),
            vec![AccountEntry {
                name: name("work-a"),
                added_at: at(10),
                native: false,
            }]
        );
    }

    #[test]
    fn an_update_replaces_a_token_an_add_never_does_and_a_remove_leaves_no_file() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("accounts");
        add(&dir, &name("work-b"), &check_token(TOKEN_A).unwrap(), at(1)).unwrap();
        add(&dir, &name("work-a"), &check_token(TOKEN_A).unwrap(), at(2)).unwrap();
        let twice = add(&dir, &name("work-b"), &check_token(TOKEN_B).unwrap(), at(3)).unwrap_err();
        assert_eq!(twice.code(), codes::ACCOUNT_EXISTS);
        assert!(twice.hint().unwrap().contains("fld account update work-b"));
        let unknown =
            update(&dir, &name("work-c"), &check_token(TOKEN_B).unwrap(), at(3)).unwrap_err();
        assert_eq!(unknown.code(), codes::ACCOUNT_NOT_FOUND);
        assert_eq!(
            check_change(&dir, &name("work-b"), false)
                .unwrap_err()
                .code(),
            codes::ACCOUNT_EXISTS
        );
        assert_eq!(
            check_change(&dir, &name("work-c"), true)
                .unwrap_err()
                .code(),
            codes::ACCOUNT_NOT_FOUND
        );
        assert_eq!(
            check_change(&dir, &AccountName::default_account(), false)
                .unwrap_err()
                .code(),
            codes::ACCOUNT_RESERVED
        );
        check_change(&dir, &name("work-b"), true).unwrap();
        check_change(&dir, &name("work-c"), false).unwrap();
        update(&dir, &name("work-b"), &check_token(TOKEN_B).unwrap(), at(3)).unwrap();
        for refused in [
            add(
                &dir,
                &AccountName::default_account(),
                &check_token(TOKEN_B).unwrap(),
                at(4),
            ),
            update(
                &dir,
                &AccountName::default_account(),
                &check_token(TOKEN_B).unwrap(),
                at(4),
            ),
            remove(&dir, &AccountName::default_account()).map(drop),
        ] {
            assert_eq!(refused.unwrap_err().code(), codes::ACCOUNT_RESERVED);
        }
        let (stamp, read) = token(&dir, &name("work-b")).unwrap().unwrap();
        assert!(read.expose() == TOKEN_B);
        assert_eq!(stamp.added_at, at(3));
        let names: Vec<String> = list(&dir)
            .unwrap()
            .iter()
            .map(|a| a.name.to_string())
            .collect();
        assert_eq!(names, ["work-a", "work-b"]);
        let tokens = files(&dir)
            .iter()
            .filter(|f| f.starts_with(TOKEN_PREFIX))
            .count();
        assert_eq!(tokens, 2, "the replaced token's file is gone");
        remove(&dir, &name("work-b")).unwrap();
        remove(&dir, &name("work-a")).unwrap();
        assert_eq!(
            files(&dir),
            [INDEX_FILE.to_owned(), format!("{INDEX_FILE}.lock")]
        );
        let missing = remove(&dir, &name("work-a")).unwrap_err();
        assert_eq!(missing.code(), codes::ACCOUNT_NOT_FOUND);
        assert!(missing.hint().unwrap().contains("fld account list"));
    }

    #[test]
    fn a_replacement_is_newer_even_if_the_clock_stalls_or_moves_back() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("accounts");
        let account = name("work");
        add(&dir, &account, &check_token(TOKEN_A).unwrap(), at(10)).unwrap();
        update(&dir, &account, &check_token(TOKEN_B).unwrap(), at(10)).unwrap();
        let second = stamp(&dir, &account).unwrap().unwrap();
        assert!(second.added_at > at(10));
        update(&dir, &account, &check_token(TOKEN_A).unwrap(), at(9)).unwrap();
        let (third, active) = token(&dir, &account).unwrap().unwrap();
        assert!(third.added_at > second.added_at);
        assert!(active.expose() == TOKEN_A);
    }

    #[test]
    fn a_token_file_the_index_does_not_name_goes_at_the_next_change_or_start() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("accounts");
        add(&dir, &name("work-a"), &check_token(TOKEN_A).unwrap(), at(1)).unwrap();
        std::fs::write(dir.join("token-0123"), TOKEN_B).unwrap();
        std::fs::write(dir.join(".token-9.1.2.tmp"), TOKEN_B).unwrap();
        remove_leftovers(&dir).unwrap();
        assert!(!dir.join("token-0123").exists());
        assert!(!dir.join(".token-9.1.2.tmp").exists());
        assert!(token(&dir, &name("work-a")).unwrap().is_some());
        remove_leftovers(&temp.path().join("none")).unwrap();
        assert!(!temp.path().join("none").exists());
    }

    #[test]
    fn a_broken_index_is_an_error_that_names_no_token() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("accounts");
        add(&dir, &name("work-a"), &check_token(TOKEN_A).unwrap(), at(1)).unwrap();
        std::fs::write(dir.join(INDEX_FILE), "{").unwrap();
        let error = list(&dir).unwrap_err();
        assert_eq!(error.code(), codes::ACCOUNTS_IO);
        assert!(error.hint().unwrap().contains("accounts/"));
        assert!(!format!("{error:?}").contains(TOKEN_A));
    }

    #[test]
    fn claude_codes_login_is_the_file_in_its_folder() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::create_dir_all(&config).unwrap();
        let env = |pairs: Vec<(&'static str, PathBuf)>| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| OsString::from(value))
            }
        };
        assert!(!credentials_file(env(vec![("HOME", home.clone())])));
        std::fs::write(home.join(".claude").join(CREDENTIALS_FILE), "{}").unwrap();
        assert!(credentials_file(env(vec![("HOME", home.clone())])));
        assert!(
            !credentials_file(env(vec![
                ("HOME", home.clone()),
                ("CLAUDE_CONFIG_DIR", config.clone())
            ])),
            "CLAUDE_CONFIG_DIR names the folder Claude Code reads"
        );
        let before = login_mark(env(vec![("CLAUDE_CONFIG_DIR", config.clone())]));
        assert_eq!(before.file, None);
        std::fs::write(config.join(CREDENTIALS_FILE), "{}").unwrap();
        assert!(credentials_file(env(vec![(
            "CLAUDE_CONFIG_DIR",
            config.clone()
        )])));
        assert!(!credentials_file(env(Vec::new())));
        let written = login_mark(env(vec![("CLAUDE_CONFIG_DIR", config.clone())]));
        assert!(written.file.is_some());
        assert_ne!(written, before);
        let fresh = config.join("fresh.json");
        std::fs::write(&fresh, "{\"new\": true}").unwrap();
        std::fs::rename(&fresh, config.join(CREDENTIALS_FILE)).unwrap();
        assert_ne!(
            login_mark(env(vec![("CLAUDE_CONFIG_DIR", config.clone())])),
            written,
            "a new login renamed into place is another mark"
        );
    }

    #[test]
    fn a_token_file_others_can_read_is_refused_and_the_index_rejects_traversal() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("accounts");
        add(&dir, &name("work-a"), &check_token(TOKEN_A).unwrap(), at(1)).unwrap();
        let file = files(&dir)
            .into_iter()
            .find(|file| file.starts_with(TOKEN_PREFIX))
            .unwrap();
        std::fs::set_permissions(dir.join(&file), std::fs::Permissions::from_mode(0o640)).unwrap();
        let refused = token(&dir, &name("work-a")).unwrap_err();
        assert_eq!(refused.code(), codes::ACCOUNTS_IO);
        assert!(
            refused
                .hint()
                .unwrap()
                .contains("fld account update work-a")
        );
        assert!(!format!("{refused:?}").contains(TOKEN_A));
        update(&dir, &name("work-a"), &check_token(TOKEN_B).unwrap(), at(2)).unwrap();
        assert!(token(&dir, &name("work-a")).unwrap().unwrap().1.expose() == TOKEN_B);

        let index = std::fs::read_to_string(dir.join(INDEX_FILE)).unwrap();
        let named = index
            .split('"')
            .find(|part| part.starts_with(TOKEN_PREFIX))
            .unwrap()
            .to_owned();
        std::fs::write(dir.join(INDEX_FILE), index.replace(&named, "../outside")).unwrap();
        assert_eq!(list(&dir).unwrap_err().code(), codes::ACCOUNTS_IO);
        assert!(!is_token_file("token-0123"));
        assert!(!is_token_file(&format!("{TOKEN_PREFIX}{}", "A".repeat(32))));
        assert!(is_token_file(&random_file(TOKEN_PREFIX).unwrap()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn registration_binds_one_new_folder_to_one_name_and_unlinks_without_revoking() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("accounts");
        let account = name("work-a");
        let other = name("work-b");
        let home = prepare_native(&dir, &account).unwrap();
        let key = native_key(&home).unwrap();
        assert_eq!(key.len(), 32);
        assert!(native_key(Path::new("native-0123456789abcdef0123456789abcdeA")).is_none());
        assert_eq!(mode(&home), 0o700);
        assert!(files(&home).is_empty());
        assert!(list(&dir).unwrap().is_empty());
        assert!(register_native(&dir, &account, &home, None, at(1)).is_err());

        write_private_here(&home, CREDENTIALS_FILE, TOKEN_A.as_bytes()).unwrap();
        assert!(register_native(&dir, &other, &home, None, at(1)).is_err());
        let rival = prepare_native(&dir, &account).unwrap();
        write_private_here(&rival, CREDENTIALS_FILE, TOKEN_B.as_bytes()).unwrap();
        register_native(&dir, &account, &home, None, at(2)).unwrap();
        assert_eq!(
            register_native(&dir, &account, &rival, None, at(3))
                .unwrap_err()
                .code(),
            codes::ACCOUNT_EXISTS
        );
        assert!(prepare_native(&dir, &account).is_err());
        assert!(check_change(&dir, &account, true).is_err());
        assert!(update(&dir, &account, &check_token(TOKEN_B).unwrap(), at(3)).is_err());
        let index = std::fs::read_to_string(index_path(&dir)).unwrap();
        assert!(!index.contains(TOKEN_A));
        assert!(!index.contains(TOKEN_B));
        assert!(!index.contains(home.to_str().unwrap()));
        let (stamp, selected) = binding(&dir, &account).unwrap().unwrap();
        assert_eq!(stamp.added_at, at(2));
        assert_eq!(selected.native_dir(), Some(home.as_path()));
        assert!(token(&dir, &account).unwrap().is_none());
        assert_eq!(remove(&dir, &account).unwrap().as_ref(), Some(&home));
        assert!(binding(&dir, &account).unwrap().is_none());
        assert!(register_native(&dir, &account, &home, None, at(4)).is_err());
        remove_leftovers(&dir).unwrap();
        assert_eq!(
            std::fs::read(home.join(CREDENTIALS_FILE)).unwrap(),
            TOKEN_A.as_bytes()
        );
        assert_eq!(
            std::fs::read(rival.join(CREDENTIALS_FILE)).unwrap(),
            TOKEN_B.as_bytes()
        );
        let replacement = prepare_native(&dir, &account).unwrap();
        assert_ne!(native_key(&replacement), Some(key));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_new_sign_in_with_another_identity_never_silently_takes_over_the_login() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("accounts");
        let account = name("studio");
        let key = LoginKey::new(Runtime::Claude, ANTHROPIC, &account);
        let (ana, bo) = ("a".repeat(64), "b".repeat(64));
        let home = prepare_native(&dir, &account).unwrap();
        write_private_here(&home, CREDENTIALS_FILE, b"first").unwrap();
        register_native(&dir, &account, &home, Some(ana.clone()), at(1)).unwrap();
        lifecycle::mark_verified(&dir, &key, at(1), at(2), None).unwrap();
        assert!(
            prepare_relogin(&dir, &name("other")).is_err(),
            "only an existing login"
        );

        let staging = prepare_relogin(&dir, &account).unwrap();
        assert_ne!(staging, home);
        write_private_here(&staging, CREDENTIALS_FILE, b"second").unwrap();
        let refused =
            replace_native(&dir, &account, &staging, Some(bo.clone()), false, at(3)).unwrap_err();
        assert_eq!(refused.code(), codes::ACCOUNT_IDENTITY_CHANGED);
        assert!(refused.message().contains("different identity"));
        assert!(!staging.exists(), "the refused sign-in is gone");
        let (stamp, kept) = binding(&dir, &account).unwrap().unwrap();
        assert_eq!(stamp.added_at, at(1), "nothing changed");
        assert_eq!(kept.native_dir(), Some(home.as_path()));
        assert_eq!(
            std::fs::read(home.join(CREDENTIALS_FILE)).unwrap(),
            b"first"
        );
        assert!(
            lifecycle::status(&dir, &key, at(1))
                .unwrap()
                .verified_at
                .is_some()
        );

        let same = prepare_relogin(&dir, &account).unwrap();
        write_private_here(&same, CREDENTIALS_FILE, b"refreshed").unwrap();
        assert_eq!(
            replace_native(&dir, &account, &same, Some(ana.clone()), false, at(1)).unwrap(),
            IdentityCheck::Same
        );
        let (stamp, kept) = binding(&dir, &account).unwrap().unwrap();
        assert_eq!(
            kept.native_dir(),
            Some(home.as_path()),
            "the same folder and its sessions"
        );
        assert_eq!(
            stamp.added_at,
            at(2),
            "a new registration time even without a clock step"
        );
        assert_eq!(
            std::fs::read(home.join(CREDENTIALS_FILE)).unwrap(),
            b"refreshed"
        );
        assert!(!same.exists());
        assert_eq!(
            lifecycle::status(&dir, &key, stamp.added_at)
                .unwrap()
                .verified_at,
            None,
            "a new sign-in is Not verified"
        );

        let other = prepare_relogin(&dir, &account).unwrap();
        write_private_here(&other, CREDENTIALS_FILE, b"other").unwrap();
        assert_eq!(
            replace_native(&dir, &account, &other, Some(bo.clone()), true, at(9)).unwrap(),
            IdentityCheck::Different
        );
        let (stamp, moved) = binding(&dir, &account).unwrap().unwrap();
        assert_eq!(
            moved.native_dir(),
            Some(other.as_path()),
            "a new folder, so new sessions"
        );
        assert_eq!(stamp.added_at, at(9));
        assert_eq!(lifecycle::identity(&dir, &key).unwrap(), Some(bo));
        assert_eq!(
            std::fs::read(home.join(CREDENTIALS_FILE)).unwrap(),
            b"refreshed",
            "the old login stays with Claude Code"
        );
        let unknown = prepare_relogin(&dir, &account).unwrap();
        write_private_here(&unknown, CREDENTIALS_FILE, b"unknown").unwrap();
        assert_eq!(
            replace_native(&dir, &account, &unknown, None, false, at(10))
                .unwrap_err()
                .code(),
            codes::ACCOUNT_IDENTITY_CHANGED,
            "a sign-in fold cannot match needs a confirmation"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unsafe_native_files_are_not_choices_and_never_fall_back_to_another_login() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("accounts");
        let account = name("native");
        let legacy = name("legacy");
        add(&dir, &legacy, &check_token(TOKEN_A).unwrap(), at(1)).unwrap();
        let home = prepare_native(&dir, &account).unwrap();
        write_private_here(&home, CREDENTIALS_FILE, b"{}").unwrap();
        register_native(&dir, &account, &home, None, at(2)).unwrap();
        let credentials = home.join(CREDENTIALS_FILE);
        let config = home.join(".claude.json");
        let refused = || {
            assert!(stamp(&dir, &account).is_err());
            assert!(binding(&dir, &account).is_err());
            assert!(native_dir(&dir, &account).is_err());
            let choices = available(&dir).unwrap();
            assert_eq!(choices.len(), 1);
            assert_eq!(choices[0].name, legacy);
            assert!(list(&dir).unwrap().iter().any(|entry| entry.native));
        };
        assert_eq!(available(&dir).unwrap().len(), 2);
        symlink(&credentials, &config).unwrap();
        refused();
        std::fs::remove_file(&config).unwrap();
        std::fs::hard_link(&credentials, &config).unwrap();
        refused();
        std::fs::remove_file(&config).unwrap();
        std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o644)).unwrap();
        refused();
        std::fs::remove_file(&credentials).unwrap();
        refused();
        write_private_here(&home, ".claude.json", b"{}").unwrap();
        symlink(&config, &credentials).unwrap();
        refused();
        std::fs::remove_file(&credentials).unwrap();
        write_private_here(&home, CREDENTIALS_FILE, b"{}").unwrap();
        let moved = temp.path().join("outside");
        std::fs::rename(&home, &moved).unwrap();
        symlink(&moved, &home).unwrap();
        refused();
        assert_eq!(remove(&dir, &account).unwrap(), Some(home));
        assert!(moved.join(CREDENTIALS_FILE).is_file());
    }

    #[test]
    fn native_children_drop_unknown_provider_modes_and_do_not_become_default() {
        use std::process::Command;

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("login");
        write_private_here(&home, CREDENTIALS_FILE, b"{}").unwrap();
        let mut command = Command::new("/bin/sh");
        command
            .env("HOME", temp.path())
            .env("FOLD_AGENT", "lead")
            .env("CLAUDE_CONFIG_DIR", "/another")
            .env("CLAUDE_CODE_USE_OTHER_PROVIDER", "1")
            .env("CLAUDE_CODE_OAUTH_TOKEN", TOKEN_A)
            .env("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR", "9")
            .env("CLAUDE_CODE_PROJECT_DIR_NAME", "other")
            .env("ANTHROPIC_AUTH_TOKEN", TOKEN_B)
            .env("ANTHROPIC_BASE_URL", "https://example.invalid")
            .env("AWS_PROFILE", "cloud")
            .env("GOOGLE_APPLICATION_CREDENTIALS", "/another")
            .env("HTTPS_PROXY", "https://example.invalid")
            .env("NODE_OPTIONS", "--require=another")
            .env("FOLD_TOKEN", TOKEN_A);
        Binding::Native(home).apply(&mut command, &name("work-a"));
        let env = |key: &str| {
            command.get_envs().find_map(|(name, value)| {
                (name == key)
                    .then_some(value)
                    .flatten()
                    .map(ToOwned::to_owned)
            })
        };
        assert!(!credentials_file(env));
        assert!(command
            .args([
                "-c",
                r#"test "$CLAUDE_CONFIG_DIR" = "$HOME/login" &&
                   test "$FOLD_AGENT:$FOLD_ACCOUNT:$FOLD_NATIVE_ACCOUNT" = lead:work-a:1 &&
                   test -z "${CLAUDE_CODE_USE_OTHER_PROVIDER+x}${CLAUDE_CODE_OAUTH_TOKEN+x}${CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR+x}${CLAUDE_CODE_PROJECT_DIR_NAME+x}${ANTHROPIC_AUTH_TOKEN+x}${ANTHROPIC_BASE_URL+x}${AWS_PROFILE+x}${GOOGLE_APPLICATION_CREDENTIALS+x}${HTTPS_PROXY+x}${NODE_OPTIONS+x}${FOLD_TOKEN+x}""#,
            ])
            .status()
            .unwrap()
            .success());
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn native_logins_never_fall_back_to_a_shared_keychain() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("accounts");
        assert!(prepare_native(&dir, &name("work")).is_err());
        assert!(!dir.exists());
    }
}
