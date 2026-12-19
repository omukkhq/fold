use std::io;
use std::path::{Path, PathBuf};

use fold_core::accounts::{AccountName, LoginState, login_gate};
use fold_core::config::Runtime;
use fold_core::{FoldError, Timestamp};
use serde::{Deserialize, Serialize};

use super::{accounts_io, io_error, lock};
use crate::push::{read_private, write_private_here};

/// The lifecycle of each host login lives beside the two indexes, not inside them: an older fld refuses an omp index with fields it does not know, and ignores this file. It holds states, times and identity digests, never a credential.
const FILE: &str = "logins.json";

/// One login of the host: the harness that runs it, its provider and its account name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginKey {
    pub runtime: Runtime,
    pub provider: String,
    pub name: AccountName,
}

impl LoginKey {
    pub fn new(runtime: Runtime, provider: &str, name: &AccountName) -> Self {
        Self {
            runtime,
            provider: provider.to_owned(),
            name: name.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    #[serde(flatten)]
    key: LoginKey,
    #[serde(default)]
    state: LoginState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    state_at: Option<Timestamp>,
    /// How many times a drain, a disable or an enable set the state, also to the state it had: an enable compares it across its check, so a disable again during the check is never lost.
    #[serde(default)]
    changes: u64,
    /// The registration time of the login that the latest verification covered: a new token or a new sign-in has a later one, so it is not verified until it is checked again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verified_stamp: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verified_at: Option<Timestamp>,
    /// The keyed digest of the identity and billing scope that the latest sign-in of a Claude Code login showed (see [`claude_identity`]). An omp login keeps its identity in the omp index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity: Option<String>,
}

impl Record {
    fn new(key: LoginKey) -> Self {
        Self {
            key,
            state: LoginState::Active,
            state_at: None,
            changes: 0,
            verified_stamp: None,
            verified_at: None,
            identity: None,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Logins {
    logins: Vec<Record>,
}

/// Where a login stands: its state, when fold verified the registration that holds it now, and its identity digest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoginStatus {
    pub state: LoginState,
    pub state_at: Option<Timestamp>,
    /// `None` while fold has not verified this registration: Not verified.
    pub verified_at: Option<Timestamp>,
    pub identity: Option<String>,
}

pub fn path(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

fn read(dir: &Path) -> Result<Logins, FoldError> {
    match read_private(&path(dir)).map_err(|error| io_error(&error))? {
        None => Ok(Logins::default()),
        Some(bytes) => {
            serde_json::from_slice(&bytes).map_err(|_| accounts_io(io::ErrorKind::InvalidData))
        }
    }
}

fn write(dir: &Path, logins: &Logins) -> Result<(), FoldError> {
    let mut bytes =
        serde_json::to_vec_pretty(logins).map_err(|_| accounts_io(io::ErrorKind::InvalidData))?;
    bytes.push(b'\n');
    write_private_here(dir, FILE, &bytes).map_err(|error| io_error(&error))
}

/// Every recorded login, for a listing that reads the file once.
#[derive(Debug, Default)]
pub struct Statuses(Vec<Record>);

impl Statuses {
    /// The status of `key` whose registration has the time `added_at`.
    pub fn of(&self, key: &LoginKey, added_at: Timestamp) -> LoginStatus {
        self.0
            .iter()
            .find(|record| record.key == *key)
            .map(|record| LoginStatus {
                state: record.state,
                state_at: record.state_at,
                verified_at: record
                    .verified_at
                    .filter(|_| record.verified_stamp == Some(added_at)),
                identity: record.identity.clone(),
            })
            .unwrap_or_default()
    }

    /// The state of `key` and how many times it was set, which [`set_state_if`] compares.
    pub fn seen(&self, key: &LoginKey) -> (LoginState, u64) {
        self.0
            .iter()
            .find(|record| record.key == *key)
            .map_or((LoginState::Active, 0), |record| {
                (record.state, record.changes)
            })
    }

    pub fn state(&self, key: &LoginKey) -> LoginState {
        self.0
            .iter()
            .find(|record| record.key == *key)
            .map_or(LoginState::Active, |record| record.state)
    }
}

/// Blocking.
pub fn statuses(dir: &Path) -> Result<Statuses, FoldError> {
    Ok(Statuses(read(dir)?.logins))
}

/// Blocking.
pub fn status(dir: &Path, key: &LoginKey, added_at: Timestamp) -> Result<LoginStatus, FoldError> {
    Ok(statuses(dir)?.of(key, added_at))
}

/// Whether a launch may bind `key` (see [`login_gate`]); a file that cannot be read refuses, so a broken file never lets a disabled login run. Blocking.
pub fn gate(
    dir: &Path,
    key: &LoginKey,
    bound_before: bool,
) -> Result<Result<(), LoginState>, FoldError> {
    Ok(login_gate(statuses(dir)?.state(key), bound_before))
}

fn change_locked(
    dir: &Path,
    key: &LoginKey,
    change: impl FnOnce(&mut Record),
) -> Result<(), FoldError> {
    let mut logins = read(dir)?;
    let at = match logins.logins.iter().position(|record| record.key == *key) {
        Some(at) => at,
        None => {
            logins.logins.push(Record::new(key.clone()));
            logins.logins.len() - 1
        }
    };
    change(&mut logins.logins[at]);
    write(dir, &logins)
}

/// Sets the state of `key`, and returns the one it had. A disable also forgets the login's verification: the provider may have revoked it, so only a new check makes it verified again. Blocking.
pub fn set_state(
    dir: &Path,
    key: &LoginKey,
    state: LoginState,
    now: Timestamp,
) -> Result<LoginState, FoldError> {
    let _lock = lock(dir)?;
    let mut old = LoginState::Active;
    change_locked(dir, key, |record| {
        old = record.state;
        record.changes = record.changes.saturating_add(1);
        if record.state != state {
            record.state = state;
            record.state_at = Some(now);
        }
        if state == LoginState::Disabled {
            record.verified_stamp = None;
            record.verified_at = None;
        }
    })?;
    Ok(old)
}

/// [`set_state`] only while `key` is still as [`Statuses::seen`] showed it before a long check: a drain or a disable that came during the check wins, and the state it set is the error. Blocking.
pub fn set_state_if(
    dir: &Path,
    key: &LoginKey,
    seen: (LoginState, u64),
    state: LoginState,
    now: Timestamp,
) -> Result<Result<(), LoginState>, FoldError> {
    let _lock = lock(dir)?;
    let current = Statuses(read(dir)?.logins).seen(key);
    if current != seen {
        return Ok(Err(current.0));
    }
    change_locked(dir, key, |record| {
        record.changes = record.changes.saturating_add(1);
        if record.state != state {
            record.state = state;
            record.state_at = Some(now);
        }
    })?;
    Ok(Ok(()))
}

/// Records that the registration of `key` with the time `added_at` passed a check at `now`, and the identity the check saw, when it saw one. Blocking.
pub fn mark_verified(
    dir: &Path,
    key: &LoginKey,
    added_at: Timestamp,
    now: Timestamp,
    identity: Option<String>,
) -> Result<(), FoldError> {
    let _lock = lock(dir)?;
    change_locked(dir, key, |record| {
        record.verified_stamp = Some(added_at);
        record.verified_at = Some(now);
        if identity.is_some() {
            record.identity = identity;
        }
    })
}

/// Records the identity of a new sign-in of `key`, under the accounts lock the caller holds.
pub(super) fn set_identity_locked(
    dir: &Path,
    key: &LoginKey,
    identity: Option<String>,
) -> Result<(), FoldError> {
    change_locked(dir, key, |record| record.identity = identity)
}

/// The identity recorded for `key`. Blocking.
pub fn identity(dir: &Path, key: &LoginKey) -> Result<Option<String>, FoldError> {
    Ok(read(dir)?
        .logins
        .into_iter()
        .find(|record| record.key == *key)
        .and_then(|record| record.identity))
}

/// Forgets `key` when its login is removed, under the accounts lock the caller holds, so a login added later under the same name starts active and not verified.
pub(super) fn forget_locked(dir: &Path, key: &LoginKey) -> Result<(), FoldError> {
    let mut logins = read(dir)?;
    let before = logins.logins.len();
    logins.logins.retain(|record| record.key != *key);
    if logins.logins.len() == before {
        return Ok(());
    }
    write(dir, &logins)
}

/// The step that makes a disabled or draining login usable again, or moves its work to another login.
pub fn enable_step(name: &AccountName) -> String {
    format!(
        "run `fld account enable {name}` on the host once the login is safe to use, which checks it before fold uses it again, or select another login in Settings → Accounts"
    )
}

/// The host's key of the identity digests, in its own file beside `logins.json`: a digest without it cannot be matched with a guessed email, so a copy of `logins.json` alone shows no identity.
const IDENTITY_KEY_FILE: &str = "identity.key";

fn read_identity_key(dir: &Path) -> Result<Option<[u8; 32]>, FoldError> {
    match read_private(&dir.join(IDENTITY_KEY_FILE)).map_err(|error| io_error(&error))? {
        None => Ok(None),
        Some(bytes) => <[u8; 32]>::try_from(bytes.as_slice())
            .map(Some)
            .map_err(|_| accounts_io(io::ErrorKind::InvalidData)),
    }
}

/// The host's identity key, made under the accounts lock when there is none yet, so two sign-ins never digest with different keys. The caller holds no accounts lock. Blocking.
fn identity_key(dir: &Path) -> Result<[u8; 32], FoldError> {
    if let Some(key) = read_identity_key(dir)? {
        return Ok(key);
    }
    let _lock = lock(dir)?;
    if let Some(key) = read_identity_key(dir)? {
        return Ok(key);
    }
    let mut key = [0_u8; 32];
    getrandom::fill(&mut key).map_err(|_| {
        FoldError::new(
            fold_core::codes::INTERNAL_ERROR,
            "the system could not give random bytes",
        )
    })?;
    write_private_here(dir, IDENTITY_KEY_FILE, &key).map_err(|error| io_error(&error))?;
    Ok(key)
}

/// The keyed digest of the identity and billing scope that `claude auth status --json` names, `None` when it names neither. Blocking.
pub fn claude_identity(
    dir: &Path,
    email: Option<&str>,
    organization: Option<&str>,
) -> Result<Option<String>, FoldError> {
    if email.is_none() && organization.is_none() {
        return Ok(None);
    }
    let mut hasher = blake3::Hasher::new_keyed(&identity_key(dir)?);
    hasher.update(email.unwrap_or_default().as_bytes());
    hasher.update(b"\0");
    hasher.update(organization.unwrap_or_default().as_bytes());
    Ok(Some(hasher.finalize().to_hex().to_string()))
}

/// The identity digest of the answer of `claude auth status --json`, read from its `email` and `orgId` and dropped at once, so neither value reaches a log, a message or a file. Blocking.
pub fn claude_identity_of(dir: &Path, status: &[u8]) -> Result<Option<String>, FoldError> {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(status) else {
        return Ok(None);
    };
    claude_identity(dir, value["email"].as_str(), value["orgId"].as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> LoginKey {
        LoginKey::new(
            Runtime::Claude,
            fold_core::config::ANTHROPIC,
            &AccountName::parse(name).unwrap(),
        )
    }

    fn at(millis: i64) -> Timestamp {
        Timestamp::from_millis(millis).unwrap()
    }

    #[test]
    fn a_verification_covers_only_the_registration_it_checked() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("accounts");
        let work = key("work-a");
        assert_eq!(status(&dir, &work, at(1)).unwrap(), LoginStatus::default());
        mark_verified(&dir, &work, at(1), at(5), Some("d".repeat(64))).unwrap();
        let verified = status(&dir, &work, at(1)).unwrap();
        assert_eq!(verified.verified_at, Some(at(5)));
        assert_eq!(verified.identity.as_deref(), Some("d".repeat(64).as_str()));
        assert_eq!(
            status(&dir, &work, at(2)).unwrap().verified_at,
            None,
            "a new token is not verified"
        );
        assert_eq!(
            status(&dir, &key("work-b"), at(1)).unwrap().verified_at,
            None
        );
    }

    #[test]
    fn a_state_holds_until_it_is_changed_and_a_removal_forgets_it() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("accounts");
        let work = key("work-a");
        assert_eq!(gate(&dir, &work, false).unwrap(), Ok(()));
        assert_eq!(
            set_state(&dir, &work, LoginState::Disabled, at(3)).unwrap(),
            LoginState::Active
        );
        assert_eq!(gate(&dir, &work, true).unwrap(), Err(LoginState::Disabled));
        assert_eq!(status(&dir, &work, at(1)).unwrap().state_at, Some(at(3)));
        set_state(&dir, &work, LoginState::Draining, at(4)).unwrap();
        assert_eq!(gate(&dir, &work, true).unwrap(), Ok(()));
        assert_eq!(gate(&dir, &work, false).unwrap(), Err(LoginState::Draining));
        let _lock = lock(&dir).unwrap();
        forget_locked(&dir, &work).unwrap();
        assert_eq!(statuses(&dir).unwrap().state(&work), LoginState::Active);
    }

    #[test]
    fn an_enable_never_undoes_a_change_that_came_during_its_check() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("accounts");
        let work = key("work-a");
        set_state(&dir, &work, LoginState::Disabled, at(3)).unwrap();
        let seen = statuses(&dir).unwrap().seen(&work);
        assert_eq!(seen, (LoginState::Disabled, 1));
        set_state(&dir, &work, LoginState::Disabled, at(3)).unwrap();
        assert_eq!(
            set_state_if(&dir, &work, seen, LoginState::Active, at(6)).unwrap(),
            Err(LoginState::Disabled),
            "a disable again during the check, even in the same millisecond"
        );
        assert_eq!(statuses(&dir).unwrap().state(&work), LoginState::Disabled);
        let seen = statuses(&dir).unwrap().seen(&work);
        assert_eq!(
            set_state_if(&dir, &work, seen, LoginState::Active, at(7)).unwrap(),
            Ok(())
        );
        assert_eq!(status(&dir, &work, at(1)).unwrap().state_at, Some(at(7)));
        assert_eq!(statuses(&dir).unwrap().seen(&work), (LoginState::Active, 3));
        let fresh = key("work-b");
        let unset = statuses(&dir).unwrap().seen(&fresh);
        set_state(&dir, &fresh, LoginState::Draining, at(8)).unwrap();
        assert_eq!(
            set_state_if(&dir, &fresh, unset, LoginState::Active, at(9)).unwrap(),
            Err(LoginState::Draining),
            "a drain of a login with no record yet"
        );
    }

    #[test]
    fn the_enable_step_reads_as_a_step_for_a_person_and_for_an_agent() {
        use fold_core::policy::{Starter, account_step};
        let step = enable_step(&AccountName::parse("work-a").unwrap());
        assert!(
            account_step(&Starter::Human, &step)
                .starts_with("run `fld account enable work-a` on the host")
        );
        for agent in [Starter::MainAgent, Starter::ReviewLead] {
            assert!(
                account_step(&agent, &step)
                    .starts_with("ask a human to run `fld account enable work-a` on the host"),
                "{agent:?}"
            );
        }
    }

    #[test]
    fn a_broken_file_refuses_every_launch() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("accounts");
        write_private_here(&dir, FILE, b"not json").unwrap();
        assert!(gate(&dir, &key("work-a"), true).is_err());
    }

    #[test]
    fn an_identity_digest_is_keyed_by_the_host_and_names_the_scope() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("accounts");
        let one = claude_identity(&dir, Some("ana@example.com"), Some("org-1"))
            .unwrap()
            .unwrap();
        assert_eq!(one.len(), 64);
        let mut plain = blake3::Hasher::new();
        plain.update(b"ana@example.com\0org-1");
        assert_ne!(
            one,
            plain.finalize().to_hex().to_string(),
            "a guessed email alone does not give the digest"
        );
        let key = std::fs::read(dir.join(IDENTITY_KEY_FILE)).unwrap();
        assert_eq!(key.len(), 32);
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir.join(IDENTITY_KEY_FILE)), 0o600);
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(
            claude_identity(&dir, Some("ana@example.com"), Some("org-1"))
                .unwrap()
                .as_deref(),
            Some(one.as_str()),
            "the same key for every sign-in of the host"
        );
        assert_ne!(
            claude_identity(&dir, Some("ana@example.com"), Some("org-2")).unwrap(),
            Some(one.clone())
        );
        let other = temp.path().join("other");
        assert_ne!(
            claude_identity(&other, Some("ana@example.com"), Some("org-1")).unwrap(),
            Some(one.clone()),
            "another host's key gives another digest"
        );
        assert_eq!(claude_identity(&dir, None, None).unwrap(), None);
        assert_eq!(
            claude_identity_of(
                &dir,
                br#"{"loggedIn":true,"email":"ana@example.com","orgId":"org-1"}"#
            )
            .unwrap(),
            Some(one)
        );
        assert_eq!(claude_identity_of(&dir, b"not json").unwrap(), None);
        std::fs::write(dir.join(IDENTITY_KEY_FILE), b"short").unwrap();
        assert!(
            claude_identity(&dir, Some("ana@example.com"), None).is_err(),
            "a broken key is never replaced, which would lose every recorded identity"
        );
    }
}
