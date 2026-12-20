use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize};

use crate::error::{FoldError, codes};
use crate::time::Timestamp;

/// The environment variable that gives Claude Code a long-lived OAuth token of a subscription, made by `claude setup-token`. It ranks below `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_API_KEY`, `apiKeyHelper` and a cloud provider's variables, and above the login that `/login` stored.
pub const OAUTH_TOKEN_ENV: &str = "CLAUDE_CODE_OAUTH_TOKEN";

/// Set beside [`OAUTH_TOKEN_ENV`] when fold gave a process the token of an account, so a daemon that such a process starts drops both: the token belongs to the project of that session, never to every project of the daemon.
pub const ACCOUNT_ENV: &str = "FOLD_ACCOUNT";

/// The variables of a worker's environment that Claude Code takes before an account's token, so an account has no effect while one of them is set.
pub const OVERRIDING_ENV: [&str; 5] = [
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
];

/// A token from `claude setup-token` lasts one year, so fold names one that was added more than 11 months ago.
pub const OLD_TOKEN_AGE: Duration = Duration::from_secs(334 * 24 * 60 * 60);

/// The account that stands for Claude Code's own login, as `claude login` stored it on the host: first in every list while that login is there, and never holding a token of fold's. A project on it gives its workers no token, and a config without the key `account` means it.
pub const DEFAULT_ACCOUNT: &str = "default";

/// The name [`DEFAULT_ACCOUNT`] had before, which a config or a request may still hold; it reads as `default`.
const OLD_DEFAULT_ACCOUNT: &str = "system-default";

const MAX_ACCOUNT_NAME_LEN: usize = 32;
const MIN_TOKEN_LEN: usize = 20;
const MAX_TOKEN_LEN: usize = 1024;

/// The name of a Claude subscription that the host keeps a token of: 1 to 32 characters of `a-z`, `0-9`, `-` and `_`, starting with a letter or digit. A project names it in its config; the token itself stays in the host's data folder.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct AccountName(String);

impl AccountName {
    pub fn parse(text: &str) -> Result<Self, FoldError> {
        if text == OLD_DEFAULT_ACCOUNT {
            return Ok(Self::default_account());
        }
        let mut bytes = text.bytes();
        let valid = bytes
            .next()
            .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
            && text.len() <= MAX_ACCOUNT_NAME_LEN
            && bytes
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'));
        if valid {
            Ok(Self(text.to_owned()))
        } else {
            Err(FoldError::new(
                codes::INVALID_ACCOUNT_NAME,
                "an account name is 1 to 32 characters of a-z, 0-9, - and _, starting with a letter or digit",
            )
            .with_hint("choose a name such as work-a"))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// [`DEFAULT_ACCOUNT`], Claude Code's own login.
    pub fn default_account() -> Self {
        Self(DEFAULT_ACCOUNT.to_owned())
    }

    pub fn is_default(&self) -> bool {
        self.0 == DEFAULT_ACCOUNT
    }

    /// The account a choice of this name stores: `None` for [`DEFAULT_ACCOUNT`], which a config states by leaving the key out.
    pub fn stored(self) -> Option<Self> {
        (!self.is_default()).then_some(self)
    }

    /// Refuses [`DEFAULT_ACCOUNT`] for a change of the host's accounts: it holds no token, and nobody adds, updates or removes it.
    pub fn check_not_reserved(&self) -> Result<(), FoldError> {
        if self.is_default() {
            return Err(FoldError::new(
                codes::ACCOUNT_RESERVED,
                "default is Claude Code's own login, which fold keeps no token of; it cannot be added, updated or removed",
            )
            .with_hint("sign in with `claude auth login` to change that login, or add your token under another name, such as `fld account add work-a`")
            .with_details([("account", serde_json::json!(DEFAULT_ACCOUNT))]));
        }
        Ok(())
    }
}

impl fmt::Display for AccountName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for AccountName {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(|error| serde::de::Error::custom(error.message()))
    }
}

/// The token of an account. It has no `Display` and a redacted `Debug`, so no log line, error or answer holds it by formatting; only the start of a Claude Code process reads it.
#[derive(Clone, PartialEq, Eq)]
pub struct AccountToken(String);

impl AccountToken {
    /// The token as Claude Code takes it in [`OAUTH_TOKEN_ENV`].
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for AccountToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AccountToken(<redacted>)")
    }
}

/// Why a text is not a token, in the refusal's `reason` detail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenRefusal {
    Empty,
    SeveralLines,
    NotAToken,
}

impl TokenRefusal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::SeveralLines => "several_lines",
            Self::NotAToken => "not_a_token",
        }
    }
}

/// The token in `text`, as `claude setup-token` prints it and a person pastes it: surrounding whitespace and one final line break go, and what is left must be one word of 20 to 1024 visible ASCII characters. Claude Code documents no token format, so fold checks only this shape. The refusal never repeats the text.
pub fn check_token(text: &str) -> Result<AccountToken, FoldError> {
    let trimmed = text.trim();
    let refusal = if trimmed.is_empty() {
        Some(TokenRefusal::Empty)
    } else if trimmed.contains(['\n', '\r']) {
        Some(TokenRefusal::SeveralLines)
    } else if !(MIN_TOKEN_LEN..=MAX_TOKEN_LEN).contains(&trimmed.len())
        || !trimmed.bytes().all(|b| b.is_ascii_graphic())
    {
        Some(TokenRefusal::NotAToken)
    } else {
        None
    };
    match refusal {
        None => Ok(AccountToken(trimmed.to_owned())),
        Some(reason) => Err(token_refused(reason)),
    }
}

fn token_refused(reason: TokenRefusal) -> FoldError {
    let message = match reason {
        TokenRefusal::Empty => "fld account add read no token from its input",
        TokenRefusal::SeveralLines => "the input holds more than one line, and a token is one line",
        TokenRefusal::NotAToken => {
            "the input is not a token of claude setup-token: one word of 20 to 1024 visible characters"
        }
    };
    FoldError::new(codes::INVALID_ACCOUNT_TOKEN, message)
        .with_hint("run `claude setup-token`, then give its token on stdin, such as `fld account add work-a < token.txt`")
        .with_details([("reason", serde_json::json!(reason.as_str()))])
}

/// Whether a token added at `added_at` is older than [`OLD_TOKEN_AGE`] at `now`.
pub fn token_is_old(added_at: Timestamp, now: Timestamp) -> bool {
    now.duration_since(added_at)
        .is_some_and(|age| age > OLD_TOKEN_AGE)
}

/// The account a process runs with: its name and when its token was added, so a token given again counts as another account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountStamp {
    pub name: AccountName,
    pub added_at: Timestamp,
}

/// The prompt of the one small turn with which `fld account add` and `update` check a new token: an answer of the model shows that the API takes the token.
pub const TOKEN_CHECK_PROMPT: &str = "Reply with the word ok.";

/// The longest that check waits for its turn.
pub const TOKEN_CHECK_TIMEOUT: Duration = Duration::from_secs(60);

/// The result of the check's turn as Claude Code's `--output-format json` gives it: whether it is an error, its text, whether any token of the turn reached the model, and whether its structured fields name a refused login (see [`crate::turn_waits::is_refused_login`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenCheckRun {
    pub is_error: bool,
    pub text: Option<String>,
    pub reached_model: bool,
    pub refused_login: bool,
}

/// What the check's turn showed of a new token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenCheck {
    /// The model answered the turn.
    Works,
    /// The API refused the token: the turn reached no model and Claude Code's text is a refused login, as a worker's turn that waits for a working login ends.
    Rejected,
    /// fold could not tell now, and stores the token with a warning.
    Unchecked(Unchecked),
}

/// Why the check could not tell whether the API takes a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unchecked {
    /// Claude Code could not reach the model.
    Network,
    /// The account reached a usage limit, so the API took the token but the turn did not run.
    UsageLimit,
    /// No `claude` program was found to run.
    NotFound,
    /// The turn did not end within [`TOKEN_CHECK_TIMEOUT`].
    Timeout,
    /// Claude Code ended the turn without an answer of the model, with a message that is no refused login, no network and no usage limit, such as a 403 or an overloaded API.
    Error,
    /// `claude` ran but gave no result that fold reads.
    NoAnswer,
}

impl Unchecked {
    /// Why fold could not check the token, after `fold could not check the token now: `.
    pub fn words(self) -> &'static str {
        match self {
            Self::Network => "Claude Code could not reach the model",
            Self::UsageLimit => "the account is at a usage limit",
            Self::NotFound => "fold found no `claude` program on the PATH",
            Self::Timeout => "the turn did not end within 60 seconds",
            Self::Error => {
                "Claude Code ended the turn without an answer of the model, with an error that fold does not know"
            }
            Self::NoAnswer => "claude gave no result that fold reads",
        }
    }

    /// What the person can do next about the stored token of `name`.
    pub fn hint(self, name: &AccountName) -> String {
        let again = format!("`fld account update {name}` with the same token checks it again");
        match self {
            Self::Network => format!("check the internet connection of this host; {again}"),
            Self::UsageLimit => format!(
                "a usage limit comes only for a token that the API takes, and a worker on {name} waits for the reset"
            ),
            Self::NotFound => {
                format!("install Claude Code, or put the folder of `claude` on the PATH; {again}")
            }
            Self::Timeout => again,
            Self::Error => format!(
                "run `claude -p` with the token in CLAUDE_CODE_OAUTH_TOKEN to see Claude Code's message; {again}"
            ),
            Self::NoAnswer => format!("check that `claude --version` runs; {again}"),
        }
    }
}

/// Reads the check's turn, `None` when Claude Code gave no result. Only positive evidence decides: a refused login, by the result's structured fields or else by its text, rejects the token, and only a turn that ended well and reached the model shows that it works; anything else leaves it unchecked, so a host where `claude` cannot run still keeps the token.
pub fn token_check(run: Option<&TokenCheckRun>) -> TokenCheck {
    let Some(run) = run else {
        return TokenCheck::Unchecked(Unchecked::NoAnswer);
    };
    if run.refused_login && !run.reached_model {
        return TokenCheck::Rejected;
    }
    let wait = run
        .text
        .as_deref()
        .and_then(crate::turn_errors::error_text)
        .as_deref()
        .and_then(crate::turn_waits::turn_wait);
    match wait {
        _ if !run.is_error && run.reached_model => TokenCheck::Works,
        Some(_) if run.reached_model => TokenCheck::Unchecked(Unchecked::Error),
        Some(crate::turn_waits::TurnWait::Login) => TokenCheck::Rejected,
        Some(crate::turn_waits::TurnWait::Network) => TokenCheck::Unchecked(Unchecked::Network),
        Some(crate::turn_waits::TurnWait::UsageLimit { .. }) => {
            TokenCheck::Unchecked(Unchecked::UsageLimit)
        }
        None if run.text.is_none() && !run.is_error => TokenCheck::Unchecked(Unchecked::NoAnswer),
        None => TokenCheck::Unchecked(Unchecked::Error),
    }
}

/// The refusal of a new token of the account `name` that the API refused in the check's turn. Nothing was stored; `update` says whether the token was to replace the account's token, which stays.
pub fn token_rejected(name: &AccountName, update: bool) -> FoldError {
    let (command, kept) = if update {
        ("update", format!("the account {name} keeps its token"))
    } else {
        ("add", "fold stored nothing".to_owned())
    };
    FoldError::new(
        codes::ACCOUNT_TOKEN_REJECTED,
        format!("Claude Code's login with the new token of {name} was refused; {kept}"),
    )
    .with_hint(format!(
        "run `claude setup-token` for a new token, then `fld account {command} {name}` with it on stdin"
    ))
    .with_details([("account", serde_json::json!(name.as_str()))])
}

/// Where one managed agent stands after a person selected another account for its provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchOutcome {
    /// The agent runs on another login and moves at its next safe boundary, or waits for a login it can bind.
    Pending,
    /// The agent's latest launch bound the selected account; it moved, though an idle lead with no work keeps no process.
    Applied,
    /// The agent failed after the selection before it moved to the selected account, and needs a retry.
    Failed,
}

/// What a selection achieved over all agents it affects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchResult {
    Pending,
    Applied,
    /// Some agents moved to the selected account and some failed: the previous selection no longer holds for the provider, and only the failures need a retry.
    PartiallyApplied,
    Failed,
}

/// The latest launch of an agent in its session on the provider of a selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwitchLaunch<'a> {
    /// The account the launch bound.
    pub account: &'a AccountName,
    /// A turn of the launch succeeded, so the provider took work on its login.
    pub proven: bool,
}

/// The outcome of one agent of the provider, read from its state, the time it stopped or failed, its failure reason and its latest launch in its session; `None` for an agent the selection no longer concerns: one that is stopping or stopped, one that failed before the selection, and one that failed after it moved. An agent moved once a launch on the selected account ran a successful turn, or once it failed for a cause outside the login, such as its fold MCP server ([`crate::roles::needs_restart`]): a launch that bound the selected login and failed before any turn succeeded is a failed activation, as a rejected login exits.
pub fn switch_outcome(
    state: crate::WorkerState,
    stopped_at: Option<Timestamp>,
    failed_reason: Option<&str>,
    launch: Option<SwitchLaunch<'_>>,
    selected: &AccountName,
    selected_at: Timestamp,
) -> Option<SwitchOutcome> {
    use crate::WorkerState as S;
    let on_selected = launch.filter(|launch| launch.account == selected);
    match state {
        S::Stopping | S::Stopped => None,
        S::Failed => {
            let moved = on_selected.is_some_and(|launch| {
                launch.proven || failed_reason.is_some_and(crate::roles::needs_restart)
            });
            (!moved && stopped_at.is_some_and(|at| at >= selected_at))
                .then_some(SwitchOutcome::Failed)
        }
        S::Starting | S::Idle | S::Working if on_selected.is_some() => Some(SwitchOutcome::Applied),
        S::Starting | S::Idle | S::Working => Some(SwitchOutcome::Pending),
    }
}

/// The result of the outcomes of every agent a selection concerns; a selection that concerns none is applied.
pub fn switch_result(outcomes: impl IntoIterator<Item = SwitchOutcome>) -> SwitchResult {
    let (mut pending, mut applied, mut failed) = (false, false, false);
    for outcome in outcomes {
        match outcome {
            SwitchOutcome::Pending => pending = true,
            SwitchOutcome::Applied => applied = true,
            SwitchOutcome::Failed => failed = true,
        }
    }
    match (failed, applied, pending) {
        (true, true, _) => SwitchResult::PartiallyApplied,
        (true, false, _) => SwitchResult::Failed,
        (false, _, true) => SwitchResult::Pending,
        (false, _, false) => SwitchResult::Applied,
    }
}

/// Where a host login stands for new work. A login is active until the host operator drains or disables it; neither state ends by itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginState {
    #[default]
    Active,
    /// No new binding: an agent whose session already runs on the login keeps it until its work ends, and nothing new starts on it.
    Draining,
    /// No call at all: the agents on the login wait without a process, and only an explicit enable after a new verification uses it again.
    Disabled,
}

impl LoginState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Draining => "draining",
            Self::Disabled => "disabled",
        }
    }
}

/// Whether a launch may bind a login in `state`. `bound_before` is whether the agent's session already ran on this login, which a drain lets go on. A refusal names the state, and the launch waits for a login instead of using another one.
pub fn login_gate(state: LoginState, bound_before: bool) -> Result<(), LoginState> {
    match state {
        LoginState::Active => Ok(()),
        LoginState::Draining if bound_before => Ok(()),
        LoginState::Draining | LoginState::Disabled => Err(state),
    }
}

/// The refusal of a login that a drain or a disable keeps from new work. `step` is the step that fixes it for whoever was refused (see [`crate::policy::account_step`]).
pub fn login_refused(
    state: LoginState,
    provider: &str,
    name: &AccountName,
    step: &str,
) -> FoldError {
    let (code, message) = match state {
        LoginState::Disabled => (
            codes::ACCOUNT_DISABLED,
            format!("the {provider} login {name} is disabled: fold makes no call with it"),
        ),
        LoginState::Draining | LoginState::Active => (
            codes::ACCOUNT_DRAINING,
            format!("the {provider} login {name} is draining: nothing new starts on it"),
        ),
    };
    FoldError::new(code, message).with_hint(step).with_details([
        ("account", serde_json::json!(name.as_str())),
        ("provider", serde_json::json!(provider)),
        ("state", serde_json::json!(state.as_str())),
    ])
}

/// What a new sign-in showed of the identity behind a login, compared with the identity fold recorded for it. Both sides are digests, never an email or an account id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityCheck {
    Same,
    /// The new sign-in belongs to another identity or billing scope.
    Different,
    /// One side has no identity, as for a login registered before fold recorded identities: fold cannot show that it is the same one.
    Unknown,
}

pub fn identity_check(recorded: Option<&str>, signed_in: Option<&str>) -> IdentityCheck {
    match (recorded, signed_in) {
        (Some(old), Some(new)) if old == new => IdentityCheck::Same,
        (Some(_), Some(_)) => IdentityCheck::Different,
        _ => IdentityCheck::Unknown,
    }
}

/// The refusal of a new sign-in of `name` whose identity fold cannot match with the recorded one. Nothing changed: the running agents keep the old login.
pub fn identity_changed(check: IdentityCheck, provider: &str, name: &AccountName) -> FoldError {
    let message = match check {
        IdentityCheck::Different => format!(
            "the new sign-in of the {provider} login {name} belongs to a different identity or billing scope; fold kept the old login"
        ),
        IdentityCheck::Same | IdentityCheck::Unknown => format!(
            "fold cannot show that the new sign-in of the {provider} login {name} is the same identity; fold kept the old login"
        ),
    };
    FoldError::new(codes::ACCOUNT_IDENTITY_CHANGED, message)
        .with_hint(format!(
            "sign in with the same identity again, or confirm the other identity with `fld account login {name} --again --accept-new-identity`; the agents on {name} then start new sessions"
        ))
        .with_details([("account", serde_json::json!(name.as_str()))])
}

/// The agents of one project that depend on a login.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginUse {
    pub project: String,
    /// Agents whose live process runs on the login.
    pub running: Vec<String>,
    /// Agents without a process that wait for the login.
    pub waiting: Vec<String>,
    /// Queued worker starts that will bind the login when they start.
    pub starts: Vec<String>,
}

impl LoginUse {
    pub fn is_empty(&self) -> bool {
        self.running.is_empty() && self.waiting.is_empty() && self.starts.is_empty()
    }
}

/// The refusal of the removal of a login while agents run on it or wait for it, which lists them. `step` is the step that frees the login for whoever was refused (see [`crate::policy::account_step`]).
pub fn removal_refused(
    provider: &str,
    name: &AccountName,
    uses: &[LoginUse],
    step: &str,
) -> FoldError {
    let mut parts = Vec::new();
    for found in uses.iter().filter(|found| !found.is_empty()) {
        let mut agents = Vec::new();
        if !found.running.is_empty() {
            agents.push(format!("running {}", found.running.join(", ")));
        }
        if !found.waiting.is_empty() {
            agents.push(format!("waiting {}", found.waiting.join(", ")));
        }
        if !found.starts.is_empty() {
            agents.push(format!("queued starts {}", found.starts.join(", ")));
        }
        parts.push(format!("{}: {}", found.project, agents.join("; ")));
    }
    FoldError::new(
        codes::ACCOUNT_IN_USE,
        format!(
            "agents use the {provider} login {name}: {}",
            parts.join(" | ")
        ),
    )
    .with_hint(step)
    .with_details([
        ("account", serde_json::json!(name.as_str())),
        ("uses", serde_json::json!(uses)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "sk-ant-oat01-abcdefghijklmnopqrstuvwxyz0123456789";

    #[test]
    fn a_name_follows_the_agent_name_pattern() {
        for good in ["work-a", "b", "0x", "a_b-c", &"a".repeat(32)] {
            assert_eq!(AccountName::parse(good).unwrap().as_str(), good);
        }
        for bad in ["", "-a", "Work", "a b", "a.b", &"a".repeat(33), "ä"] {
            let error = AccountName::parse(bad).unwrap_err();
            assert_eq!(error.code(), codes::INVALID_ACCOUNT_NAME);
            assert!(error.hint().is_some());
        }
        let parsed: AccountName = serde_json::from_str("\"work-a\"").unwrap();
        assert_eq!(parsed.to_string(), "work-a");
        assert!(serde_json::from_str::<AccountName>("\"Work\"").is_err());
    }

    #[test]
    fn default_is_a_name_that_stores_as_none_and_is_reserved() {
        let default = AccountName::parse(DEFAULT_ACCOUNT).unwrap();
        assert_eq!(default, AccountName::default_account());
        assert!(default.is_default());
        assert_eq!(
            AccountName::parse("system-default").unwrap(),
            default,
            "the old name reads as default"
        );
        assert_eq!(default.clone().stored(), None);
        let refused = default.check_not_reserved().unwrap_err();
        assert_eq!(refused.code(), codes::ACCOUNT_RESERVED);
        assert!(refused.hint().unwrap().contains("fld account add"));
        let work = AccountName::parse("work-a").unwrap();
        assert_eq!(work.clone().stored(), Some(work.clone()));
        assert!(work.check_not_reserved().is_ok());
    }

    #[test]
    fn a_token_is_one_word_and_a_refusal_never_repeats_it() {
        let token = check_token(&format!("  {TOKEN}\n")).unwrap();
        assert!(token.expose() == TOKEN);
        assert_eq!(format!("{token:?}"), "AccountToken(<redacted>)");
        for (text, reason) in [
            ("", "empty"),
            (" \n\n", "empty"),
            (
                "sk-ant-oat01-aaaaaaaaaaaaaaaa\nsk-ant-oat01-bbbbbbbbbbbbbbbb",
                "several_lines",
            ),
            ("short", "not_a_token"),
            ("sk-ant-oat01 aaaaaaaaaaaaaaaaaaaaaaaa", "not_a_token"),
            ("sk-ant-oat01-ääääääääääääääääää", "not_a_token"),
        ] {
            let error = check_token(text).unwrap_err();
            assert_eq!(error.code(), codes::INVALID_ACCOUNT_TOKEN);
            assert_eq!(error.details().unwrap()["reason"], reason, "{text:?}");
            assert!(error.hint().unwrap().contains("claude setup-token"));
            if !text.trim().is_empty() {
                assert!(!error.message().contains(text.trim()));
            }
        }
        assert!(check_token(&"a".repeat(1025)).is_err());
        assert!(check_token(&"a".repeat(1024)).is_ok());
    }

    #[test]
    fn a_token_is_old_after_eleven_months() {
        let added = Timestamp::from_millis(1_700_000_000_000).unwrap();
        let day = Duration::from_secs(24 * 60 * 60);
        assert!(!token_is_old(added, added));
        assert!(!token_is_old(added, added.checked_add(day * 334).unwrap()));
        assert!(token_is_old(
            added,
            added
                .checked_add(day * 334 + Duration::from_millis(1))
                .unwrap()
        ));
        assert!(!token_is_old(added, added.checked_sub(day).unwrap()));
    }

    fn run(is_error: bool, text: &str, reached_model: bool) -> TokenCheckRun {
        TokenCheckRun {
            is_error,
            text: Some(text.to_owned()),
            reached_model,
            refused_login: false,
        }
    }

    #[test]
    fn only_a_refused_login_rejects_a_token_and_only_an_answer_shows_it_works() {
        assert_eq!(
            token_check(Some(&run(false, "ok", true))),
            TokenCheck::Works
        );
        for refused in [
            "Invalid API key · Please run /login",
            "API Error: 401 Invalid authentication credentials",
            "Failed to authenticate: OAuth token revoked",
            "OAuth token has expired. Please obtain a new token or refresh your existing token.",
            "Failed to authenticate. API Error: 401 OAuth access token is invalid.",
        ] {
            assert_eq!(
                token_check(Some(&run(true, refused, false))),
                TokenCheck::Rejected,
                "{refused}"
            );
        }
        assert_eq!(
            token_check(Some(&run(
                true,
                "API Error: Can't reach the API server",
                false
            ))),
            TokenCheck::Unchecked(Unchecked::Network)
        );
        assert_eq!(
            token_check(Some(&run(true, "You've hit your weekly limit", false))),
            TokenCheck::Unchecked(Unchecked::UsageLimit)
        );
        for unclear in [
            run(true, "API Error: 529 Overloaded", false),
            run(true, "API Error: 403 forbidden", false),
            run(true, "Invalid API key", true),
            run(false, "ok", false),
            TokenCheckRun {
                is_error: true,
                text: None,
                reached_model: false,
                refused_login: false,
            },
        ] {
            assert_eq!(
                token_check(Some(&unclear)),
                TokenCheck::Unchecked(Unchecked::Error),
                "{unclear:?}"
            );
        }
        let silent = TokenCheckRun {
            is_error: false,
            text: None,
            reached_model: false,
            refused_login: false,
        };
        assert_eq!(
            token_check(Some(&silent)),
            TokenCheck::Unchecked(Unchecked::NoAnswer)
        );
        assert_eq!(
            token_check(None),
            TokenCheck::Unchecked(Unchecked::NoAnswer)
        );
        let structured = TokenCheckRun {
            refused_login: true,
            ..run(true, "a wording fold does not know", false)
        };
        assert_eq!(token_check(Some(&structured)), TokenCheck::Rejected);
        let name = AccountName::parse("work-a").unwrap();
        for why in [
            Unchecked::Network,
            Unchecked::UsageLimit,
            Unchecked::NotFound,
            Unchecked::Timeout,
            Unchecked::Error,
            Unchecked::NoAnswer,
        ] {
            assert!(!why.words().is_empty());
            let hint = why.hint(&name);
            assert!(hint.contains("work-a"), "{why:?}: {hint}");
            if why != Unchecked::UsageLimit {
                assert!(
                    hint.contains("`fld account update work-a`"),
                    "{why:?}: {hint}"
                );
            }
        }
        assert!(
            Unchecked::Timeout
                .words()
                .contains(&TOKEN_CHECK_TIMEOUT.as_secs().to_string())
        );
    }

    #[test]
    fn a_rejected_token_names_the_account_and_the_command_that_gives_a_new_one() {
        let name = AccountName::parse("work-a").unwrap();
        let added = token_rejected(&name, false);
        assert_eq!(added.code(), codes::ACCOUNT_TOKEN_REJECTED);
        assert!(added.message().contains("fold stored nothing"));
        assert!(added.hint().unwrap().contains("`fld account add work-a`"));
        let updated = token_rejected(&name, true);
        assert!(updated.message().contains("keeps its token"));
        assert!(
            updated
                .hint()
                .unwrap()
                .contains("`fld account update work-a`")
        );
        assert_eq!(updated.details().unwrap()["account"], "work-a");
    }

    #[test]
    fn an_agent_is_applied_once_its_latest_launch_bound_the_selection() {
        use crate::WorkerState as S;
        let (a, b) = (
            AccountName::parse("work-a").unwrap(),
            AccountName::parse("work-b").unwrap(),
        );
        let on = |account, proven| Some(SwitchLaunch { account, proven });
        let at = Timestamp::from_millis(1_000).unwrap();
        let before = Some(Timestamp::from_millis(999).unwrap());
        let after = Some(at);
        for state in [S::Starting, S::Idle, S::Working] {
            for proven in [false, true] {
                assert_eq!(
                    switch_outcome(state, None, None, on(&b, proven), &b, at),
                    Some(SwitchOutcome::Applied)
                );
                assert_eq!(
                    switch_outcome(state, None, None, on(&a, proven), &b, at),
                    Some(SwitchOutcome::Pending)
                );
            }
            assert_eq!(
                switch_outcome(state, None, None, None, &b, at),
                Some(SwitchOutcome::Pending)
            );
        }
        let failed =
            |reason, launch| switch_outcome(S::Failed, after, Some(reason), launch, &b, at);
        assert_eq!(failed("spawn", on(&a, true)), Some(SwitchOutcome::Failed));
        assert_eq!(failed("spawn", None), Some(SwitchOutcome::Failed));
        assert_eq!(
            failed("exited", on(&b, false)),
            Some(SwitchOutcome::Failed),
            "the selected login was rejected before any turn"
        );
        assert_eq!(
            failed(crate::roles::MCP_UNAVAILABLE, on(&a, false)),
            Some(SwitchOutcome::Failed),
            "it never reached the selected login"
        );
        assert_eq!(
            failed("exited", on(&b, true)),
            None,
            "it failed after a turn on the selected login"
        );
        assert_eq!(
            failed(crate::roles::MCP_UNAVAILABLE, on(&b, false)),
            None,
            "its fold MCP server failed, not the login"
        );
        assert_eq!(
            switch_outcome(S::Failed, before, Some("exited"), None, &b, at),
            None
        );
        assert_eq!(switch_outcome(S::Failed, None, None, None, &b, at), None);
        assert_eq!(switch_outcome(S::Stopped, after, None, None, &b, at), None);
        assert_eq!(
            switch_outcome(S::Stopping, None, None, on(&a, true), &b, at),
            None
        );
    }

    #[test]
    fn a_failure_beside_a_move_is_a_partial_result() {
        use SwitchOutcome::{Applied, Failed, Pending};
        assert_eq!(switch_result([]), SwitchResult::Applied);
        assert_eq!(switch_result([Applied, Applied]), SwitchResult::Applied);
        assert_eq!(switch_result([Applied, Pending]), SwitchResult::Pending);
        assert_eq!(
            switch_result([Applied, Failed]),
            SwitchResult::PartiallyApplied
        );
        assert_eq!(
            switch_result([Pending, Failed, Applied]),
            SwitchResult::PartiallyApplied
        );
        assert_eq!(switch_result([Failed, Pending]), SwitchResult::Failed);
    }

    #[test]
    fn a_drain_keeps_only_bound_sessions_and_a_disable_keeps_none() {
        assert_eq!(login_gate(LoginState::Active, false), Ok(()));
        assert_eq!(login_gate(LoginState::Draining, true), Ok(()));
        assert_eq!(
            login_gate(LoginState::Draining, false),
            Err(LoginState::Draining)
        );
        for bound in [false, true] {
            assert_eq!(
                login_gate(LoginState::Disabled, bound),
                Err(LoginState::Disabled)
            );
        }
        let name = AccountName::parse("work-a").unwrap();
        let disabled = login_refused(LoginState::Disabled, "anthropic", &name, "enable it");
        assert_eq!(disabled.code(), codes::ACCOUNT_DISABLED);
        assert_eq!(disabled.hint(), Some("enable it"));
        assert_eq!(disabled.details().unwrap()["state"], "disabled");
        assert_eq!(
            login_refused(LoginState::Draining, "anthropic", &name, "x").code(),
            codes::ACCOUNT_DRAINING
        );
        assert_eq!(
            serde_json::to_value(LoginState::Draining).unwrap(),
            "draining"
        );
    }

    #[test]
    fn only_two_equal_digests_are_the_same_identity() {
        assert_eq!(identity_check(Some("a"), Some("a")), IdentityCheck::Same);
        assert_eq!(
            identity_check(Some("a"), Some("b")),
            IdentityCheck::Different
        );
        for (old, new) in [(None, Some("a")), (Some("a"), None), (None, None)] {
            assert_eq!(identity_check(old, new), IdentityCheck::Unknown);
        }
        let name = AccountName::parse("work-a").unwrap();
        let refused = identity_changed(IdentityCheck::Different, "anthropic", &name);
        assert_eq!(refused.code(), codes::ACCOUNT_IDENTITY_CHANGED);
        assert!(refused.message().contains("different identity"));
        assert!(refused.hint().unwrap().contains("--accept-new-identity"));
        assert!(
            identity_changed(IdentityCheck::Unknown, "anthropic", &name)
                .message()
                .contains("cannot show")
        );
    }

    #[test]
    fn a_removal_refusal_lists_each_project_that_uses_the_login() {
        let name = AccountName::parse("work-a").unwrap();
        let uses = [
            LoginUse {
                project: "demo".to_owned(),
                running: vec!["web-lead".to_owned()],
                waiting: vec!["web-worker".to_owned()],
                starts: vec!["reviewer".to_owned()],
            },
            LoginUse {
                project: "idle".to_owned(),
                ..LoginUse::default()
            },
        ];
        let refused = removal_refused("anthropic", &name, &uses, "drain it first");
        assert_eq!(refused.code(), codes::ACCOUNT_IN_USE);
        assert_eq!(
            refused.message(),
            "agents use the anthropic login work-a: demo: running web-lead; waiting web-worker; queued starts reviewer"
        );
        assert_eq!(refused.hint(), Some("drain it first"));
        assert!(uses[1].is_empty());
    }
}
