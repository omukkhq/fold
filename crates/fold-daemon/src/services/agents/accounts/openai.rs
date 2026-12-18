use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use fold_core::accounts::{AccountName, AccountStamp};
use fold_core::config::ASTRA;
use fold_core::profiles::looks_like_credential;
use fold_core::{FoldError, HostPaths, Timestamp, codes};
use fold_vcs::atomic::EditLock;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use super::{accounts_io, io_error, is_key, random_file, usage_by};
use crate::push::{read_private, write_private_here};

const INDEX: &str = "openai.json";
const PROVIDER: &str = "openai-codex";

#[derive(Clone, PartialEq, Eq)]
pub struct Binding {
    pub stamp: AccountStamp,
    /// A registration, not a provider ID. Reusing the name never reuses a session.
    pub key: String,
    pub profile: Option<String>,
    /// BLAKE3 of omp's exact OAuth identity key, not its display label.
    pub identity: String,
    /// The nonsecret credential fingerprint visible inside the RPC process.
    pub rpc_identity: String,
}

impl std::fmt::Debug for Binding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Binding")
            .field("stamp", &self.stamp)
            .finish_non_exhaustive()
    }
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
    added_at: Timestamp,
    key: String,
    profile: Option<String>,
    identity: String,
    rpc_identity: String,
}

pub fn index_path(dir: &Path) -> PathBuf {
    dir.join(INDEX)
}

/// Held through the final selection check and project config rename, or the removal scan.
pub fn lock(dir: &Path) -> Result<EditLock, FoldError> {
    super::lock(dir)
}

fn check_name(name: &AccountName) -> Result<(), FoldError> {
    if name.is_default() || looks_like_credential(name.as_str()) {
        return Err(FoldError::new(
            codes::INVALID_ACCOUNT_NAME,
            "choose a named OpenAI login such as work; default is for Claude Code only",
        ));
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
                "use a plain native profile name, or omit --profile to link the current login",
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
    for entry in &index.accounts {
        if check_name(&entry.name).is_err()
            || entry
                .profile
                .as_deref()
                .is_some_and(|p| check_profile(p).is_err())
            || !is_key(&entry.key)
            || [&entry.identity, &entry.rpc_identity]
                .into_iter()
                .any(|digest| {
                    digest.len() != 64
                        || !digest
                            .bytes()
                            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
                })
            || !names.insert(&entry.name)
            || !keys.insert(&entry.key)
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

pub fn list(dir: &Path) -> Result<Vec<AccountStamp>, FoldError> {
    let mut accounts: Vec<_> = read_index(dir)?
        .accounts
        .into_iter()
        .map(|entry| AccountStamp {
            name: entry.name,
            added_at: entry.added_at,
        })
        .collect();
    accounts.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(accounts)
}

fn missing() -> FoldError {
    FoldError::new(codes::ACCOUNT_NOT_FOUND, "this host has no such OpenAI registration")
        .with_hint("run `fld account list --provider openai` or `fld account login NAME --provider openai` on the host")
}

pub fn binding(dir: &Path, name: &AccountName) -> Result<Binding, FoldError> {
    check_name(name)?;
    let entry = read_index(dir)?
        .accounts
        .into_iter()
        .find(|e| &e.name == name)
        .ok_or_else(missing)?;
    Ok(Binding {
        stamp: AccountStamp {
            name: entry.name,
            added_at: entry.added_at,
        },
        key: entry.key,
        profile: entry.profile,
        identity: entry.identity,
        rpc_identity: entry.rpc_identity,
    })
}

fn available(index: &Index, name: &AccountName) -> Result<(), FoldError> {
    check_name(name)?;
    if index.accounts.iter().any(|e| &e.name == name) {
        return Err(FoldError::new(
            codes::ACCOUNT_EXISTS,
            "this OpenAI account name is already registered",
        )
        .with_hint(
            "choose another name or select the login with `fld account use NAME --provider openai`",
        ));
    }
    Ok(())
}

fn unsafe_source() -> FoldError {
    FoldError::new(codes::ACCOUNTS_IO, "cannot isolate a local OpenAI Codex login for omp")
        .with_hint("use a private native omp profile without a broker, dotenv files or models.yml overrides; sign in with `fld account login NAME --provider openai` on the host")
}

fn unavailable() -> FoldError {
    FoldError::new(codes::ACCOUNT_NOT_FOUND, "omp did not confirm the registered OpenAI Codex login")
        .with_hint("check that omp is on the host PATH and the selected native login has exactly one matching openai-codex OAuth account; sign in again or select another registered OpenAI login")
}

fn home() -> Result<PathBuf, FoldError> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(unsafe_source)
}

/// Native status and the RPC child use the very same HOME, profile and executable search.
/// Never inherit a key, broker, gateway, provider override, agent directory or XDG redirect.
fn native(profile: Option<&str>) -> Result<Command, FoldError> {
    let path = std::env::var_os("PATH").ok_or_else(unavailable)?;
    if std::env::split_paths(&path).any(|p| !p.is_absolute()) {
        return Err(FoldError::new(codes::ACCOUNTS_IO, "omp needs an absolute host PATH")
            .with_hint("remove relative or empty PATH entries so the reviewer and identity check run the same program"));
    }
    let mut command = Command::new("omp");
    command
        .env_clear()
        .env("HOME", home()?)
        .env("PATH", path)
        .current_dir("/")
        .kill_on_drop(true);
    if let Some(profile) = profile {
        check_profile(profile)?;
        command.args(["--profile", profile]);
    }
    Ok(command)
}

pub fn command(binding: &Binding) -> Result<Command, FoldError> {
    native(binding.profile.as_deref())
}

/// omp reads these dotenv files even with an empty environment. Its models file can
/// override both the endpoint and credentials. Inspect only file metadata, never keys.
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
    for path in [
        home.join(".env"),
        root.join(".env"),
        agent.join(".env"),
        agent.join("models.yml"),
        agent.join("models.yaml"),
    ] {
        if metadata(&path)?.is_some() {
            return Err(unsafe_source());
        }
    }
    if metadata(&agent.join("agent.db"))?.is_some_and(|m| !private_file(&m)) {
        return Err(unsafe_source());
    }
    Ok(agent)
}

/// Reserve a fresh profile before starting the interactive login. Never sign in over
/// a personal native profile, including one detached from a previous registration.
pub fn login_command(dir: &Path, name: &AccountName) -> Result<(String, Command), FoldError> {
    available(&read_index(dir)?, name)?;
    let profile = format!("fold-{name}");
    let agent = check_sources(Some(&profile))?;
    let mut command = native(Some(&profile))?;
    let root = agent.parent().ok_or_else(unsafe_source)?;
    let parent = root.parent().ok_or_else(unsafe_source)?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(|e| io_error(&e))?;
    fs::DirBuilder::new().mode(0o700).create(root).map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            FoldError::new(codes::ACCOUNT_EXISTS, "the corresponding native omp profile already exists")
                .with_hint("choose another name, or use `fld account link NAME --provider openai --profile fold-NAME` for the existing login")
        } else {
            io_error(&error)
        }
    })?;
    command.args(["login", PROVIDER]);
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
async fn status(command: &mut Command, request: Option<&[u8]>) -> Result<Vec<u8>, FoldError> {
    // RPC can send a large command catalog before the account reply.
    let max = if request.is_some() {
        2 * 1024 * 1024
    } else {
        64 * 1024
    };
    let mut child = command
        .stdin(if request.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| unavailable())?;
    let mut stdout = child.stdout.take().ok_or_else(unavailable)?.take(max + 1);
    let mut bytes = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(10), async {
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
        return Err(unavailable());
    }
    Ok(bytes)
}

#[derive(Deserialize)]
struct Accounts {
    accounts: [OAuth; 1],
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

async fn identity(profile: Option<&str>) -> Result<String, FoldError> {
    let selected = profile.map(str::to_owned);
    let configured = on_host(move || {
        let agent = check_sources(selected.as_deref())?;
        Ok(metadata(&agent.join("config.yml"))?.is_some()
            || metadata(&agent.join("config.yaml"))?.is_some())
    })
    .await?;
    if configured {
        // Unlike gateway status, reading this one setting never contacts the broker.
        const KEY: &str = "auth.broker.url";
        let bytes = status(
            native(profile)?.args(["config", "get", KEY, "--json"]),
            None,
        )
        .await?;
        let setting: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| unsafe_source())?;
        if setting["key"] != KEY || setting["type"] != "string" || setting.get("value").is_some() {
            return Err(unsafe_source());
        }
    }
    let bytes = status(
        native(profile)?.args([
            "usage",
            "accounts",
            "--json",
            "--provider",
            PROVIDER,
            "--no-extensions",
        ]),
        None,
    )
    .await?;
    let Accounts { accounts: [row] } = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    if row.provider != PROVIDER
        || row.identity.trim().is_empty()
        || row.identity.trim() != row.identity
    {
        return Err(unavailable());
    }
    Ok(blake3::hash(row.identity.as_bytes()).to_hex().to_string())
}

/// `get_logout_accounts` reloads the credentials used by this RPC process, including
/// API keys omitted from `usage accounts`. Its active flag can change after a request.
pub fn rpc_identity(data: &Value) -> Result<String, FoldError> {
    let Some([row]) = data["accounts"].as_array().map(Vec::as_slice) else {
        return Err(unavailable());
    };
    if row["provider"] != PROVIDER || row["type"] != "oauth" {
        return Err(unavailable());
    }
    let id = row["credentialId"]
        .as_u64()
        .filter(|id| *id != 0)
        .ok_or_else(unavailable)?;
    // A replacement store can reuse a numeric credential ID. Include the native
    // account description in the digest, but never persist or print its text.
    let mut fingerprint = blake3::Hasher::new();
    fingerprint.update(&id.to_le_bytes());
    for key in ["label", "detail"] {
        let field = row[key]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(unavailable)?;
        fingerprint.update(&(field.len() as u64).to_le_bytes());
        fingerprint.update(field.as_bytes());
    }
    Ok(fingerprint.finalize().to_hex().to_string())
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
async fn preflight(profile: Option<&str>) -> Result<String, FoldError> {
    const REQUEST: &[u8] = b"{\"id\":\"preflight\",\"type\":\"get_logout_accounts\",\"providerId\":\"openai-codex\"}\n";
    let cwd = on_host(|| {
        let cwd = tempfile::tempdir().map_err(|error| io_error(&error))?;
        fs::write(
            cwd.path().join("preflight.yml"),
            r#"{
            "autoResume":false,"models":{"offline":true},"usage":{"refreshInterval":"off"},
            "providers":{"cacheWarming":"off"},"telemetry":{"otlpExportEnabled":false},
            "advisor":{"enabled":false},"memory":{"backend":"off"},"collab":{"autoStart":"off"}
        }"#,
        )
        .map_err(|error| io_error(&error))?;
        Ok(cwd)
    })
    .await?;
    let bytes = status(
        native(profile)?.current_dir(cwd.path()).args([
            "--mode",
            "rpc",
            "--model",
            ASTRA,
            "--models",
            ASTRA,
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
            "preflight.yml",
        ]),
        Some(REQUEST),
    )
    .await?;
    let mut fingerprint = None;
    for line in bytes
        .split(|&byte| byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let reply: Reply = serde_json::from_slice(line).map_err(|_| unavailable())?;
        if reply.id.as_deref() != Some("preflight") {
            continue;
        }
        if fingerprint.is_some()
            || reply.kind != "response"
            || reply.command.as_deref() != Some("get_logout_accounts")
            || reply.success != Some(true)
        {
            return Err(unavailable());
        }
        fingerprint = Some(rpc_identity(&reply.data.ok_or_else(unavailable)?)?);
    }
    fingerprint.ok_or_else(unavailable)
}

/// The running reviewer pairs this check with `rpc_identity` on its own process.
pub async fn verify_status(binding: &Binding) -> Result<(), FoldError> {
    if identity(binding.profile.as_deref()).await? != binding.identity {
        return Err(unavailable());
    }
    Ok(())
}

pub async fn verify(binding: &Binding) -> Result<(), FoldError> {
    verify_status(binding).await?;
    if preflight(binding.profile.as_deref()).await? != binding.rpc_identity {
        return Err(unavailable());
    }
    Ok(())
}

pub async fn link(
    dir: PathBuf,
    name: AccountName,
    profile: Option<String>,
    now: Timestamp,
) -> Result<(), FoldError> {
    check_name(&name)?;
    let before = identity(profile.as_deref()).await?;
    let rpc_identity = preflight(profile.as_deref()).await?;
    let identity = identity(profile.as_deref()).await?;
    if before != identity {
        return Err(unavailable());
    }
    on_host(move || {
        let _lock = lock(&dir)?;
        let mut index = read_index(&dir)?;
        available(&index, &name)?;
        if index.accounts.iter().any(|entry| entry.identity == identity || entry.profile == profile) {
            return Err(FoldError::new(codes::ACCOUNT_EXISTS, "this OpenAI login or native profile is already registered")
                .with_hint("select the existing login with `fld account use NAME --provider openai` or register a different login"));
        }
        index.accounts.push(Entry { name, added_at: now, key: random_file("")?, profile, identity, rpc_identity });
        write_index(&dir, &index)
    }).await
}

pub async fn usage_on_host(
    host: &HostPaths,
) -> Result<BTreeMap<AccountName, Vec<String>>, FoldError> {
    usage_by(host, |config| config.openai_account, false).await
}

pub async fn remove_on_host(host: &HostPaths, name: &AccountName) -> Result<(), FoldError> {
    check_name(name)?;
    let dir = host.accounts_dir();
    let (guard, dir, mut index) = on_host(move || {
        let guard = lock(&dir)?;
        let index = read_index(&dir)?;
        Ok((guard, dir, index))
    })
    .await?;
    let at = index
        .accounts
        .iter()
        .position(|entry| &entry.name == name)
        .ok_or_else(missing)?;
    if usage_by(host, |config| config.openai_account, true)
        .await?
        .contains_key(name)
    {
        return Err(FoldError::new(codes::ACCOUNT_IN_USE, "a registered project still selects this OpenAI login")
            .with_hint("choose another OpenAI login in the project's Settings or run `fld account use NAME --provider openai` there first"));
    }
    index.accounts.remove(at);
    on_host(move || {
        let _lock = guard;
        write_index(&dir, &index)
    })
    .await
}
