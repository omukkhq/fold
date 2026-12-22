use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use fold_core::accounts::{AccountName, AccountStamp};
use fold_core::config::{ANTHROPIC, is_provider};
use fold_core::effort::Effort;
use fold_core::profiles::looks_like_credential;
use fold_core::{FoldError, HostPaths, Timestamp, codes};
use fold_vcs::atomic::EditLock;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use super::{accounts_io, io_error, is_key, random_file, usage_by};
use crate::push::{read_private, write_private_here};

const INDEX: &str = "omp.json";

/// The overlay every probe of omp runs with: no model catalog fetch, no usage refresh, no telemetry and nothing that starts on its own.
const OFFLINE: &str = r#"{
    "autoResume":false,"models":{"offline":true},"usage":{"refreshInterval":"off"},
    "providers":{"cacheWarming":"off"},"telemetry":{"otlpExportEnabled":false},
    "advisor":{"enabled":false},"memory":{"backend":"off"},"collab":{"autoStart":"off"}
}"#;

/// The omp login a launch binds: a registered private profile, or omp's own login of the provider when `stamp` is `None`.
#[derive(Clone, PartialEq, Eq)]
pub struct Binding {
    pub provider: String,
    /// `None` for omp's own login, the account `default`.
    pub stamp: Option<AccountStamp>,
    /// A registration, not a provider ID. Reusing the name never reuses a session; for omp's own login it follows the login's identity.
    pub key: String,
    pub profile: Option<String>,
    /// BLAKE3 of omp's exact OAuth identity key, not its display label; `None` for a provider whose credential has no account, such as an API key.
    pub identity: Option<String>,
    /// The nonsecret credential fingerprint visible inside the RPC process.
    pub rpc_identity: String,
}

impl Binding {
    /// The account name a route records and Settings shows.
    pub fn name(&self) -> AccountName {
        self.stamp
            .as_ref()
            .map_or_else(AccountName::default_account, |stamp| stamp.name.clone())
    }
}

impl std::fmt::Debug for Binding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Binding")
            .field("provider", &self.provider)
            .field("stamp", &self.stamp)
            .finish_non_exhaustive()
    }
}

/// One registered omp login as `fld account list` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    pub name: AccountName,
    pub provider: String,
    pub added_at: Timestamp,
    /// The private omp profile that holds the login.
    pub profile: String,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Index {
    accounts: Vec<Entry>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: AccountName,
    provider: String,
    added_at: Timestamp,
    key: String,
    profile: String,
    identity: Option<String>,
    rpc_identity: String,
}

pub fn index_path(dir: &Path) -> PathBuf {
    dir.join(INDEX)
}

/// Held through the final selection check and project config rename, or the removal scan. The Claude Code accounts take the same lock, so the two logins of one Anthropic account change one at a time.
pub fn lock(dir: &Path) -> Result<EditLock, FoldError> {
    super::lock(dir)
}

fn check_name(name: &AccountName) -> Result<(), FoldError> {
    if name.is_default() || looks_like_credential(name.as_str()) {
        return Err(FoldError::new(
            codes::INVALID_ACCOUNT_NAME,
            "choose a name such as work for an omp login; default is each harness's own login",
        ));
    }
    Ok(())
}

pub fn check_provider(provider: &str) -> Result<(), FoldError> {
    if !is_provider(provider) {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            "a provider is an id as omp names it, such as anthropic or openai-codex",
        )
        .with_hint("run `omp models` to see the providers omp can reach on this host"));
    }
    Ok(())
}

fn check_profile(profile: &str) -> Result<(), FoldError> {
    if profile.len() > 64
        || !profile.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        || !profile.bytes().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-' | b'.')
        })
        || profile.ends_with('.')
        || matches!(profile, "default" | "system-default")
        || looks_like_credential(profile)
    {
        return Err(
            FoldError::new(codes::INVALID_ACCOUNT_NAME, "invalid named omp profile").with_hint(
                "use a plain native profile name; omp's own login is the account default and needs no link",
            ),
        );
    }
    Ok(())
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>, FoldError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error(&error)),
    }
}

fn owned(meta: &fs::Metadata) -> bool {
    meta.uid() == rustix::process::getuid().as_raw()
}

fn private_file(meta: &fs::Metadata) -> bool {
    owned(meta) && meta.is_file() && meta.nlink() == 1 && meta.mode() & 0o777 == 0o600
}

fn is_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn read_index(dir: &Path) -> Result<Index, FoldError> {
    let Some(folder) = metadata(dir)? else {
        return Ok(Index::default());
    };
    if !owned(&folder) || !folder.is_dir() || folder.mode() & 0o777 != 0o700 {
        return Err(accounts_io(io::ErrorKind::PermissionDenied));
    }
    let path = index_path(dir);
    let Some(file) = metadata(&path)? else {
        return Ok(Index::default());
    };
    if !private_file(&file) {
        return Err(accounts_io(io::ErrorKind::PermissionDenied));
    }
    let invalid = || accounts_io(io::ErrorKind::InvalidData);
    let bytes = read_private(&path)
        .map_err(|error| io_error(&error))?
        .ok_or_else(invalid)?;
    let index: Index = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let mut names = BTreeSet::new();
    let mut keys = BTreeSet::new();
    let mut profiles = BTreeSet::new();
    for entry in &index.accounts {
        if check_name(&entry.name).is_err()
            || !is_provider(&entry.provider)
            || check_profile(&entry.profile).is_err()
            || !is_key(&entry.key)
            || !is_digest(&entry.rpc_identity)
            || entry.identity.as_deref().is_some_and(|id| !is_digest(id))
            || !names.insert(&entry.name)
            || !keys.insert(&entry.key)
            || !profiles.insert(&entry.profile)
        {
            return Err(invalid());
        }
    }
    Ok(index)
}

fn write_index(dir: &Path, index: &Index) -> Result<(), FoldError> {
    let bytes = serde_json::to_vec(index).map_err(|_| accounts_io(io::ErrorKind::InvalidData))?;
    write_private_here(dir, INDEX, &bytes).map_err(|error| io_error(&error))
}

/// Every registered omp login, of every provider, in name order.
pub fn list(dir: &Path) -> Result<Vec<Registration>, FoldError> {
    let mut accounts: Vec<_> = read_index(dir)?
        .accounts
        .into_iter()
        .map(|entry| Registration {
            name: entry.name,
            provider: entry.provider,
            added_at: entry.added_at,
            profile: entry.profile,
        })
        .collect();
    accounts.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(accounts)
}

/// Whether the account `name` of Anthropic has an omp login.
pub fn holds_anthropic(dir: &Path, name: &AccountName) -> Result<bool, FoldError> {
    Ok(read_index(dir)?
        .accounts
        .iter()
        .any(|entry| &entry.name == name && entry.provider == ANTHROPIC))
}

pub(super) fn missing(provider: &str, name: &AccountName) -> FoldError {
    FoldError::new(
        codes::ACCOUNT_NOT_FOUND,
        format!("this host has no omp login {name} for {provider}"),
    )
    .with_hint(format!("run `fld account list --provider {provider}`, or sign in with `fld account login {name} --provider {provider} --runtime omp` on the host"))
    .with_details([("account", serde_json::json!(name.as_str()))])
}

/// The registered omp login `name` of `provider`, `None` when the host has no omp login of that name for that provider.
pub fn find(dir: &Path, provider: &str, name: &AccountName) -> Result<Option<Binding>, FoldError> {
    if check_name(name).is_err() {
        return Ok(None);
    }
    Ok(read_index(dir)?
        .accounts
        .into_iter()
        .find(|e| &e.name == name && e.provider == provider)
        .map(|entry| Binding {
            provider: entry.provider,
            stamp: Some(AccountStamp {
                name: entry.name,
                added_at: entry.added_at,
            }),
            key: entry.key,
            profile: Some(entry.profile),
            identity: entry.identity,
            rpc_identity: entry.rpc_identity,
        }))
}

/// [`find`] that refuses a missing login.
pub fn binding(dir: &Path, provider: &str, name: &AccountName) -> Result<Binding, FoldError> {
    check_name(name)?;
    find(dir, provider, name)?.ok_or_else(|| missing(provider, name))
}

/// Refuses a second omp login of the account `name`. An omp login belongs to one provider, so the name of one provider's omp login is not free for another's; a Claude Code login of the same name is the account's other part and refuses nothing.
fn available(index: &Index, provider: &str, name: &AccountName) -> Result<(), FoldError> {
    check_name(name)?;
    let Some(found) = index.accounts.iter().find(|e| &e.name == name) else {
        return Ok(());
    };
    let error = if found.provider == provider {
        FoldError::new(
            codes::ACCOUNT_EXISTS,
            format!("the {provider} account {name} has an omp login already"),
        )
        .with_hint(format!(
            "remove that login first with `fld account remove {name} --provider {provider} --runtime omp`, or select it with `fld account use {name} --provider {provider}`"
        ))
    } else {
        FoldError::new(
            codes::ACCOUNT_EXISTS,
            format!("the name {name} holds an omp login of another provider already"),
        )
        .with_hint("choose another name: each omp login of fold has a name of its own")
    };
    Err(error.with_details([("account", serde_json::json!(name.as_str()))]))
}

fn unsafe_source() -> FoldError {
    FoldError::new(codes::ACCOUNTS_IO, "cannot isolate the omp login")
        .with_hint("make your home folder, ~/.omp and the login's agent folder your own and not writable by others, and agent.db readable only by you")
}

fn unavailable(provider: &str) -> FoldError {
    FoldError::new(
        codes::ACCOUNT_NOT_FOUND,
        format!("omp did not confirm exactly one login for {provider}"),
    )
    .with_hint(format!("check that omp is on the host PATH and that the selected omp login holds exactly one credential for {provider} (`omp usage accounts --provider {provider}`); sign in again, or select another login for {provider} in Settings → Accounts"))
}

fn home() -> Result<PathBuf, FoldError> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(unsafe_source)
}

/// The omp program of this process, once [`pin_program`] found it.
static PROGRAM: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Makes every later omp command of this process run the `omp` that PATH names now, by its absolute path: an omp worker's adapter pins it at its start, before any shell command of the worker runs, so no folder that a command can change later decides which program runs with the login. Every check of the adapter and its omp then run the same program. The daemon pins none and looks omp up at each command, so a newer omp that a person installs serves the next launch. Without an omp on PATH nothing is pinned, and each command looks omp up on PATH and fails there.
pub fn pin_program() {
    if let Some(program) = std::env::var_os("PATH").and_then(|path| find_program(&path)) {
        let _ = PROGRAM.set(program);
    }
}

/// The absolute path of the first executable `omp` file in a folder of `path`, a PATH value. Blocking.
fn find_program(path: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("omp"))
        .find(|program| {
            fs::metadata(program).is_ok_and(|meta| meta.is_file() && meta.mode() & 0o111 != 0)
        })
}

/// The program that every omp command of fold runs, with only the variables the caller adds and PATH: never a key, broker, gateway, provider override, agent directory or XDG redirect of the person.
fn bare(profile: Option<&str>) -> Result<Command, FoldError> {
    let path = std::env::var_os("PATH").ok_or_else(|| {
        FoldError::new(codes::ACCOUNTS_IO, "omp needs a host PATH")
            .with_hint("start fold with a PATH that holds omp")
    })?;
    if std::env::split_paths(&path).any(|p| !p.is_absolute()) {
        return Err(FoldError::new(codes::ACCOUNTS_IO, "omp needs an absolute host PATH")
            .with_hint("remove relative or empty PATH entries so the reviewer and identity check run the same program"));
    }
    let mut command = Command::new(
        PROGRAM
            .get()
            .map_or_else(|| Path::new("omp"), PathBuf::as_path),
    );
    command
        .env_clear()
        .env("PATH", path)
        .current_dir("/")
        .kill_on_drop(true);
    if let Some(profile) = profile {
        check_profile(profile)?;
        command.args(["--profile", profile]);
    }
    Ok(command)
}

/// Native status and the RPC child use the very same settings, login and executable search: fold's [`Isolation`] of the login.
async fn native(profile: Option<&str>) -> Result<Command, FoldError> {
    let selected = profile.map(str::to_owned);
    let isolation = on_host(move || isolate(selected.as_deref())).await?;
    let mut command = bare(profile)?;
    command
        .env("HOME", isolation.home)
        .env("XDG_DATA_HOME", isolation.data)
        .env("PI_NATIVES_DIR", isolation.natives);
    Ok(command)
}

pub async fn command(binding: &Binding) -> Result<Command, FoldError> {
    native(binding.profile.as_deref()).await
}

/// The folder below the host's accounts that holds fold's own omp settings, one folder for each login.
const SETTINGS_DIR: &str = "omp-settings";

/// The whole `config.yml` of fold's omp settings. Each command adds what it needs with `--config`.
const SETTINGS: &[u8] = b"{}\n";

/// Where an omp process of fold reads its settings and its login. omp reads `config.yml`, `models.yml` and dotenv files from HOME and the agent folder below it, but its logins from `agent.db` in its data folder, which is `$XDG_DATA_HOME/omp`, or `$XDG_DATA_HOME/omp/profiles/P` for a profile, whenever that folder exists. So HOME is a folder of fold whose `config.yml` is empty, and the data folder is a link to the login's own agent folder: the login's credentials apply, and the person's settings, overrides and dotenv files do not. The native add-ons stay in omp's own folder, so no second copy is unpacked.
struct Isolation {
    home: PathBuf,
    data: PathBuf,
    natives: PathBuf,
}

fn isolation_root(profile: Option<&str>) -> Result<PathBuf, FoldError> {
    let home = home()?;
    let host = HostPaths::new(
        std::env::var("XDG_DATA_HOME").ok().as_deref(),
        home.to_str(),
    )
    .map_err(|_| unsafe_source())?;
    let folder = match profile {
        None => "own".to_owned(),
        Some(profile) => {
            check_profile(profile)?;
            format!("profile-{profile}")
        }
    };
    Ok(host.accounts_dir().join(SETTINGS_DIR).join(folder))
}

/// Blocking.
fn isolate(profile: Option<&str>) -> Result<Isolation, FoldError> {
    isolate_at(isolation_root(profile)?, profile).map(|(isolation, _)| isolation)
}

/// The folder of fold's own omp settings for the person's main window that `fld omp` starts with the login `profile`, apart from the one of fold's workers: the window gets an MCP server, keybindings and a theme that no worker's omp may read. Its login is the login's own, as a worker's is.
pub struct MainWindowIsolation {
    /// HOME of the window's omp.
    pub home: PathBuf,
    /// `XDG_DATA_HOME` of the window's omp, which leads omp to the login.
    pub data: PathBuf,
    /// `PI_NATIVES_DIR` of the window's omp.
    pub natives: PathBuf,
    /// The agent folder that omp reads its user settings and `mcp.json` from: the profile's own for a profile login.
    pub agent: PathBuf,
    /// The default profile's agent folder below `home`, whose `keybindings.yml` every profile reads first.
    pub default_agent: PathBuf,
}

/// Sets up [`MainWindowIsolation`] for the login `profile`. Blocking.
pub fn main_window_isolation(profile: Option<&str>) -> Result<MainWindowIsolation, FoldError> {
    let (isolation, agent) = isolate_at(isolation_root(profile)?.join("main"), profile)?;
    let default_agent = isolation.home.join(".omp").join("agent");
    Ok(MainWindowIsolation {
        home: isolation.home,
        data: isolation.data,
        natives: isolation.natives,
        agent,
        default_agent,
    })
}

/// [`isolate`] in the folder `root`, with the agent folder of its HOME. Blocking.
fn isolate_at(root: PathBuf, profile: Option<&str>) -> Result<(Isolation, PathBuf), FoldError> {
    let real = home()?;
    let home = root.join("home");
    let data = root.join("data");
    let (agent, link, target) = match profile {
        None => (
            home.join(".omp").join("agent"),
            data.join("omp"),
            real.join(".omp").join("agent"),
        ),
        Some(profile) => (
            home.join(".omp")
                .join("profiles")
                .join(profile)
                .join("agent"),
            data.join("omp").join("profiles").join(profile),
            real.join(".omp")
                .join("profiles")
                .join(profile)
                .join("agent"),
        ),
    };
    for folder in [&agent, link.parent().ok_or_else(unsafe_source)?] {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)
            .map_err(|e| io_error(&e))?;
    }
    for folder in [&root, &home, &data] {
        if !metadata(folder)?.is_some_and(|m| owned(&m) && m.is_dir() && m.mode() & 0o077 == 0) {
            return Err(unsafe_source());
        }
    }
    let config = agent.join("config.yml");
    if fs::read(&config).ok().as_deref() != Some(SETTINGS) {
        fold_vcs::atomic::write_atomic_private(&config, SETTINGS).map_err(|e| io_error(&e))?;
    }
    link_to(&link, &target)?;
    Ok((
        Isolation {
            home,
            data,
            natives: real.join(".omp").join("natives"),
        },
        agent,
    ))
}

/// Makes `link` a symbolic link to `target`. A link to a missing login folder is kept: omp then finds no login there.
fn link_to(link: &Path, target: &Path) -> Result<(), FoldError> {
    loop {
        match fs::read_link(link) {
            Ok(found) if found == target => return Ok(()),
            Ok(_) => match fs::remove_file(link) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(io_error(&error)),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(_) => return Err(unsafe_source()),
        }
        match std::os::unix::fs::symlink(target, link) {
            Ok(()) => return Ok(()),
            // Another omp command of the same login made it meanwhile.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(io_error(&error)),
        }
    }
}

/// The folders that omp's own login and a profile keep their logins in must be the person's own, as omp itself does not check that.
fn check_sources(profile: Option<&str>) -> Result<PathBuf, FoldError> {
    let home = home()?;
    let base = home.join(".omp");
    for dir in [&home, &base] {
        if metadata(dir)?.is_some_and(|m| !owned(&m) || !m.is_dir() || m.mode() & 0o002 != 0) {
            return Err(unsafe_source());
        }
    }
    let mut root = base;
    if let Some(profile) = profile {
        check_profile(profile)?;
        for component in ["profiles", profile] {
            root.push(component);
            if metadata(&root)?.is_some_and(|m| !owned(&m) || !m.is_dir() || m.mode() & 0o022 != 0)
            {
                return Err(unsafe_source());
            }
        }
    }
    let agent = root.join("agent");
    if metadata(&agent)?.is_some_and(|m| !owned(&m) || !m.is_dir() || m.mode() & 0o022 != 0) {
        return Err(unsafe_source());
    }
    if metadata(&agent.join("agent.db"))?.is_some_and(|m| !private_file(&m)) {
        return Err(unsafe_source());
    }
    Ok(agent)
}

/// The file in which omp keeps the logins of its own folder, which `omp login` writes; `None` without a usable home directory.
pub fn login_store() -> Option<PathBuf> {
    Some(home().ok()?.join(".omp").join("agent").join("agent.db"))
}

/// The [`super::LoginMark`] of omp's own login, the account `default` of an omp role: the inode and time of change of [`login_store`]. A new `omp login` changes it, and so can omp's own renewal of a login; omp's offline commands leave it. Only the file's metadata is read, never a credential. Blocking.
pub fn login_mark() -> super::LoginMark {
    let file = login_store()
        .and_then(|path| fs::metadata(path).ok())
        .and_then(|meta| Some((meta.ino(), meta.modified().ok()?)));
    super::LoginMark {
        file,
        keychain: None,
    }
}

/// The private omp profile that `fld account login NAME --runtime omp` signs in to.
pub fn login_profile(name: &AccountName) -> String {
    format!("fold-{name}")
}

/// Reserve a fresh profile before starting the interactive login. Never sign in over
/// a personal native profile, including one detached from a previous registration.
pub fn login_command(
    dir: &Path,
    provider: &str,
    name: &AccountName,
) -> Result<(String, Command), FoldError> {
    check_provider(provider)?;
    available(&read_index(dir)?, provider, name)?;
    let profile = login_profile(name);
    profile_command(profile, provider, name)
}

/// [`login_command`] for a new sign-in of the existing omp login `name` of `provider`, into a fresh profile of its own, so the running agents keep the old login until fold has compared the identities in [`relink`].
pub fn relogin_command(
    dir: &Path,
    provider: &str,
    name: &AccountName,
) -> Result<(String, Command), FoldError> {
    check_provider(provider)?;
    binding(dir, provider, name)?;
    let suffix = random_file("")?;
    let profile = format!("fold-{name}-{}", &suffix[..8]);
    profile_command(profile, provider, name)
}

fn profile_command(
    profile: String,
    provider: &str,
    name: &AccountName,
) -> Result<(String, Command), FoldError> {
    let agent = check_sources(Some(&profile))?;
    // The sign-in writes the new login into the profile's own folder, where omp's own settings apply as at any terminal.
    let mut command = bare(Some(&profile))?;
    command.env("HOME", home()?);
    let root = agent.parent().ok_or_else(unsafe_source)?;
    let parent = root.parent().ok_or_else(unsafe_source)?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(|e| io_error(&e))?;
    fs::DirBuilder::new().mode(0o700).create(root).map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            FoldError::new(
                codes::ACCOUNT_EXISTS,
                format!("the omp profile {profile} exists already"),
            )
            .with_hint(format!(
                "if it holds a finished sign-in, register it with `fld account link {name} --provider {provider} --profile {profile}`; if that link fails, the folder ~/.omp/profiles/{profile} holds an unfinished sign-in: delete it, or choose another name, and sign in again"
            ))
        } else {
            io_error(&error)
        }
    })?;
    command.args(["login", provider]);
    for key in [
        "TERM",
        "LANG",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XAUTHORITY",
        "DBUS_SESSION_BUS_ADDRESS",
        "XDG_RUNTIME_DIR",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    Ok((profile, command))
}

/// Neither malformed native output nor provider diagnostics may appear in an error.
/// The same deadline covers the child and EOF; cancellation kills the child as well.
async fn status(
    command: &mut Command,
    request: Option<&[u8]>,
    max: u64,
    failed: impl Fn() -> FoldError,
) -> Result<Vec<u8>, FoldError> {
    let mut child = command
        .stdin(if request.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| failed())?;
    let mut stdout = child.stdout.take().ok_or_else(&failed)?.take(max + 1);
    let mut bytes = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(20), async {
        if let Some(request) = request {
            let mut input = child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
            input.write_all(request).await?;
        }
        stdout.read_to_end(&mut bytes).await?;
        if stdout.limit() == 0 {
            return Ok(false);
        }
        child.wait().await.map(|status| status.success())
    })
    .await;
    if !matches!(read, Ok(Ok(true))) {
        let _ = child.kill().await;
        return Err(failed());
    }
    Ok(bytes)
}

#[derive(Deserialize)]
struct Accounts {
    accounts: Vec<OAuth>,
}

#[derive(Deserialize)]
struct OAuth {
    provider: String,
    #[serde(rename = "identityKey")]
    identity: String,
}

async fn on_host<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T, FoldError> + Send + 'static,
) -> Result<T, FoldError> {
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|_| FoldError::new(codes::INTERNAL_ERROR, "the host account operation stopped"))?
}

/// A private working folder that holds only the offline overlay, so no project file reaches omp.
async fn offline_folder() -> Result<tempfile::TempDir, FoldError> {
    on_host(|| {
        let cwd = tempfile::tempdir().map_err(|error| io_error(&error))?;
        fs::write(cwd.path().join("offline.yml"), OFFLINE).map_err(|error| io_error(&error))?;
        Ok(cwd)
    })
    .await
}

/// The OAuth identity omp holds for `provider`, `None` when it holds no OAuth account for it: a provider reached with an API key has no account, and the RPC check alone binds its credential. More than one account is refused, because omp could switch between them.
async fn identity(profile: Option<&str>, provider: &str) -> Result<Option<String>, FoldError> {
    let selected = profile.map(str::to_owned);
    on_host(move || check_sources(selected.as_deref()).map(drop)).await?;
    let bytes = status(
        native(profile).await?.args([
            "usage",
            "accounts",
            "--json",
            "--provider",
            provider,
            "--no-extensions",
        ]),
        None,
        64 * 1024,
        || unavailable(provider),
    )
    .await?;
    let Accounts { accounts } =
        serde_json::from_slice(&bytes).map_err(|_| unavailable(provider))?;
    match accounts.as_slice() {
        [] => Ok(None),
        [row]
            if row.provider == provider
                && !row.identity.trim().is_empty()
                && row.identity.trim() == row.identity =>
        {
            Ok(Some(
                blake3::hash(row.identity.as_bytes()).to_hex().to_string(),
            ))
        }
        _ => Err(unavailable(provider)),
    }
}

/// `get_logout_accounts` reloads the credentials used by this RPC process, including
/// API keys omitted from `usage accounts`. Its active flag can change after a request.
pub fn rpc_identity(data: &Value, provider: &str) -> Result<String, FoldError> {
    rpc_credential(data, provider).map(|(fingerprint, _)| fingerprint)
}

/// The fingerprint of the one credential and whether it is an OAuth login.
fn rpc_credential(data: &Value, provider: &str) -> Result<(String, bool), FoldError> {
    let Some([row]) = data["accounts"].as_array().map(Vec::as_slice) else {
        return Err(unavailable(provider));
    };
    let kind = row["type"]
        .as_str()
        .filter(|kind| !kind.is_empty())
        .ok_or_else(|| unavailable(provider))?;
    if row["provider"] != provider {
        return Err(unavailable(provider));
    }
    let id = row["credentialId"]
        .as_u64()
        .filter(|id| *id != 0)
        .ok_or_else(|| unavailable(provider))?;
    // A replacement store can reuse a numeric credential ID. Include the native
    // account description in the digest, but never persist or print its text.
    let mut fingerprint = blake3::Hasher::new();
    fingerprint.update(&id.to_le_bytes());
    for field in [Some(kind), row["label"].as_str(), row["detail"].as_str()] {
        match field.filter(|text| !text.trim().is_empty()) {
            Some(text) => {
                fingerprint.update(&[1]);
                fingerprint.update(&(text.len() as u64).to_le_bytes());
                fingerprint.update(text.as_bytes());
            }
            None => {
                fingerprint.update(&[0]);
            }
        }
    }
    Ok((fingerprint.finalize().to_hex().to_string(), kind == "oauth"))
}

#[derive(Deserialize)]
struct Reply {
    #[serde(rename = "type")]
    kind: String,
    id: Option<String>,
    command: Option<String>,
    success: Option<bool>,
    data: Option<Value>,
}

/// Check the same credential inventory before registration and before committing
/// a selection. The temporary RPC process never receives a prompt or project data.
async fn preflight(
    profile: Option<&str>,
    provider: &str,
    model: &str,
) -> Result<(String, bool), FoldError> {
    check_provider(provider)?;
    // A checked provider id needs no escaping, and the request keeps one field order in every build.
    let request = format!(
        "{{\"id\":\"preflight\",\"type\":\"get_logout_accounts\",\"providerId\":\"{provider}\"}}\n"
    );
    let cwd = offline_folder().await?;
    let bytes = status(
        native(profile).await?.current_dir(cwd.path()).args([
            "--mode",
            "rpc",
            "--model",
            model,
            "--models",
            model,
            "--offline",
            "--no-tools",
            "--no-extensions",
            "--no-ui",
            "--no-session",
            "--no-skills",
            "--no-rules",
            "--no-context-files",
            "--no-lsp",
            "--no-title",
            "--no-pty",
            "--no-prewalk",
            "--config",
            "offline.yml",
        ]),
        Some(request.as_bytes()),
        // RPC can send a large command catalog before the account reply.
        2 * 1024 * 1024,
        || unavailable(provider),
    )
    .await?;
    let mut fingerprint = None;
    for line in bytes
        .split(|&byte| byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let reply: Reply = serde_json::from_slice(line).map_err(|_| unavailable(provider))?;
        if reply.id.as_deref() != Some("preflight") {
            continue;
        }
        if fingerprint.is_some()
            || reply.kind != "response"
            || reply.command.as_deref() != Some("get_logout_accounts")
            || reply.success != Some(true)
        {
            return Err(unavailable(provider));
        }
        fingerprint = Some(rpc_credential(
            &reply.data.ok_or_else(|| unavailable(provider))?,
            provider,
        )?);
    }
    fingerprint.ok_or_else(|| unavailable(provider))
}

/// The status identity and the RPC credential of one login, read twice around the RPC check so a login that changes meanwhile is refused. An OAuth credential must be the one account `usage accounts` names, and any other credential must have none.
async fn inspect(
    profile: Option<&str>,
    provider: &str,
    model: &str,
) -> Result<(Option<String>, String), FoldError> {
    let before = identity(profile, provider).await?;
    let (rpc_identity, oauth) = preflight(profile, provider, model).await?;
    let identity = identity(profile, provider).await?;
    if before != identity || identity.is_some() != oauth {
        return Err(unavailable(provider));
    }
    Ok((identity, rpc_identity))
}

/// omp's own login of `provider`, the account `default` of an omp role, checked now with `model`. Its key follows the login's identity, so another login under the same omp folder never resumes this one's sessions.
pub async fn default_binding(provider: &str, model: &str) -> Result<Binding, FoldError> {
    check_provider(provider)?;
    let (identity, rpc_identity) = inspect(None, provider, model).await?;
    let mut key = blake3::Hasher::new_derive_key("fold omp own login v1");
    key.update(provider.as_bytes());
    key.update(&[0]);
    key.update(identity.as_deref().unwrap_or(&rpc_identity).as_bytes());
    let key = key.finalize().to_hex()[..32].to_owned();
    Ok(Binding {
        provider: provider.to_owned(),
        stamp: None,
        key,
        profile: None,
        identity,
        rpc_identity,
    })
}

/// The running reviewer pairs this check with `rpc_identity` on its own process.
pub async fn verify_status(binding: &Binding) -> Result<(), FoldError> {
    if identity(binding.profile.as_deref(), &binding.provider).await? != binding.identity {
        return Err(unavailable(&binding.provider));
    }
    Ok(())
}

/// Check that the login still holds the credential it was bound to, with the model a launch runs.
pub async fn verify(binding: &Binding, model: &str) -> Result<(), FoldError> {
    let (identity, rpc_identity) =
        inspect(binding.profile.as_deref(), &binding.provider, model).await?;
    if identity != binding.identity || rpc_identity != binding.rpc_identity {
        return Err(unavailable(&binding.provider));
    }
    Ok(())
}

/// One model as `omp models --json` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CatalogModel {
    pub provider: String,
    pub id: String,
    pub selector: String,
    pub name: String,
    /// `fixed` or `free` when omp knows the price of the model, otherwise `unknown`: omp then reports a cost of zero, which is not a measurement.
    #[serde(rename = "pricingStatus", default)]
    pub pricing: Option<String>,
    /// The thinking levels omp runs the model at. omp lowers a higher level to the model's highest without an error.
    #[serde(default)]
    pub thinking: Vec<String>,
    /// The model's context window in tokens, when omp lists one.
    #[serde(rename = "contextWindow", default)]
    pub context_window: Option<u64>,
}

/// The model of an omp role does not list the role's effort, so omp would run it at another level than fold records.
pub fn effort_not_listed(model: &str, effort: Effort, listed: &[String]) -> FoldError {
    let levels = if listed.is_empty() {
        "no thinking level".to_owned()
    } else {
        listed.join(", ")
    };
    FoldError::new(
        codes::OMP_EFFORT_NOT_LISTED,
        format!("omp runs {model} at {levels}, not at effort {effort}"),
    )
    .with_hint("choose an effort that `omp models --json` lists for the model, or the runtime default, in Settings → Agents")
}

impl CatalogModel {
    pub fn priced(&self) -> bool {
        matches!(self.pricing.as_deref(), Some("fixed" | "free"))
    }
}

#[derive(Deserialize)]
struct Catalog {
    models: Vec<Value>,
}

fn catalog_unavailable() -> FoldError {
    FoldError::new(codes::ACCOUNT_NOT_FOUND, "omp did not list its models")
        .with_hint("check that omp is on the host PATH and signed in; `omp models` lists the models of the providers it holds a login for")
}

/// The chat models omp lists for the providers the login in `profile` holds, read offline from omp's own catalog. A row of another shape is left out, never guessed.
pub async fn catalog(profile: Option<&str>) -> Result<Vec<CatalogModel>, FoldError> {
    let selected = profile.map(str::to_owned);
    on_host(move || check_sources(selected.as_deref()).map(drop)).await?;
    let cwd = offline_folder().await?;
    let bytes = status(
        native(profile).await?.current_dir(cwd.path()).args([
            "models",
            "--json",
            "--no-extensions",
            "--config",
            "offline.yml",
        ]),
        None,
        32 * 1024 * 1024,
        catalog_unavailable,
    )
    .await?;
    let Catalog { models } = serde_json::from_slice(&bytes).map_err(|_| catalog_unavailable())?;
    Ok(models
        .into_iter()
        .filter(|row| row["kind"] == "chat")
        .filter_map(|row| serde_json::from_value::<CatalogModel>(row).ok())
        .filter(|model| {
            Some(model.provider.as_str()) == fold_core::config::omp_provider(&model.selector)
                && model.selector == format!("{}/{}", model.provider, model.id)
        })
        .collect())
}

/// [`verify`] of a registered login with a model that omp lists for it, for a selection that no role runs yet.
pub async fn verify_listed(binding: &Binding) -> Result<(), FoldError> {
    let model = catalog(binding.profile.as_deref())
        .await?
        .into_iter()
        .find(|model| model.provider == binding.provider)
        .ok_or_else(|| unavailable(&binding.provider))?;
    verify(binding, &model.selector).await
}

pub async fn link(
    dir: PathBuf,
    provider: String,
    name: AccountName,
    profile: String,
    now: Timestamp,
) -> Result<(), FoldError> {
    check_name(&name)?;
    check_provider(&provider)?;
    check_profile(&profile)?;
    let model = catalog(Some(&profile))
        .await?
        .into_iter()
        .find(|model| model.provider == provider)
        .ok_or_else(|| {
            FoldError::new(
                codes::ACCOUNT_NOT_FOUND,
                format!("omp lists no model of {provider} for the profile {profile}"),
            )
            .with_hint(format!(
                "sign in to {provider} with `omp --profile {profile} login {provider}`, then link again"
            ))
        })?;
    let (identity, rpc_identity) = inspect(Some(&profile), &provider, &model.selector).await?;
    on_host(move || {
        let _lock = lock(&dir)?;
        let mut index = read_index(&dir)?;
        available(&index, &provider, &name)?;
        if index.accounts.iter().any(|entry| {
            entry.profile == profile
                || (entry.provider == provider
                    && (entry.rpc_identity == rpc_identity
                        || (identity.is_some() && entry.identity == identity)))
        }) {
            return Err(FoldError::new(
                codes::ACCOUNT_EXISTS,
                "this omp login or profile is already registered",
            )
            .with_hint(format!("select the existing login with `fld account use NAME --provider {provider}` or register a different login")));
        }
        index.accounts.push(Entry {
            name,
            provider,
            added_at: now,
            key: random_file("")?,
            profile,
            identity,
            rpc_identity,
        });
        write_index(&dir, &index)
    })
    .await
}

/// Moves the existing omp login `name` of `provider` to the new sign-in in `profile` that [`relogin_command`] made. The identity of the new sign-in must be the recorded one, or `accept` must confirm the other one; without that nothing changes. The login gets a new registration time and key, so its agents start new sessions at their next safe boundary, and it is Not verified until it is checked.
pub async fn relink(
    dir: PathBuf,
    provider: String,
    name: AccountName,
    profile: String,
    accept: bool,
    now: Timestamp,
) -> Result<fold_core::accounts::IdentityCheck, FoldError> {
    use fold_core::accounts::{IdentityCheck, identity_changed, identity_check};
    check_name(&name)?;
    check_provider(&provider)?;
    check_profile(&profile)?;
    let model = catalog(Some(&profile))
        .await?
        .into_iter()
        .find(|model| model.provider == provider)
        .ok_or_else(|| {
            FoldError::new(
                codes::ACCOUNT_NOT_FOUND,
                format!("omp lists no model of {provider} for the new sign-in"),
            )
            .with_hint(format!(
                "sign in again with `fld account login {name} --provider {provider} --runtime omp --again`"
            ))
        })?;
    let (identity, rpc_identity) = inspect(Some(&profile), &provider, &model.selector).await?;
    on_host(move || {
        let _lock = lock(&dir)?;
        let mut index = read_index(&dir)?;
        if index.accounts.iter().any(|entry| {
            entry.name != name
                && entry.provider == provider
                && (entry.profile == profile
                    || entry.rpc_identity == rpc_identity
                    || (identity.is_some() && entry.identity == identity))
        }) {
            return Err(FoldError::new(
                codes::ACCOUNT_EXISTS,
                "the new sign-in is another registered omp login",
            )
            .with_hint(format!("sign in again with the login of {name}")));
        }
        let entry = index
            .accounts
            .iter_mut()
            .find(|entry| entry.name == name && entry.provider == provider)
            .ok_or_else(|| missing(&provider, &name))?;
        let check = identity_check(entry.identity.as_deref(), identity.as_deref());
        if check != IdentityCheck::Same && !accept {
            return Err(identity_changed(check, &provider, &name));
        }
        entry.added_at = now.max(
            entry
                .added_at
                .checked_add(std::time::Duration::from_millis(1))
                .ok_or_else(|| accounts_io(io::ErrorKind::InvalidData))?,
        );
        entry.key = random_file("")?;
        entry.profile = profile;
        entry.identity = identity;
        entry.rpc_identity = rpc_identity;
        write_index(&dir, &index)?;
        Ok(check)
    })
    .await
}

/// The registered projects that select each omp login, by the provider the login belongs to.
pub async fn usage_on_host(
    host: &HostPaths,
) -> Result<BTreeMap<AccountName, Vec<String>>, FoldError> {
    let logins = {
        let dir = host.accounts_dir();
        on_host(move || list(&dir)).await?
    };
    usage_of(host, logins).await
}

async fn usage_of(
    host: &HostPaths,
    logins: Vec<Registration>,
) -> Result<BTreeMap<AccountName, Vec<String>>, FoldError> {
    let mut usage: BTreeMap<AccountName, Vec<String>> = BTreeMap::new();
    let providers: BTreeSet<String> = logins.iter().map(|login| login.provider.clone()).collect();
    for provider in providers {
        let names: BTreeSet<AccountName> = logins
            .iter()
            .filter(|login| login.provider == provider)
            .map(|login| login.name.clone())
            .collect();
        let selected = usage_by(
            host,
            move |config| config.account_for(&provider).cloned(),
            false,
        )
        .await?;
        for (name, projects) in selected {
            if names.contains(&name) {
                usage.entry(name).or_default().extend(projects);
            }
        }
    }
    Ok(usage)
}

/// Removes fold's settings folder of the omp login `name` of `provider`, then the login from the index, under the caller's lock. The login itself stays with omp. Blocking.
pub(super) fn remove_locked(
    dir: &Path,
    provider: &str,
    name: &AccountName,
) -> Result<(), FoldError> {
    let mut index = read_index(dir)?;
    let at = index
        .accounts
        .iter()
        .position(|entry| &entry.name == name && entry.provider == provider)
        .ok_or_else(|| missing(provider, name))?;
    let removed = index.accounts.remove(at);
    // Only fold's settings and the link to the login are there; the login itself stays with omp. The folder goes first, so a failure leaves the registration in place for another try, and any later command of the login makes the folder again.
    match fs::remove_dir_all(isolation_root(Some(&removed.profile))?) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(io_error(&error)),
        _ => (),
    }
    write_index(dir, &index)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn the_pinned_omp_is_the_first_executable_one_of_an_absolute_path_folder() {
        let root = tempfile::tempdir().unwrap();
        let [plain, first, second] = ["plain", "first", "second"].map(|name| {
            let dir = root.path().join(name);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("omp"), "").unwrap();
            dir
        });
        for dir in [&first, &second] {
            fs::set_permissions(dir.join("omp"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = std::env::join_paths([Path::new("relative"), &plain, &first, &second]).unwrap();
        assert_eq!(find_program(&path), Some(first.join("omp")));
        let none = std::env::join_paths([&plain]).unwrap();
        assert_eq!(find_program(&none), None);
    }
}
