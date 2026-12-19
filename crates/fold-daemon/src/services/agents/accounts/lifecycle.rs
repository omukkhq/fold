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
    /// The registration time of the login that the latest verification covered: a new token or a new sign-in has a later one, so it is not verified until it is checked again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verified_stamp: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verified_at: Option<Timestamp>,
    /// BLAKE3 of the identity and billing scope that the latest sign-in showed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity: Option<String>,
}

impl Record {
    fn new(key: LoginKey) -> Self {
        Self {
            key,
            state: LoginState::Active,
            state_at: None,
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
        "after the provider-side check, run `fld account enable {name}` on the host, which verifies the login first, or select another login in Settings → Accounts"
    )
}

/// The digest of the identity and billing scope that `claude auth status --json` names, `None` when it names neither.
pub fn claude_identity(email: Option<&str>, organization: Option<&str>) -> Option<String> {
    if email.is_none() && organization.is_none() {
        return None;
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(email.unwrap_or_default().as_bytes());
    hasher.update(b"\0");
    hasher.update(organization.unwrap_or_default().as_bytes());
    Some(hasher.finalize().to_hex().to_string())
}

/// The identity digest of the answer of `claude auth status --json`, read from its `email` and `orgId` and dropped at once, so neither value reaches a log, a message or a file.
pub fn claude_identity_of(status: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(status.trim()).ok()?;
    claude_identity(value["email"].as_str(), value["orgId"].as_str())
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
    fn a_broken_file_refuses_every_launch() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("accounts");
        write_private_here(&dir, FILE, b"not json").unwrap();
        assert!(gate(&dir, &key("work-a"), true).is_err());
    }

    #[test]
    fn an_identity_digest_hides_the_email_and_names_the_scope() {
        let one = claude_identity(Some("ana@example.com"), Some("org-1")).unwrap();
        assert_eq!(one.len(), 64);
        assert!(!one.contains("ana"));
        assert_ne!(
            Some(one.clone()),
            claude_identity(Some("ana@example.com"), Some("org-2"))
        );
        assert_eq!(claude_identity(None, None), None);
        assert_eq!(
            claude_identity_of(r#"{"loggedIn":true,"email":"ana@example.com","orgId":"org-1"}"#),
            Some(one)
        );
        assert_eq!(claude_identity_of("not json"), None);
    }
}
