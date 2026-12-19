use std::fmt;

use serde::Deserialize;

use crate::services::agents::Launcher;
use crate::services::agents::environment::claude_output;

/// The oldest Claude Code that fold drives. It knows the Opus, Sonnet and Haiku 5.5 models that leads choose for workers (Haiku 5.5 from 2.1.293), sends a headless background subagent's permission request to `--permission-prompt-tool` instead of denying it (2.1.285), and attaches a subfolder's `AGENTS.md` when a file under it is @-mentioned (2.1.290). 2.1.299 fixes a headless session's MCP tool call that failed or ran twice when a background reconnect closed its connection, and the regression of 2.1.296 to 2.1.298 that ran an approved tool call twice when a message arrived as a session resumed after a restart. The headless wire format was probed on 2.1.301.
pub const MIN_CLAUDE_VERSION: ClaudeVersion = ClaudeVersion::new(2, 1, 299);

/// The oldest Claude Code that fold gives an advisor, through the `advisorModel` setting of the worker's settings file. 2.1.335, 2.1.336 and 2.1.337 accept the setting and the `--advisor` flag; no older version was probed, so an older one runs without an advisor.
pub const MIN_ADVISOR_VERSION: ClaudeVersion = ClaudeVersion::new(2, 1, 335);

/// Whether fold gives the workers of a Claude Code of `version` an advisor: only a version it knows, from [`MIN_ADVISOR_VERSION`]. An unknown version, such as one that `claude --version` did not give, runs without one, so a start never fails on an advisor that its Claude Code does not take.
pub fn advisor_supported(version: Option<ClaudeVersion>) -> bool {
    version.is_some_and(|version| version >= MIN_ADVISOR_VERSION)
}

/// The oldest Claude Code that fold passes `--effort`. 2.1.352 takes it under `-p` over the `effortLevel` of every settings source, and warns and runs at its default on a value it does not know; no older version was probed, so an older one runs at its own default.
pub const MIN_EFFORT_VERSION: ClaudeVersion = ClaudeVersion::new(2, 1, 352);

/// Whether fold passes the role's effort to a Claude Code of `version`: only a version it knows, from [`MIN_EFFORT_VERSION`]. Like the advisor, an unknown version runs without one, and the launch records no effort.
pub fn effort_supported(version: Option<ClaudeVersion>) -> bool {
    version.is_some_and(|version| version >= MIN_EFFORT_VERSION)
}

/// The variable that turns Claude Code's advisor tool off for its process.
pub const ADVISOR_OFF_ENV: &str = "CLAUDE_CODE_DISABLE_ADVISOR_TOOL";

/// Whether the worker environment `env` turns the advisor off, whatever the role's settings say: [`ADVISOR_OFF_ENV`] set to a value Claude Code reads as true.
pub fn advisor_off(env: &[(String, String)]) -> bool {
    env.iter()
        .rev()
        .find(|(key, _)| key == ADVISOR_OFF_ENV)
        .is_some_and(|(_, value)| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
}

/// The version of the launcher's `claude`, from `claude --version` run with the environment a worker gets; `None` when it is missing, does not start, does not end in time or prints no version fold can read.
pub async fn installed_version(launcher: &Launcher) -> Option<ClaudeVersion> {
    claude_output(launcher, &["--version"])
        .await
        .as_deref()
        .and_then(ClaudeVersion::parse)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClaudeVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl ClaudeVersion {
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// Reads the output of `claude --version`, such as `2.1.301 (Claude Code)`: the first word is the version, and a pre-release or build suffix after the patch number is ignored.
    pub fn parse(output: &str) -> Option<Self> {
        let word = output.split_whitespace().next()?;
        let word = word.strip_prefix('v').unwrap_or(word);
        let mut parts = word.splitn(3, '.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let rest = parts.next()?;
        let digits = rest
            .find(|c: char| !c.is_ascii_digit())
            .map_or(rest, |end| &rest[..end]);
        let patch = digits.parse().ok()?;
        Some(Self::new(major, minor, patch))
    }
}

impl fmt::Display for ClaudeVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// The part of `claude auth status --json` fold reads. The answer also names the account's email and organisation; they are never deserialized, so they cannot reach a log or a message.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AuthStatus {
    #[serde(rename = "loggedIn")]
    pub logged_in: bool,
    #[serde(rename = "authMethod", default)]
    pub auth_method: Option<String>,
}

impl AuthStatus {
    pub fn parse(output: &str) -> Option<Self> {
        serde_json::from_str(output.trim()).ok()
    }
}
