use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::agents::accounts::AccountName;
use crate::agents::effort::Effort;
use crate::agents::roles::{
    CacheTtl, HandoffAt, Role, WorkerLimits, is_command_word as plain_word,
};
use crate::error::{FoldError, codes};

/// The commented file `fld init` writes to `.fold/config.toml`. Every value line is commented out and holds the default.
pub const CONFIG_TEMPLATE: &str = include_str!("config_template.toml");

/// The per-project settings of `.fold/config.toml`. Every key is optional in the file and a value of 0 is refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectConfig {
    pub lease_minutes: u64,
    pub debounce_ms: u64,
    pub rescan_seconds: u64,
    pub auto_checkpoint_quiet_seconds: u64,
    pub auto_checkpoints_kept: u64,
    pub max_file_bytes: u64,
    pub stall_minutes: u64,
    pub closed_workspace_days: u64,
    /// The days after an agent's last use of a session past which `fld gc` removes the session's files from the folders fold owns.
    pub session_days: u64,
    /// The minutes a new request in an area waits for a claim before fold tells the main agent and every area lead of it.
    pub request_escalate_minutes: u64,
    /// The minutes a worker's permission question waits for a person before fold denies the call and tells the worker's lead.
    pub permission_wait_minutes: u64,
    pub git: GitConfig,
    /// The remote Git repositories by name, as `[remotes.<name>]` sections.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub remotes: BTreeMap<String, RemoteConfig>,
    pub integration: IntegrationConfig,
    pub review: ReviewConfig,
    pub workers: WorkersConfig,
    pub main: MainConfig,
    /// The settings of each worker role by role name, as `[roles.<role>]` sections; a role without one takes its defaults.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub roles: BTreeMap<String, RoleConfig>,
    /// The Claude subscription for Claude Code workers and `fld claude`; a missing key, `default` and `system-default` all select Claude Code's own login.
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "stored_account"
    )]
    pub account: Option<AccountName>,
    /// The login of each other provider an omp role reaches, by omp's provider id, as the `[accounts]` section. A provider without an entry, or with `default`, uses omp's own login for that provider. Anthropic is always `account`, which both Claude Code and omp use.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub accounts: BTreeMap<String, AccountName>,
    /// The rules every Claude Code worker gets as `permissions.deny`, before the lists of its areas; each passes [`crate::roles::check_deny_rules`].
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deny_commands: Vec<String>,
}

/// The `[workers]` section: how many short-lived workers of each role fold runs at once, and optionally how many task workers in one area. The leads are outside these limits. A limit of 0 lets no worker of its role start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkersConfig {
    pub task_worker: u64,
    pub reviewer: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_per_area: Option<u64>,
}

impl Default for WorkersConfig {
    fn default() -> Self {
        Self {
            task_worker: 4,
            reviewer: 3,
            max_per_area: None,
        }
    }
}

impl WorkersConfig {
    pub fn limits(self) -> WorkerLimits {
        WorkerLimits {
            task_worker: self.task_worker,
            reviewer: self.reviewer,
            max_per_area: self.max_per_area,
        }
    }
}

/// The provider of every Claude Code model and of the project's `account`. omp names it the same way.
pub const ANTHROPIC: &str = "anthropic";

/// Whether `text` can be a provider id as omp names one, such as `anthropic` or `openai-codex`. fold keeps no list of providers: which ones a role can reach is what omp lists for a login on the host.
pub fn is_provider(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && text.bytes().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'-' | b'_')
        })
}

/// The provider of an omp model `provider/id`, the part before the first `/`; `None` when the model has another form.
pub fn omp_provider(model: &str) -> Option<&str> {
    omp_model(model)
        .then(|| model.split_once('/').map(|(provider, _)| provider))
        .flatten()
}

crate::tasks::define_names!(
    #[derive(
        Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
    )]
    #[serde(rename_all = "lowercase")]
    pub enum Runtime {
        #[default]
        Claude = "claude",
        Omp = "omp",
    }
);

impl std::str::FromStr for Runtime {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text).ok_or("runtime must be \"claude\" or \"omp\"")
    }
}

impl Runtime {
    /// The harness's name for people.
    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Omp => "omp",
        }
    }

    /// Whether a worker of `role` can run on this runtime. Every gate of a runtime by role reads this one answer, the config check, the Settings choices and the API, so a role moves to omp by changing it alone once its seat works.
    pub fn supports(self, role: Role) -> bool {
        match self {
            Self::Claude => true,
            Self::Omp => match role {
                Role::Reviewer => true,
                Role::TaskWorker | Role::AreaLead | Role::ReviewLead | Role::Main => false,
            },
        }
    }

    /// The provider whose account a launch of `model` on this runtime uses: Anthropic for every Claude Code model, the selector's provider for omp. `None` for an omp role without a model of the `provider/id` form.
    pub fn provider_of(self, model: Option<&str>) -> Option<&str> {
        match self {
            Self::Claude => Some(ANTHROPIC),
            Self::Omp => model.and_then(omp_provider),
        }
    }

    /// The model's form, not proof of access. The daemon requires its development launcher for the seed model.
    pub fn accepts_model(self, model: &str) -> bool {
        match self {
            Self::Omp => omp_model(model),
            Self::Claude => claude_model(model),
        }
    }

    /// Whether a launch may run `model`. A Claude Code worker keeps the custom gateway aliases that a legacy role, a task or a request can name, but never a model that names another provider.
    pub fn admits_model(self, model: &str) -> bool {
        match self {
            Self::Omp => omp_model(model),
            Self::Claude => {
                claude_model(model)
                    || (plain_word(model)
                        && !model.contains('/')
                        && !model.eq_ignore_ascii_case("astra")
                        && !model.eq_ignore_ascii_case("gpt-6.3-astra"))
            }
        }
    }

    /// Check every pin before applying model precedence. A compatible request must not hide a task or area pinned to another provider.
    pub fn check_models<'a>(
        self,
        role: Role,
        model: Option<&str>,
        overrides: impl IntoIterator<Item = Option<&'a str>>,
    ) -> Result<(), FoldError> {
        self.check_with(role, model, overrides, Self::accepts_model)
    }

    /// [`Self::check_models`] for a start or launch, by [`Self::admits_model`]: a stored selection that the project could name before stays usable, while a model of another provider is still refused.
    pub fn check_launch_models<'a>(
        self,
        role: Role,
        model: Option<&str>,
        overrides: impl IntoIterator<Item = Option<&'a str>>,
    ) -> Result<(), FoldError> {
        self.check_with(role, model, overrides, Self::admits_model)
    }

    fn check_with<'a>(
        self,
        role: Role,
        model: Option<&str>,
        overrides: impl IntoIterator<Item = Option<&'a str>>,
        allowed: fn(Self, &str) -> bool,
    ) -> Result<(), FoldError> {
        if !self.supports(role) {
            return Err(refused(
                &format!("roles.{role}.runtime"),
                "must be \"claude\"; only a reviewer can run with omp",
            ));
        }
        let problem = match self {
            Self::Claude => "must be a Claude Code model name or alias such as sonnet",
            Self::Omp => {
                "must be a model that omp lists, as provider/id such as \"anthropic/claude-sonnet-5-5\""
            }
        };
        if !model.map_or(self == Self::Claude, |name| allowed(self, name)) {
            return Err(refused(&format!("roles.{role}.model"), problem));
        }
        if overrides
            .into_iter()
            .flatten()
            .any(|name| !allowed(self, name))
        {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                format!("a model override for {role} {problem}"),
            )
            .with_hint("remove or change the incompatible model on the request, task or area before starting the worker"));
        }
        Ok(())
    }
}

/// A `provider/id` model as omp selects one. The id may hold further `/`, as in `together/meta-llama/Llama-4`, and the characters omp's catalog uses in ids. Whether omp lists the model is checked against omp itself, not here.
fn omp_model(model: &str) -> bool {
    plain_word(model)
        && model.split_once('/').is_some_and(|(provider, id)| {
            is_provider(provider)
                && id.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '~')
                && id.bytes().all(|c| {
                    c.is_ascii_alphanumeric()
                        || matches!(
                            c,
                            b'.' | b'-' | b'_' | b':' | b'/' | b'@' | b'~' | b'+' | b'(' | b')'
                        )
                })
        })
}

fn claude_model(model: &str) -> bool {
    if !plain_word(model) {
        return false;
    }
    if model == "fold-dev-stub" {
        return true;
    }
    let name = model.strip_suffix("[1m]").unwrap_or(model);
    if !name.contains('/') && (name == "fable" || crate::profiles::safe_model_label(name)) {
        return true;
    }
    cloud_claude_id(name).is_some_and(crate::profiles::safe_model_label)
}

/// The `claude-…` model id inside a Bedrock or Vertex name of a Claude model, such as `claude-opus-5-5` in `us.anthropic.claude-opus-5-5-v1:0` or `claude-opus-5-5@20261101`.
pub(crate) fn cloud_claude_id(name: &str) -> Option<&str> {
    // Bedrock can name the inference profile by ARN. Vertex appends a date to the model id.
    static CLOUD_ID: std::sync::LazyLock<Result<regex::Regex, regex::Error>> =
        std::sync::LazyLock::new(|| {
            regex::Regex::new(
                r"(?x)\A(?:
                    (?:arn:aws(?:-us-gov|-cn)?:bedrock:[a-z0-9-]+:[0-9]*:(?:inference-profile|foundation-model)/)?
                    (?:(?:us|eu|apac|global|au|jp)\.)?anthropic\.(claude-[a-z0-9-]+)(?:-v[0-9]+:[0-9]+)?
                    |(claude-[a-z0-9-]+)@[0-9]{8}
                )\z",
            )
        });
    CLOUD_ID
        .as_ref()
        .ok()
        .and_then(|pattern| pattern.captures(name))
        .and_then(|groups| groups.get(1).or_else(|| groups.get(2)))
        .map(|id| id.as_str())
}

/// One `[roles.<role>]` section. Without a runtime, the role uses Claude Code.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<Runtime>,
    /// The Claude Code model name or alias, or for omp a model `provider/id` that omp lists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The advisor model, a model name like `model`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advisor: Option<String>,
    /// False disables the advisor for this role, even when the area or Claude Code sets one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advisor_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_ttl: Option<CacheTtl>,
    /// The reasoning effort fold passes at each launch of the role's workers. Without it fold passes none, so the runtime's own default applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// Only for the short-lived roles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_minutes: Option<u64>,
    /// The MCP servers the role may load, by name: `fold` and servers of the project's `.mcp.json`. Without it the role loads every server the user's own Claude Code loads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<Vec<String>>,
    /// Only for the long-lived roles: the point past which fold gives the worker a fresh context through a hand-off note, as a whole percent of the model's context window or as a token count such as `"600k"`. Without it, [`DEFAULT_REVIEW_LEAD_HANDOFF_PERCENT`] applies to the review lead and [`crate::roles::default_handoff_percent`] of the window to the other long-lived roles.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "handoff_value"
    )]
    pub handoff_at: Option<HandoffAt>,
}

impl RoleConfig {
    /// Settings other than the runtime and model that a person must change before selecting omp.
    pub fn omp_blocked(&self) -> Option<&'static str> {
        self.omp_conflict().map(|(_, reason)| reason)
    }

    fn omp_conflict(&self) -> Option<(&'static str, &'static str)> {
        if self.advisor.is_some() {
            return Some(("advisor", "remove the advisor model before selecting omp"));
        }
        if self.advisor_enabled == Some(true) {
            return Some((
                "advisor_enabled",
                "disable the advisor before selecting omp",
            ));
        }
        if self
            .mcp
            .as_ref()
            .is_some_and(|servers| servers.iter().any(|server| server != "fold"))
        {
            return Some(("mcp", "remove external MCP servers before selecting omp"));
        }
        None
    }
}

/// `handoff_at` as the file writes it: an integer is a percent, a string a token count of [`HandoffAt::parse_tokens`]. [`HandoffAt::Default`] is the absence of the key, never a value.
mod handoff_value {
    use serde::de::Error as _;
    use serde::ser::Error as _;
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::agents::roles::HandoffAt;

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Written {
        Percent(u64),
        Tokens(String),
    }

    #[expect(
        clippy::ref_option,
        reason = "serde's `with` passes the field by reference"
    )]
    pub fn serialize<S: Serializer>(
        value: &Option<HandoffAt>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(HandoffAt::Percent(percent)) => serializer.serialize_u64(*percent),
            Some(HandoffAt::Tokens(tokens)) => serializer.serialize_str(&tokens.to_string()),
            Some(HandoffAt::Default) | None => Err(S::Error::custom(
                "handoff_at has no value for the default; leave the key out",
            )),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<HandoffAt>, D::Error> {
        match Written::deserialize(deserializer)? {
            Written::Percent(percent) => Ok(Some(HandoffAt::Percent(percent))),
            Written::Tokens(text) => HandoffAt::parse_tokens(&text)
                .map(|tokens| Some(HandoffAt::Tokens(tokens)))
                .ok_or_else(|| {
                    D::Error::custom("handoff_at is not a token count such as \"600k\"")
                }),
        }
    }
}

/// A role's settings with the defaults filled in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleSettings {
    pub runtime: Runtime,
    pub model: Option<String>,
    pub advisor: Option<String>,
    pub advisor_enabled: bool,
    pub cache_ttl: CacheTtl,
    /// `None` leaves the effort to the runtime.
    pub effort: Option<Effort>,
    /// `None` for a long-lived role, which never stops for being idle.
    pub idle_minutes: Option<u64>,
    pub mcp: Option<Vec<String>>,
    /// The `permissions.deny` rules of the worker: the project's, then its areas' (see [`crate::roles::merged_deny_rules`]).
    pub deny_commands: Vec<String>,
    /// `None` for a short-lived role, which stops when its work is done and is never refreshed.
    pub handoff_at: Option<HandoffAt>,
}

/// The review lead's `handoff_at` when its role sets none. It reads every proposal of the project, so its context grows faster than an area lead's and hands off earlier than the window default.
pub const DEFAULT_REVIEW_LEAD_HANDOFF_PERCENT: u64 = 40;

/// How long a short-lived worker may stay idle before fold stops it, when its role sets no `idle_minutes`.
pub const DEFAULT_IDLE_MINUTES: u64 = 15;

/// The `[git]` section: the branch of the project folder's repository `.git` that every integration is committed to and the folder has checked out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GitConfig {
    pub branch: String,
}

impl Default for GitConfig {
    fn default() -> Self {
        Self {
            branch: "main".to_owned(),
        }
    }
}

/// One `[remotes.<name>]` section: a Git repository that `fld push` and `fld pull` sync main with. Its `Debug` form leaves the URL out.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteConfig {
    /// A URL or path, which can hold credentials, so it never goes in a log line or an error.
    pub url: String,
    /// The branch of the remote that main is pushed to and pulled from.
    pub branch: String,
    /// Whether fold pushes to this remote after each integration.
    #[serde(default)]
    pub push_on_integrate: bool,
}

impl std::fmt::Debug for RemoteConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteConfig")
            .field("branch", &self.branch)
            .field("push_on_integrate", &self.push_on_integrate)
            .finish_non_exhaustive()
    }
}

/// The section names in `config.toml`.
pub const GIT_SECTION: &str = "git";
pub const REMOTES_SECTION: &str = "remotes";
pub const INTEGRATION_SECTION: &str = "integration";
pub const REVIEW_SECTION: &str = "review";
pub const WORKERS_SECTION: &str = "workers";
pub const MAIN_SECTION: &str = "main";
pub const ROLES_SECTION: &str = "roles";
fn stored_account<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<AccountName>, D::Error> {
    Ok(Option::<AccountName>::deserialize(deserializer)?.and_then(AccountName::stored))
}

/// The top-level key that names the project's Anthropic account.
pub const ACCOUNT_KEY: &str = "account";
/// The section that names the account of each other provider.
pub const ACCOUNTS_SECTION: &str = "accounts";

/// The top-level key of the project's denied commands.
pub const DENY_COMMANDS_KEY: &str = "deny_commands";

/// The `[integration]` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct IntegrationConfig {
    /// fold integrates each proposal that becomes ready by itself. With `false`, a proposal integrates only when an agent that decides reviews or a human calls for it.
    pub automatic: bool,
}

/// The `[main]` section: who runs the main agent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MainConfig {
    /// fold runs the main agent as a supervised worker of role `main`, so the project works on a server where nobody runs `fld claude`; the humans talk to it in the web app. With `false`, the main agent is the user's own `fld claude` session.
    pub supervised: bool,
}

/// The `[review]` section.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewConfig {
    /// fold marks every new task of kind `proposal` that has no human review mark for a human's review. Open tasks keep what they have.
    pub human_review_all: bool,
}

impl Default for IntegrationConfig {
    fn default() -> Self {
        Self { automatic: true }
    }
}

impl Default for ProjectConfig {
    fn default() -> Self {
        Self {
            lease_minutes: 30,
            debounce_ms: 500,
            rescan_seconds: 60,
            auto_checkpoint_quiet_seconds: 120,
            auto_checkpoints_kept: 20,
            max_file_bytes: 52_428_800,
            stall_minutes: 5,
            closed_workspace_days: 14,
            session_days: 3,
            request_escalate_minutes: 10,
            permission_wait_minutes: 2,
            git: GitConfig::default(),
            remotes: BTreeMap::new(),
            integration: IntegrationConfig::default(),
            review: ReviewConfig::default(),
            workers: WorkersConfig::default(),
            main: MainConfig::default(),
            roles: BTreeMap::new(),
            account: None,
            accounts: BTreeMap::new(),
            deny_commands: Vec::new(),
        }
    }
}

impl ProjectConfig {
    /// The account the project selects for `provider`, `None` for the harness's own login: Claude Code's own login for a Claude Code role, omp's own login of that provider for an omp role.
    pub fn account_for(&self, provider: &str) -> Option<&AccountName> {
        if provider == ANTHROPIC {
            self.account.as_ref()
        } else {
            self.accounts.get(provider)
        }
        .filter(|name| !name.is_default())
    }

    /// The runtimes of the roles whose model goes to `provider`, each once, in role order. The personal main session counts only while fold supervises it.
    pub fn provider_runtimes(&self, provider: &str) -> Vec<Runtime> {
        let mut runtimes = Vec::new();
        for role in Role::ALL {
            if role == Role::Main && !self.main.supervised {
                continue;
            }
            let settings = self.role(role);
            if settings.runtime.provider_of(settings.model.as_deref()) == Some(provider)
                && !runtimes.contains(&settings.runtime)
            {
                runtimes.push(settings.runtime);
            }
        }
        runtimes
    }

    pub fn role(&self, role: Role) -> RoleSettings {
        let section = self.roles.get(role.as_str()).cloned().unwrap_or_default();
        let runtime = section.runtime.unwrap_or_default();
        RoleSettings {
            runtime,
            model: section.model,
            advisor: section.advisor,
            advisor_enabled: runtime == Runtime::Claude && section.advisor_enabled.unwrap_or(true),
            cache_ttl: section.cache_ttl.unwrap_or(role.default_cache_ttl()),
            effort: section.effort,
            idle_minutes: (!role.is_long_lived())
                .then(|| section.idle_minutes.unwrap_or(DEFAULT_IDLE_MINUTES)),
            mcp: section.mcp,
            deny_commands: self.deny_commands.clone(),
            handoff_at: role.is_long_lived().then(|| match section.handoff_at {
                Some(at) => at,
                None if role == Role::ReviewLead => {
                    HandoffAt::Percent(DEFAULT_REVIEW_LEAD_HANDOFF_PERCENT)
                }
                None => HandoffAt::Default,
            }),
        }
    }

    /// Parses the text of a config file. A refused key is named in `details.key`. The keys `remote` and `push_on_integrate` of `[git]` name an unnamed remote, which is read as the remote `origin` on the `[git]` branch.
    pub fn from_toml(text: &str) -> Result<Self, FoldError> {
        let mut table: toml::Table = toml::from_str(text)
            .map_err(|error| invalid("config.toml is not valid TOML", error.message()))?;
        lift_unnamed_remote(&mut table)?;
        let known = known_keys();
        let mut checked_denies = None;
        for (key, value) in &table {
            if key == GIT_SECTION {
                check_git_section(value)?;
                continue;
            }
            if key == REMOTES_SECTION {
                check_remotes_section(value)?;
                continue;
            }
            if key == INTEGRATION_SECTION {
                check_integration_section(value)?;
                continue;
            }
            if key == REVIEW_SECTION {
                check_review_section(value)?;
                continue;
            }
            if key == WORKERS_SECTION {
                check_workers_section(value)?;
                continue;
            }
            if key == ROLES_SECTION {
                check_roles_section(value)?;
                continue;
            }
            if key == MAIN_SECTION {
                check_main_section(value)?;
                continue;
            }
            if key == ACCOUNT_KEY {
                check_account_value(key, value)?;
                continue;
            }
            if key == ACCOUNTS_SECTION {
                let table = value
                    .as_table()
                    .ok_or_else(|| refused(key, "must be a table of provider = account"))?;
                for (provider, value) in table {
                    let name = format!("{ACCOUNTS_SECTION}.{provider}");
                    if provider == ANTHROPIC {
                        return Err(refused(
                            &name,
                            "is the top-level key account, which Claude Code and omp share",
                        ));
                    }
                    if !is_provider(provider) {
                        return Err(refused(
                            &name,
                            "must be a provider id as omp names it, such as openai-codex",
                        ));
                    }
                    check_account_value(&name, value)?;
                }
                continue;
            }
            if key == DENY_COMMANDS_KEY {
                checked_denies = Some(check_deny_commands(value)?);
                continue;
            }
            if !known.contains(key) {
                return Err(refused(key, "is not a config key"));
            }
            match value.as_integer() {
                Some(number) if number > 0 => {}
                _ => return Err(refused(key, "must be a whole number above 0")),
            }
        }
        if let Some(rules) = checked_denies {
            table.insert(DENY_COMMANDS_KEY.to_owned(), rules);
        }
        let config: Self = table.try_into().map_err(|error: toml::de::Error| {
            invalid("config.toml is not valid", error.message())
        })?;
        for role in Role::ALL {
            if let Some(section) = config.roles.get(role.as_str())
                && section.runtime == Some(Runtime::Omp)
                && let Some((key, reason)) = section.omp_conflict()
            {
                return Err(refused(
                    &format!("roles.{role}.{key}"),
                    &format!("conflicts with omp: {reason}"),
                ));
            }
        }
        Ok(config)
    }
}

fn check_account_value(key: &str, value: &toml::Value) -> Result<(), FoldError> {
    let name = value
        .as_str()
        .ok_or_else(|| refused(key, "must be the name of an account in quotes"))?;
    AccountName::parse(name).map_err(|_| {
        refused(
            key,
            "must be 1 to 32 characters of a-z, 0-9, - and _, starting with a letter or digit",
        )
    })?;
    if key != ACCOUNT_KEY && crate::profiles::looks_like_credential(name) {
        return Err(refused(key, "must name an account, never a credential"));
    }
    Ok(())
}

/// The top-level keys outside a section come from the serialised defaults, so they cannot drift from the struct.
fn known_keys() -> Vec<String> {
    toml::Table::try_from(ProjectConfig::default())
        .map(|table| {
            table
                .into_iter()
                .filter(|(_, value)| !value.is_table())
                .map(|(key, _)| key)
                .collect()
        })
        .unwrap_or_default()
}

/// The checked rules, trimmed, as the value that replaces the key's.
fn check_deny_commands(value: &toml::Value) -> Result<toml::Value, FoldError> {
    let rules = value
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .map(|item| item.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or_else(|| refused(DENY_COMMANDS_KEY, "must be a list of rules in quotes"))?;
    let rules = crate::roles::check_deny_rules(rules).map_err(|error| {
        let detail = |name: &str| {
            error
                .details()
                .and_then(|details| details.get(name))
                .cloned()
                .unwrap_or_default()
        };
        refused(
            DENY_COMMANDS_KEY,
            "must hold Claude Code Bash rules such as Bash(psql:*), each once, that deny neither cd, fld nor every command",
        )
        .with_details([
            ("key", serde_json::json!(DENY_COMMANDS_KEY)),
            ("rule", detail("rule")),
            ("reason", detail("reason")),
        ])
    })?;
    Ok(toml::Value::Array(
        rules.into_iter().map(toml::Value::String).collect(),
    ))
}

fn check_git_section(value: &toml::Value) -> Result<(), FoldError> {
    let table = value
        .as_table()
        .ok_or_else(|| refused(GIT_SECTION, "must be a table"))?;
    for (key, value) in table {
        let name = format!("{GIT_SECTION}.{key}");
        match key.as_str() {
            "branch" => check_branch_value(&name, value)?,
            _ => return Err(refused(&name, "is not a config key")),
        }
    }
    Ok(())
}

/// The name a remote from `[git].remote` takes.
pub const UNNAMED_REMOTE: &str = "origin";

/// Moves `remote` and `push_on_integrate` out of `[git]` into `[remotes.origin]`, whose branch is the `[git]` branch. `push_on_integrate` without a remote did nothing, so it is dropped. A file that also has `[remotes.origin]` names the remote twice and is refused.
fn lift_unnamed_remote(table: &mut toml::Table) -> Result<(), FoldError> {
    let Some(git) = table
        .get_mut(GIT_SECTION)
        .and_then(toml::Value::as_table_mut)
    else {
        return Ok(());
    };
    let url = git.remove("remote");
    let push_on_integrate = git.remove("push_on_integrate");
    let name = format!("{GIT_SECTION}.push_on_integrate");
    let push_on_integrate = match push_on_integrate {
        None => false,
        Some(toml::Value::Boolean(value)) => value,
        Some(_) => return Err(refused(&name, "must be true or false")),
    };
    let Some(url) = url else {
        return Ok(());
    };
    let key = format!("{GIT_SECTION}.remote");
    match url.as_str() {
        Some(text) => check_remote(text).map_err(|_| refused(&key, REMOTE_PROBLEM))?,
        None => return Err(refused(&key, "must be a string")),
    }
    let branch = git
        .get("branch")
        .cloned()
        .unwrap_or_else(|| toml::Value::String(GitConfig::default().branch));
    let remotes = table
        .entry(REMOTES_SECTION)
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    let Some(remotes) = remotes.as_table_mut() else {
        return Ok(());
    };
    if remotes.contains_key(UNNAMED_REMOTE) {
        return Err(refused(
            &key,
            "names a second remote origin besides [remotes.origin]",
        )
        .with_hint("delete remote and push_on_integrate from [git] in .fold/config.toml"));
    }
    let mut origin = toml::Table::new();
    origin.insert("url".to_owned(), url);
    origin.insert("branch".to_owned(), branch);
    origin.insert(
        "push_on_integrate".to_owned(),
        toml::Value::Boolean(push_on_integrate),
    );
    remotes.insert(UNNAMED_REMOTE.to_owned(), toml::Value::Table(origin));
    Ok(())
}

const REMOTE_PROBLEM: &str =
    "must be a URL or path that does not start with `-` or use the ext or fd transport";

fn check_remotes_section(value: &toml::Value) -> Result<(), FoldError> {
    let table = value
        .as_table()
        .ok_or_else(|| refused(REMOTES_SECTION, "must be a table"))?;
    for (remote, value) in table {
        let section = format!("{REMOTES_SECTION}.{remote}");
        check_remote_name(remote).map_err(|_| refused(&section, "is not a valid remote name"))?;
        let fields = value
            .as_table()
            .ok_or_else(|| refused(&section, "must be a table"))?;
        for required in ["url", "branch"] {
            if !fields.contains_key(required) {
                return Err(refused(&format!("{section}.{required}"), "is required"));
            }
        }
        for (key, value) in fields {
            let name = format!("{section}.{key}");
            match key.as_str() {
                "url" => match value.as_str() {
                    Some(url) => check_remote(url).map_err(|_| refused(&name, REMOTE_PROBLEM))?,
                    None => return Err(refused(&name, "must be a string")),
                },
                "branch" => check_branch_value(&name, value)?,
                "push_on_integrate" => {
                    if !value.is_bool() {
                        return Err(refused(&name, "must be true or false"));
                    }
                }
                _ => return Err(refused(&name, "is not a config key")),
            }
        }
    }
    Ok(())
}

fn check_integration_section(value: &toml::Value) -> Result<(), FoldError> {
    let table = value
        .as_table()
        .ok_or_else(|| refused(INTEGRATION_SECTION, "must be a table"))?;
    for (key, value) in table {
        let name = format!("{INTEGRATION_SECTION}.{key}");
        match key.as_str() {
            "automatic" if value.is_bool() => {}
            "automatic" => return Err(refused(&name, "must be true or false")),
            _ => return Err(refused(&name, "is not a config key")),
        }
    }
    Ok(())
}

fn check_review_section(value: &toml::Value) -> Result<(), FoldError> {
    let table = value
        .as_table()
        .ok_or_else(|| refused(REVIEW_SECTION, "must be a table"))?;
    for (key, value) in table {
        let name = format!("{REVIEW_SECTION}.{key}");
        match key.as_str() {
            "human_review_all" if value.is_bool() => {}
            "human_review_all" => return Err(refused(&name, "must be true or false")),
            _ => return Err(refused(&name, "is not a config key")),
        }
    }
    Ok(())
}

fn check_main_section(value: &toml::Value) -> Result<(), FoldError> {
    let table = value
        .as_table()
        .ok_or_else(|| refused(MAIN_SECTION, "must be a table"))?;
    for (key, value) in table {
        let name = format!("{MAIN_SECTION}.{key}");
        match key.as_str() {
            "supervised" if value.is_bool() => {}
            "supervised" => return Err(refused(&name, "must be true or false")),
            _ => return Err(refused(&name, "is not a config key")),
        }
    }
    Ok(())
}

fn check_workers_section(value: &toml::Value) -> Result<(), FoldError> {
    let table = value
        .as_table()
        .ok_or_else(|| refused(WORKERS_SECTION, "must be a table"))?;
    for (key, value) in table {
        let name = format!("{WORKERS_SECTION}.{key}");
        match key.as_str() {
            "task_worker" | "reviewer" | "max_per_area" => check_limit(&name, value)?,
            _ => {
                return Err(refused(
                    &name,
                    "is not a config key: use task_worker, reviewer or max_per_area",
                ));
            }
        }
    }
    Ok(())
}

fn check_roles_section(value: &toml::Value) -> Result<(), FoldError> {
    let table = value
        .as_table()
        .ok_or_else(|| refused(ROLES_SECTION, "must be a table"))?;
    for (role_name, value) in table {
        let section = format!("{ROLES_SECTION}.{role_name}");
        let role = Role::parse(role_name).ok_or_else(|| {
            refused(
                &section,
                "is not a role: use area_lead, review_lead, task_worker, reviewer or main",
            )
        })?;
        let fields = value
            .as_table()
            .ok_or_else(|| refused(&section, "must be a table"))?;
        let runtime = fields
            .get("runtime")
            .map(|value| {
                value.as_str().and_then(Runtime::parse).ok_or_else(|| {
                    refused(
                        &format!("{section}.runtime"),
                        "must be \"claude\" or \"omp\"",
                    )
                })
            })
            .transpose()?;
        if let Some(runtime) = runtime {
            runtime.check_models(role, fields.get("model").and_then(toml::Value::as_str), [])?;
        }
        for (key, value) in fields {
            let name = format!("{section}.{key}");
            match key.as_str() {
                "runtime" => {}
                "model" | "advisor" => match value.as_str() {
                    Some(model) if plain_word(model) => {
                        // Legacy projects can name custom gateway aliases. Never treat a provider-qualified model or Astra as a Claude alias.
                        if (key == "advisor" || runtime.is_none())
                            && (runtime.is_some()
                                || model.contains('/')
                                || model.eq_ignore_ascii_case("astra")
                                || model.eq_ignore_ascii_case("gpt-6.3-astra"))
                            && !Runtime::Claude.accepts_model(model)
                        {
                            return Err(refused(
                                &name,
                                "must be a Claude Code model name or alias such as sonnet",
                            ));
                        }
                    }
                    _ => return Err(refused(&name, "must be a model name such as sonnet")),
                },
                "advisor_enabled" => match value.as_bool() {
                    None => return Err(refused(&name, "must be true or false")),
                    Some(false) if fields.contains_key("advisor") => {
                        return Err(refused(
                            &name,
                            &format!(
                                "cannot be false with {section}.advisor; remove {section}.advisor or set advisor_enabled = true"
                            ),
                        ));
                    }
                    Some(_) => {}
                },
                "cache_ttl" => {
                    if value.as_str().and_then(CacheTtl::parse).is_none() {
                        return Err(refused(&name, "must be \"1h\" or \"5m\""));
                    }
                }
                "effort" => {
                    let runtime = runtime.unwrap_or_default();
                    if !value
                        .as_str()
                        .and_then(Effort::parse)
                        .is_some_and(|effort| effort.accepted(runtime))
                    {
                        return Err(refused(
                            &name,
                            &format!(
                                "must be one of {} for {}",
                                Effort::choices(runtime),
                                runtime.label()
                            ),
                        ));
                    }
                }
                "idle_minutes" if role.is_long_lived() => {
                    return Err(refused(&name, "applies only to task_worker and reviewer"));
                }
                "idle_minutes" => check_positive(&name, value)?,
                "mcp" => {
                    let names = value
                        .as_array()
                        .ok_or_else(|| refused(&name, "must be a list of server names"))?;
                    if !names
                        .iter()
                        .all(|server| server.as_str().is_some_and(plain_word))
                    {
                        return Err(refused(&name, "must be a list of server names"));
                    }
                }
                "handoff_at" if !role.is_long_lived() => {
                    return Err(refused(
                        &name,
                        "applies only to area_lead, review_lead and main",
                    ));
                }
                "handoff_at" => {
                    let valid = match value {
                        toml::Value::Integer(percent) => (1..=99).contains(percent),
                        toml::Value::String(text) => HandoffAt::parse_tokens(text).is_some(),
                        _ => false,
                    };
                    if !valid {
                        return Err(refused(
                            &name,
                            "must be a whole percent from 1 to 99, or a token count of at least 1k such as \"600k\"",
                        ));
                    }
                }
                _ => return Err(refused(&name, "is not a config key")),
            }
        }
    }
    Ok(())
}

fn check_positive(name: &str, value: &toml::Value) -> Result<(), FoldError> {
    match value.as_integer() {
        Some(number) if number > 0 => Ok(()),
        _ => Err(refused(name, "must be a whole number above 0")),
    }
}

/// A worker limit has no upper bound, and 0 lets no worker of its role start.
fn check_limit(name: &str, value: &toml::Value) -> Result<(), FoldError> {
    match value.as_integer() {
        Some(number) if number >= 0 => Ok(()),
        _ => Err(refused(name, "must be a whole number, 0 or more")),
    }
}

fn check_branch_value(name: &str, value: &toml::Value) -> Result<(), FoldError> {
    match value.as_str() {
        Some(branch) => {
            check_branch(branch).map_err(|_| refused(name, "must be a valid Git branch name"))
        }
        None => Err(refused(name, "must be a string")),
    }
}

/// A remote name is what Git accepts for one and fold can put in a ref and a TOML key unquoted: 1 to 64 ASCII letters, digits, `.`, `_` or `-`, not starting with `.` or `-` and without `..`.
pub fn check_remote_name(name: &str) -> Result<(), FoldError> {
    let valid = (1..=64).contains(&name.len())
        && !name.starts_with(['.', '-'])
        && !name.contains("..")
        && !name.ends_with(".lock")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if valid {
        Ok(())
    } else {
        Err(FoldError::new(
            codes::INVALID_REQUEST,
            format!("{name:?} is not a valid remote name"),
        )
        .with_hint("name the remote with letters, digits, `.`, `_` or `-`, such as origin"))
    }
}

/// A remote Git would read as an option, that holds a control character, or that names the `ext::` transport, which runs a command, or `fd::`, is refused. The error never repeats the text, which can hold credentials.
pub fn check_remote(remote: &str) -> Result<(), FoldError> {
    let transport = remote
        .split_once("::")
        .map(|(transport, _)| transport.to_ascii_lowercase());
    if remote.is_empty()
        || remote.starts_with('-')
        || remote.chars().any(char::is_control)
        || matches!(transport.as_deref(), Some("ext" | "fd"))
    {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            "a remote must not be empty, start with `-`, hold a control character or use the ext or fd transport",
        )
        .with_hint("pass the URL or path of the remote Git repository"));
    }
    Ok(())
}

/// The branch names `git check-ref-format --branch` accepts, so `refs/heads/<branch>` is a valid ref in every repository fold names it in.
pub fn check_branch(branch: &str) -> Result<(), FoldError> {
    let bad_char =
        |c: char| c.is_control() || matches!(c, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\');
    let bad_component =
        |part: &str| part.is_empty() || part.starts_with('.') || part.ends_with(".lock");
    let valid = !branch.is_empty()
        && branch != "@"
        && !branch.starts_with('-')
        && !branch.ends_with('.')
        && !branch.contains("..")
        && !branch.contains("@{")
        && !branch.chars().any(bad_char)
        && !branch.split('/').any(bad_component);
    if valid {
        Ok(())
    } else {
        Err(FoldError::new(
            codes::INVALID_REQUEST,
            format!("{branch:?} is not a valid Git branch name"),
        )
        .with_hint("pass a branch name such as main or release/1.0"))
    }
}

fn refused(key: &str, problem: &str) -> FoldError {
    FoldError::new(codes::INVALID_CONFIG, format!("config key {key} {problem}"))
        .with_details([("key", serde_json::json!(key))])
}

fn invalid(message: &str, reason: &str) -> FoldError {
    FoldError::new(codes::INVALID_CONFIG, format!("{message}: {reason}")).with_details([])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An omp model of a provider other than Anthropic, as an example only.
    const ASTRA: &str = "openai-codex/gpt-6.3-astra";

    fn uncommented_template() -> String {
        CONFIG_TEMPLATE
            .lines()
            .filter_map(|line| line.strip_prefix("# "))
            .filter(|rest| rest.contains(" = ") || (rest.starts_with('[') && rest.ends_with(']')))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Every key of a table, a section's keys as `section.key`.
    fn dotted_keys(table: &toml::Table) -> Vec<String> {
        let mut keys = Vec::new();
        for (key, value) in table {
            match value.as_table() {
                Some(section) => keys.extend(section.keys().map(|inner| format!("{key}.{inner}"))),
                None => keys.push(key.clone()),
            }
        }
        keys.sort();
        keys
    }

    #[test]
    fn config_template_matches_the_defaults() {
        let text = uncommented_template();
        let parsed = ProjectConfig::from_toml(&text).unwrap();
        assert_eq!(parsed, ProjectConfig::default());
        let table: toml::Table = toml::from_str(&text).unwrap();
        let named = dotted_keys(&table);
        let fields = dotted_keys(&toml::Table::try_from(ProjectConfig::default()).unwrap());
        // No remote exists by default, so the template names the section in a comment only.
        assert!(CONFIG_TEMPLATE.contains("`[remotes.<name>]`"));
        assert_eq!(named, fields);
        assert_eq!(fields.len(), 17);
        assert_eq!(known_keys().len(), 11);
        // Only comments: the file as written changes nothing.
        let as_written = ProjectConfig::from_toml(CONFIG_TEMPLATE).unwrap();
        assert_eq!(as_written, ProjectConfig::default());
    }

    #[test]
    fn deny_commands_is_a_checked_list_of_bash_rules() {
        let config = ProjectConfig::from_toml(
            "deny_commands = [\" Bash(psql:*)\", \"Bash(docker exec:*)\"]\n",
        )
        .unwrap();
        assert_eq!(
            config.deny_commands,
            ["Bash(psql:*)", "Bash(docker exec:*)"]
        );
        assert_eq!(
            config.role(Role::AreaLead).deny_commands,
            ["Bash(psql:*)", "Bash(docker exec:*)"]
        );
        let without = ProjectConfig::from_toml("lease_minutes = 30\n").unwrap();
        assert_eq!(without, ProjectConfig::default());
        assert!(without.role(Role::TaskWorker).deny_commands.is_empty());
        for (bad, reason) in [
            ("deny_commands = \"Bash(psql:*)\"\n", None),
            ("deny_commands = [3]\n", None),
            ("deny_commands = [\"Read(/srv/**)\"]\n", Some("not_bash")),
            ("deny_commands = [\"Bash(cd:*)\"]\n", Some("fold_command")),
            (
                "deny_commands = [\"Bash(psql:*)\", \"Bash(psql:*)\"]\n",
                Some("duplicate"),
            ),
        ] {
            let error = ProjectConfig::from_toml(bad).unwrap_err();
            assert_eq!(error.code(), codes::INVALID_CONFIG, "{bad}");
            let details = error.details().unwrap();
            assert_eq!(details["key"], serde_json::json!(DENY_COMMANDS_KEY));
            if let Some(reason) = reason {
                assert_eq!(details["reason"], serde_json::json!(reason), "{bad}");
            }
        }
    }

    #[test]
    fn the_account_names_an_account_and_nothing_else() {
        let config =
            ProjectConfig::from_toml("account = \"work-a\"\n[workers]\nreviewer = 2\n").unwrap();
        assert_eq!(
            config.account.as_ref().map(AccountName::as_str),
            Some("work-a")
        );
        assert_eq!(ProjectConfig::default().account, None);
        let old = ProjectConfig::from_toml("account = \"system-default\"\n").unwrap();
        assert_eq!(old.account, None, "the old name reads as default");
        let default = ProjectConfig::from_toml("account = \"default\"\n").unwrap();
        assert_eq!(default.account, None, "default is Claude Code's own login");
        for bad in [
            "account = 3\n",
            "account = \"Work A\"\n",
            "account = \"\"\n",
        ] {
            let error = ProjectConfig::from_toml(bad).unwrap_err();
            assert_eq!(error.code(), codes::INVALID_CONFIG, "{bad}");
            assert_eq!(error.details().unwrap()["key"], "account");
        }
    }

    #[test]
    fn each_other_provider_has_its_own_account_and_defaults_to_omps_own_login() {
        let config = ProjectConfig::from_toml(
            "account = 'work-b'\n[accounts]\nopenai-codex = 'team-a'\nzai = 'default'\n",
        )
        .unwrap();
        assert_eq!(
            config.account_for("openai-codex").map(AccountName::as_str),
            Some("team-a")
        );
        assert_eq!(
            config.account_for(ANTHROPIC).map(AccountName::as_str),
            Some("work-b")
        );
        assert_eq!(
            config.account_for("zai"),
            None,
            "default is omp's own login"
        );
        assert_eq!(config.account_for("groq"), None);
        assert_eq!(config.role(Role::Reviewer).runtime, Runtime::Claude);
        assert_eq!(
            ProjectConfig::from_toml(&toml::to_string(&config).unwrap()).unwrap(),
            config
        );
        for (text, key) in [
            ("[accounts]\nopenai-codex = ''", "accounts.openai-codex"),
            (
                "[accounts]\nopenai-codex = 'Work A'",
                "accounts.openai-codex",
            ),
            (
                "[accounts]\nopenai-codex = 'sk-token'",
                "accounts.openai-codex",
            ),
            ("[accounts]\nopenai-codex = 5", "accounts.openai-codex"),
            ("[accounts]\nanthropic = 'work-a'", "accounts.anthropic"),
            ("[accounts]\n'Open AI' = 'work-a'", "accounts.Open AI"),
            ("accounts = 'work-a'", "accounts"),
        ] {
            let error = ProjectConfig::from_toml(text).unwrap_err();
            assert_eq!(error.details().unwrap()["key"], key, "{text}");
            assert!(!error.message().contains("sk-token"));
        }
    }

    #[test]
    fn the_provider_follows_the_model_and_never_the_runtime() {
        assert_eq!(Runtime::Claude.provider_of(Some("sonnet")), Some(ANTHROPIC));
        assert_eq!(Runtime::Claude.provider_of(None), Some(ANTHROPIC));
        assert_eq!(
            Runtime::Omp.provider_of(Some("anthropic/claude-sonnet-5-5")),
            Some(ANTHROPIC)
        );
        assert_eq!(Runtime::Omp.provider_of(Some(ASTRA)), Some("openai-codex"));
        assert_eq!(
            Runtime::Omp.provider_of(Some("together/meta-llama/Llama-4")),
            Some("together")
        );
        assert_eq!(Runtime::Omp.provider_of(Some("sonnet")), None);
        assert_eq!(Runtime::Omp.provider_of(None), None);
    }

    #[test]
    fn an_omp_reviewer_never_inherits_a_claude_advisor_or_changes_the_author() {
        let config = ProjectConfig::from_toml(&format!(
            "[roles.task_worker]\nmodel = 'sonnet'\n[roles.reviewer]\nruntime = 'omp'\nmodel = '{ASTRA}'\nmcp = ['fold']"
        )).unwrap();
        let reviewer = config.role(Role::Reviewer);
        assert_eq!(reviewer.runtime, Runtime::Omp);
        assert_eq!(reviewer.model.as_deref(), Some(ASTRA));
        assert_eq!(
            crate::roles::resolve_advisor(Role::Reviewer, None, &reviewer),
            None
        );
        assert!(config.accounts.is_empty());
        let author = config.role(Role::TaskWorker);
        assert_eq!(author.runtime, Runtime::Claude);
        assert_eq!(author.model.as_deref(), Some("sonnet"));
        assert!(author.advisor_enabled);
        assert_eq!(
            ProjectConfig::from_toml(&toml::to_string(&config).unwrap()).unwrap(),
            config
        );
    }

    #[test]
    fn only_a_reviewer_runs_on_omp_and_every_role_on_claude_code() {
        for role in Role::ALL {
            assert!(Runtime::Claude.supports(role), "{role}");
            assert_eq!(
                Runtime::Omp.supports(role),
                role == Role::Reviewer,
                "{role}"
            );
            assert_eq!(
                Runtime::Omp.check_models(role, Some(ASTRA), []).is_ok(),
                Runtime::Omp.supports(role),
                "{role}"
            );
            assert!(
                Runtime::Claude
                    .check_models(role, Some("sonnet"), [])
                    .is_ok(),
                "{role}"
            );
        }
    }

    #[test]
    fn omp_rejects_every_other_role_even_with_the_right_model() {
        for role in Role::ALL {
            if role == Role::Reviewer {
                continue;
            }
            let error = ProjectConfig::from_toml(&format!(
                "[roles.{role}]\nruntime = 'omp'\nmodel = '{ASTRA}'"
            ))
            .unwrap_err();
            assert_eq!(error.code(), codes::INVALID_CONFIG);
            assert_eq!(
                error.details().unwrap()["key"],
                format!("roles.{role}.runtime")
            );
        }
    }

    #[test]
    fn incompatible_reviewer_options_name_the_key_to_change() {
        let omp = format!("runtime = 'omp'\nmodel = '{ASTRA}'");
        for (settings, key) in [
            ("runtime = 'unknown'", "runtime"),
            ("runtime = 1", "runtime"),
            ("runtime = 'omp'", "model"),
            ("runtime = 'omp'\nmodel = 'sonnet'", "model"),
            (
                "runtime = 'omp'\nmodel = 'Anthropic/claude-sonnet-5-5'",
                "model",
            ),
            ("runtime = 'omp'\nmodel = 'gpt-6.3-astra'", "model"),
            (&format!("runtime = 'claude'\nmodel = '{ASTRA}'"), "model"),
            (&format!("model = '{ASTRA}'"), "model"),
            (&format!("advisor = '{ASTRA}'"), "advisor"),
            (&format!("{omp}\nadvisor = 'opus'"), "advisor"),
            (&format!("{omp}\nadvisor_enabled = true"), "advisor_enabled"),
            (&format!("{omp}\nmcp = ['fold', 'other']"), "mcp"),
        ] {
            let error =
                ProjectConfig::from_toml(&format!("[roles.reviewer]\n{settings}")).unwrap_err();
            assert_eq!(error.code(), codes::INVALID_CONFIG, "{settings}");
            assert_eq!(
                error.details().unwrap()["key"],
                format!("roles.reviewer.{key}"),
                "{settings}"
            );
        }
    }

    #[test]
    fn a_compatible_override_cannot_hide_a_pin_for_another_provider() {
        for (runtime, model, wrong) in [
            (Runtime::Omp, ASTRA, "opus"),
            (Runtime::Claude, "sonnet", ASTRA),
        ] {
            for pins in [
                [Some(model), None, Some(wrong)],
                [Some(wrong), Some(model), None],
            ] {
                let error = runtime
                    .check_models(Role::Reviewer, Some(model), pins)
                    .unwrap_err();
                assert_eq!(error.code(), codes::INVALID_REQUEST);
            }
            runtime
                .check_models(Role::Reviewer, Some(model), [None, Some(model)])
                .unwrap();
        }
        assert!(
            Runtime::Omp
                .check_models(Role::Reviewer, None, [Some(ASTRA)])
                .is_err()
        );
        assert!(
            Runtime::Claude
                .check_models(
                    Role::TaskWorker,
                    Some("opus"),
                    [Some("sonnet"), Some("haiku")]
                )
                .is_ok()
        );
    }

    #[test]
    fn a_launch_keeps_claude_gateway_aliases_but_never_another_provider() {
        for alias in [
            "corp-gateway-sonnet",
            "my_alias",
            "sonnet",
            "claude-opus-5-5",
        ] {
            assert!(Runtime::Claude.admits_model(alias), "{alias}");
            Runtime::Claude
                .check_launch_models(Role::TaskWorker, Some(alias), [Some(alias)])
                .unwrap();
        }
        assert!(!Runtime::Claude.accepts_model("corp-gateway-sonnet"));
        for foreign in [ASTRA, "openai/gpt-6.4", "gpt-6.3-astra", "Astra", "a b", ""] {
            assert!(!Runtime::Claude.admits_model(foreign), "{foreign}");
            assert!(
                Runtime::Claude
                    .check_launch_models(Role::TaskWorker, None, [Some(foreign)])
                    .is_err()
            );
        }
        assert!(Runtime::Claude.admits_model(
            "arn:aws:bedrock:us-east-1:1:inference-profile/us.anthropic.claude-sonnet-5-5"
        ));
        for model in ["corp-gateway-sonnet", "claude-sonnet-5-5"] {
            assert!(!Runtime::Omp.admits_model(model));
            assert!(
                Runtime::Omp
                    .check_launch_models(Role::Reviewer, Some(ASTRA), [Some(model)])
                    .is_err()
            );
        }
        assert!(
            Runtime::Omp
                .check_launch_models(Role::TaskWorker, Some(ASTRA), [])
                .is_err()
        );
    }

    #[test]
    fn omp_accepts_a_model_of_any_provider_in_omps_selector_form() {
        for model in [
            ASTRA,
            "anthropic/claude-sonnet-5-5",
            "openai/gpt-6.3-astra",
            "together/meta-llama/Llama-4-Maverick",
            "cloudflare-ai-gateway/workers-ai/@cf/daily-co/phonellm-mini-alpha-2",
            "kilo/~anthropic/claude-fable-latest",
            "nanogpt/Llama-3.3+(3.1v3.3)-70B",
        ] {
            assert!(Runtime::Omp.accepts_model(model), "{model}");
            ProjectConfig::from_toml(&format!(
                "[roles.reviewer]\nruntime = 'omp'\nmodel = '{model}'\nmcp = ['fold']"
            ))
            .unwrap();
        }
        for model in [
            "claude-sonnet-5-5",
            "sonnet",
            "gpt-6.3-astra",
            "openai-codex/",
            "openai-codex/-x",
            "openai-codex/gpt 6",
            "openai-codex/gpt$6",
            "Anthropic/claude-sonnet-5-5",
            "/gpt-6",
            "-anthropic/claude",
        ] {
            assert!(!Runtime::Omp.accepts_model(model), "{model}");
        }
        assert!(!Runtime::Claude.accepts_model("openai-codex/gpt-6.4"));
    }

    #[test]
    fn only_supported_models_can_be_pinned_or_set_with_an_explicit_runtime() {
        for name in [
            "fable",
            "opus[1m]",
            "haiku",
            "sonnet",
            "opusplan",
            "default",
            "best",
            "claude-fable-5-2",
            "claude-sonnet-5-5",
            "claude-opus-5-5",
            "arn:aws:bedrock:us-east-1:1:inference-profile/us.anthropic.claude-sonnet-5-5",
            "claude-opus-4-5@20251101",
        ] {
            let settings = format!("[roles.main]\nruntime = 'claude'\nmodel = '{name}'");
            ProjectConfig::from_toml(&settings).unwrap();
        }
        for name in [
            ASTRA,
            "astra",
            "gpt-6.3-astra",
            "openai/claude-opus-5-5",
            "sk-ant-hidden",
            "claude-sk-ant-hidden",
            "-x",
            "opus haiku",
            "",
        ] {
            assert!(!Runtime::Claude.accepts_model(name));
            let settings = format!("[roles.main]\nruntime = 'claude'\nmodel = '{name}'");
            let error = ProjectConfig::from_toml(&settings).unwrap_err();
            assert_eq!(error.details().unwrap()["key"], "roles.main.model");
            assert!(!error.message().contains("hidden"));
        }
    }

    #[test]
    fn the_workers_and_roles_sections_set_limits_and_role_settings() {
        let config = ProjectConfig::from_toml(
            "[workers]\ntask_worker = 5\nreviewer = 2\nmax_per_area = 1\n[roles.task_worker]\nmodel = \"sonnet\"\nadvisor = \"opus\"\ncache_ttl = \"1h\"\nidle_minutes = 3\nmcp = [\"fold\", \"pencil\"]\n[roles.area_lead]\ncache_ttl = \"5m\"\n",
        )
        .unwrap();
        assert_eq!(
            config.workers.limits(),
            WorkerLimits {
                task_worker: 5,
                reviewer: 2,
                max_per_area: Some(1)
            }
        );
        let open = ProjectConfig::from_toml(
            "[workers]\ntask_worker = 0\nreviewer = 500\nmax_per_area = 0\n",
        )
        .unwrap();
        assert_eq!(
            open.workers.limits(),
            WorkerLimits {
                task_worker: 0,
                reviewer: 500,
                max_per_area: Some(0)
            }
        );
        let task_worker = config.role(Role::TaskWorker);
        assert_eq!(task_worker.model.as_deref(), Some("sonnet"));
        assert_eq!(task_worker.advisor.as_deref(), Some("opus"));
        assert_eq!(task_worker.cache_ttl, CacheTtl::OneHour);
        assert_eq!(task_worker.idle_minutes, Some(3));
        assert_eq!(
            task_worker.mcp,
            Some(vec!["fold".to_owned(), "pencil".to_owned()])
        );
        assert_eq!(config.role(Role::AreaLead).cache_ttl, CacheTtl::FiveMinutes);
        let defaults = ProjectConfig::default();
        assert_eq!(
            defaults.workers.limits(),
            WorkerLimits {
                task_worker: 4,
                reviewer: 3,
                max_per_area: None
            }
        );
        let reviewer = defaults.role(Role::Reviewer);
        assert_eq!(reviewer.cache_ttl, CacheTtl::FiveMinutes);
        assert_eq!(reviewer.idle_minutes, Some(DEFAULT_IDLE_MINUTES));
        assert_eq!(reviewer.mcp, None);
        let lead = defaults.role(Role::ReviewLead);
        assert_eq!(lead.idle_minutes, None);
        assert_eq!(lead.model, None);
        assert_eq!(lead.advisor, None);
        assert_eq!(
            defaults.role(Role::TaskWorker).cache_ttl,
            CacheTtl::FiveMinutes
        );
    }

    #[test]
    fn advisor_enabled_is_optional_per_role_and_round_trips_without_changing_legacy_settings() {
        let config = ProjectConfig::from_toml(
            "[roles.reviewer]\nadvisor_enabled = false\nmodel = \"opus\"\n\
              [roles.task_worker]\nadvisor_enabled = true\nadvisor = \"fable\"\n\
              [roles.area_lead]\nadvisor = \"opus\"\n",
        )
        .unwrap();
        let reviewer = config.role(Role::Reviewer);
        assert!(!reviewer.advisor_enabled);
        assert_eq!(reviewer.model.as_deref(), Some("opus"));
        assert!(config.role(Role::TaskWorker).advisor_enabled);
        assert!(config.role(Role::AreaLead).advisor_enabled);
        assert!(config.role(Role::ReviewLead).advisor_enabled);
        let written = toml::to_string(&config).unwrap();
        assert_eq!(ProjectConfig::from_toml(&written).unwrap(), config);
        assert_eq!(config.roles["area_lead"].advisor_enabled, None);
    }

    #[test]
    fn effort_is_optional_per_role_and_round_trips() {
        let config = ProjectConfig::from_toml(
            "[roles.task_worker]\neffort = \"medium\"\n\
              [roles.reviewer]\nruntime = \"omp\"\nmodel = \"anthropic/claude-sonnet-5-5\"\neffort = \"minimal\"\n",
        )
        .unwrap();
        assert_eq!(config.role(Role::TaskWorker).effort, Some(Effort::Medium));
        assert_eq!(config.role(Role::Reviewer).effort, Some(Effort::Minimal));
        assert_eq!(config.role(Role::AreaLead).effort, None);
        let written = toml::to_string(&config).unwrap();
        assert!(written.contains("effort = \"medium\""), "{written}");
        assert_eq!(ProjectConfig::from_toml(&written).unwrap(), config);
        let legacy = ProjectConfig::from_toml("[roles.task_worker]\nmodel = \"opus\"\n").unwrap();
        assert!(!toml::to_string(&legacy).unwrap().contains("effort"));
        assert_eq!(legacy.role(Role::TaskWorker).effort, None);
    }

    #[test]
    fn an_effort_the_role_runtime_does_not_take_names_the_key_and_the_choices() {
        for (text, key, choices) in [
            (
                "[roles.task_worker]\neffort = \"minimal\"",
                "roles.task_worker.effort",
                "low, medium, high, xhigh, max for Claude Code",
            ),
            (
                "[roles.main]\neffort = \"auto\"",
                "roles.main.effort",
                "low, medium, high, xhigh, max for Claude Code",
            ),
            (
                "[roles.reviewer]\nruntime = \"omp\"\nmodel = \"openai-codex/gpt-6.3-astra\"\neffort = \"off\"",
                "roles.reviewer.effort",
                "minimal, low, medium, high, xhigh, max for omp",
            ),
            (
                "[roles.area_lead]\neffort = 3",
                "roles.area_lead.effort",
                "low, medium, high, xhigh, max for Claude Code",
            ),
        ] {
            let error = ProjectConfig::from_toml(text).unwrap_err();
            assert_eq!(error.code(), codes::INVALID_CONFIG, "{text}");
            assert_eq!(error.details().unwrap()["key"], key, "{text}");
            assert!(error.message().contains(choices), "{}", error.message());
        }
    }

    #[test]
    fn a_disabled_advisor_cannot_name_an_advisor_in_the_same_role() {
        let error = ProjectConfig::from_toml(
            "[roles.reviewer]\nadvisor_enabled = false\nadvisor = \"opus\"\n",
        )
        .unwrap_err();
        assert_eq!(error.code(), codes::INVALID_CONFIG);
        assert_eq!(
            error.details().unwrap()["key"],
            "roles.reviewer.advisor_enabled"
        );
        assert!(error.message().contains("remove roles.reviewer.advisor"));
    }

    #[test]
    fn the_review_lead_hands_off_earlier_than_an_area_lead_without_a_handoff_at() {
        let config = ProjectConfig::from_toml("").unwrap();
        assert_eq!(
            config.role(Role::AreaLead).handoff_at,
            Some(HandoffAt::Default)
        );
        assert_eq!(
            config.role(Role::ReviewLead).handoff_at,
            Some(HandoffAt::Percent(DEFAULT_REVIEW_LEAD_HANDOFF_PERCENT))
        );
        assert_eq!(config.role(Role::Main).handoff_at, Some(HandoffAt::Default));
    }

    #[test]
    fn handoff_at_is_a_token_count_for_every_long_lived_role() {
        let config = ProjectConfig::from_toml(
            "[roles.main]\nhandoff_at = \"600k\"\n[roles.area_lead]\nhandoff_at = \"1m\"\n[roles.review_lead]\nhandoff_at = \"150000\"\n",
        )
        .unwrap();
        assert_eq!(
            config.role(Role::Main).handoff_at,
            Some(HandoffAt::Tokens(600_000))
        );
        assert_eq!(
            config.role(Role::AreaLead).handoff_at,
            Some(HandoffAt::Tokens(1_000_000))
        );
        assert_eq!(
            config.role(Role::ReviewLead).handoff_at,
            Some(HandoffAt::Tokens(150_000))
        );
        let written = toml::to_string(&config).unwrap();
        assert_eq!(ProjectConfig::from_toml(&written).unwrap(), config);
        assert!(written.contains("handoff_at = \"600000\""), "{written}");
    }

    #[test]
    fn handoff_at_is_a_percent_for_the_long_lived_roles() {
        let config = ProjectConfig::from_toml("[roles.review_lead]\nhandoff_at = 45\n").unwrap();
        assert_eq!(
            config.role(Role::ReviewLead).handoff_at,
            Some(HandoffAt::Percent(45))
        );
        assert_eq!(
            config.role(Role::AreaLead).handoff_at,
            Some(HandoffAt::Default)
        );
        assert_eq!(config.role(Role::TaskWorker).handoff_at, None);
        assert_eq!(config.role(Role::Reviewer).handoff_at, None);
        for (text, key) in [
            (
                "[roles.task_worker]\nhandoff_at = 50",
                "roles.task_worker.handoff_at",
            ),
            (
                "[roles.area_lead]\nhandoff_at = 0",
                "roles.area_lead.handoff_at",
            ),
            (
                "[roles.area_lead]\nhandoff_at = 100",
                "roles.area_lead.handoff_at",
            ),
            (
                "[roles.area_lead]\nhandoff_at = \"60%\"",
                "roles.area_lead.handoff_at",
            ),
            (
                "[roles.main]\nhandoff_at = \"600\"",
                "roles.main.handoff_at",
            ),
            (
                "[roles.main]\nhandoff_at = \"1.5m\"",
                "roles.main.handoff_at",
            ),
            ("[roles.main]\nhandoff_at = 60.5", "roles.main.handoff_at"),
            (
                "[roles.task_worker]\nhandoff_at = \"600k\"",
                "roles.task_worker.handoff_at",
            ),
        ] {
            let error = ProjectConfig::from_toml(text).unwrap_err();
            assert_eq!(error.code(), "invalid_config", "{text}");
            assert_eq!(
                error.details().cloned().map(serde_json::Value::Object),
                Some(serde_json::json!({"key": key})),
                "{text}"
            );
        }
    }

    #[test]
    fn a_wrong_value_in_the_workers_or_roles_sections_is_invalid_config() {
        for (text, key) in [
            ("workers = 3", "workers"),
            ("[workers]\ntask_worker = -1", "workers.task_worker"),
            ("[workers]\nreviewer = -1", "workers.reviewer"),
            ("[workers]\nmax_per_area = 1.5", "workers.max_per_area"),
            ("[workers]\nmax = 3", "workers.max"),
            ("[workers]\nmax_per_area = \"2\"", "workers.max_per_area"),
            ("[workers]\nmin = 1", "workers.min"),
            ("roles = 3", "roles"),
            ("[roles]\nboss = {}", "roles.boss"),
            ("[roles]\ntask_worker = 3", "roles.task_worker"),
            (
                "[roles.task_worker]\nmodel = \"-x\"",
                "roles.task_worker.model",
            ),
            ("[roles.task_worker]\nmodel = 3", "roles.task_worker.model"),
            (
                "[roles.task_worker]\nadvisor = \"-x\"",
                "roles.task_worker.advisor",
            ),
            (
                "[roles.reviewer]\nadvisor = \"two words\"",
                "roles.reviewer.advisor",
            ),
            (
                "[roles.task_worker]\nadvisor = 3",
                "roles.task_worker.advisor",
            ),
            (
                "[roles.reviewer]\nadvisor_enabled = \"false\"",
                "roles.reviewer.advisor_enabled",
            ),
            (
                "[roles.main]\nadvisor_enabled = 0",
                "roles.main.advisor_enabled",
            ),
            (
                "[roles.task_worker]\ncache_ttl = \"2h\"",
                "roles.task_worker.cache_ttl",
            ),
            (
                "[roles.area_lead]\nidle_minutes = 5",
                "roles.area_lead.idle_minutes",
            ),
            (
                "[roles.task_worker]\nidle_minutes = 0",
                "roles.task_worker.idle_minutes",
            ),
            (
                "[roles.task_worker]\nmcp = \"fold\"",
                "roles.task_worker.mcp",
            ),
            (
                "[roles.task_worker]\nmcp = [\"a b\"]",
                "roles.task_worker.mcp",
            ),
            (
                "[roles.task_worker]\nprompt = \"x\"",
                "roles.task_worker.prompt",
            ),
        ] {
            let error = ProjectConfig::from_toml(text).unwrap_err();
            assert_eq!(error.code(), "invalid_config", "{text}");
            assert_eq!(
                error.details().cloned().map(serde_json::Value::Object),
                Some(serde_json::json!({"key": key})),
                "{text}"
            );
        }
        let unknown = ProjectConfig::from_toml("[workers]\nmax = 3").unwrap_err();
        assert_eq!(
            unknown.message(),
            "config key workers.max is not a config key: use task_worker, reviewer or max_per_area"
        );
    }

    #[test]
    fn config_rejects_unknown_keys_and_zero_values() {
        let unknown = ProjectConfig::from_toml("lease_minute = 3").unwrap_err();
        assert_eq!(unknown.code(), "invalid_config");
        assert_eq!(
            unknown.details().cloned().map(serde_json::Value::Object),
            Some(serde_json::json!({"key": "lease_minute"}))
        );
        let zero = ProjectConfig::from_toml("debounce_ms = 0").unwrap_err();
        assert_eq!(zero.code(), "invalid_config");
        assert_eq!(
            zero.details().cloned().map(serde_json::Value::Object),
            Some(serde_json::json!({"key": "debounce_ms"}))
        );
        for bad in [
            "stall_minutes = -1",
            "stall_minutes = \"5\"",
            "stall_minutes = 1.5",
        ] {
            let error = ProjectConfig::from_toml(bad).unwrap_err();
            assert_eq!(
                error.details().cloned().map(serde_json::Value::Object),
                Some(serde_json::json!({"key": "stall_minutes"}))
            );
        }
        assert_eq!(
            ProjectConfig::from_toml("= nope").unwrap_err().code(),
            "invalid_config"
        );
    }

    #[test]
    fn permission_wait_minutes_defaults_to_2_and_refuses_0() {
        assert_eq!(ProjectConfig::default().permission_wait_minutes, 2);
        assert_eq!(
            ProjectConfig::from_toml("")
                .unwrap()
                .permission_wait_minutes,
            2
        );
        assert_eq!(
            ProjectConfig::from_toml("permission_wait_minutes = 7")
                .unwrap()
                .permission_wait_minutes,
            7
        );
        for bad in [
            "permission_wait_minutes = 0",
            "permission_wait_minutes = -2",
            "permission_wait_minutes = \"2\"",
        ] {
            let error = ProjectConfig::from_toml(bad).unwrap_err();
            assert_eq!(error.code(), "invalid_config");
            assert_eq!(
                error.details().cloned().map(serde_json::Value::Object),
                Some(serde_json::json!({"key": "permission_wait_minutes"}))
            );
        }
    }

    #[test]
    fn present_keys_override_and_absent_keys_keep_defaults() {
        let config = ProjectConfig::from_toml("lease_minutes = 7").unwrap();
        assert_eq!(config.lease_minutes, 7);
        assert_eq!(config.debounce_ms, 500);
        assert_eq!(
            ProjectConfig::from_toml("").unwrap(),
            ProjectConfig::default()
        );
    }

    #[test]
    fn the_git_section_takes_a_branch_and_each_remote_its_own_section() {
        let config = ProjectConfig::from_toml(
            "lease_minutes = 3\n[git]\nbranch = \"trunk\"\n[remotes.origin]\nurl = \"../app.git\"\nbranch = \"release/1.0\"\npush_on_integrate = true\n[remotes.backup]\nurl = \"/srv/backup.git\"\nbranch = \"main\"\n",
        )
        .unwrap();
        assert_eq!(config.lease_minutes, 3);
        assert_eq!(config.git.branch, "trunk");
        assert_eq!(
            config.remotes["origin"],
            RemoteConfig {
                url: "../app.git".to_owned(),
                branch: "release/1.0".to_owned(),
                push_on_integrate: true,
            }
        );
        assert!(!config.remotes["backup"].push_on_integrate);
        let shown = format!("{:?}", config.remotes["origin"]);
        assert!(!shown.contains("app.git"), "{shown}");
        assert!(shown.contains("release/1.0"), "{shown}");
        let defaults = ProjectConfig::from_toml("[git]\n").unwrap();
        assert_eq!(defaults.git, GitConfig::default());
        assert_eq!(defaults.git.branch, "main");
        assert!(defaults.remotes.is_empty());
    }

    #[test]
    fn a_wrong_value_in_the_git_or_remote_sections_is_invalid_config() {
        for (text, key) in [
            ("git = 3", "git"),
            ("[git]\nbranch = 1", "git.branch"),
            ("[git]\nbranch = \"a..b\"", "git.branch"),
            ("[git]\nremote = 3", "git.remote"),
            ("[git]\nremote = \"-x\"", "git.remote"),
            ("remotes = 3\n[git]\nremote = \"/a.git\"", "remotes"),
            ("[git]\npush_on_integrate = 1", "git.push_on_integrate"),
            (
                "[git]\nremote = \"a\"\n[remotes.origin]\nurl = \"b\"\nbranch = \"main\"",
                "git.remote",
            ),
            ("[git]\nremotes = \"x\"", "git.remotes"),
            ("remotes = 3", "remotes"),
            ("[remotes]\norigin = 3", "remotes.origin"),
            (
                "[remotes.\"-x\"]\nurl = \"a\"\nbranch = \"main\"",
                "remotes.-x",
            ),
            ("[remotes.origin]\nbranch = \"main\"", "remotes.origin.url"),
            ("[remotes.origin]\nurl = \"a\"", "remotes.origin.branch"),
            (
                "[remotes.origin]\nurl = 3\nbranch = \"main\"",
                "remotes.origin.url",
            ),
            (
                "[remotes.origin]\nurl = \"-x\"\nbranch = \"main\"",
                "remotes.origin.url",
            ),
            (
                "[remotes.origin]\nurl = \"a\"\nbranch = \"a b\"",
                "remotes.origin.branch",
            ),
            (
                "[remotes.origin]\nurl = \"a\"\nbranch = \"main\"\npush_on_integrate = \"yes\"",
                "remotes.origin.push_on_integrate",
            ),
            (
                "[remotes.origin]\nurl = \"a\"\nbranch = \"main\"\nkind = \"x\"",
                "remotes.origin.kind",
            ),
        ] {
            let error = ProjectConfig::from_toml(text).unwrap_err();
            assert_eq!(error.code(), "invalid_config", "{text}");
            assert_eq!(
                error.details().cloned().map(serde_json::Value::Object),
                Some(serde_json::json!({"key": key})),
                "{text}"
            );
        }
        let twice = ProjectConfig::from_toml(
            "[git]\nremote = \"a\"\n[remotes.origin]\nurl = \"b\"\nbranch = \"main\"",
        )
        .unwrap_err();
        assert!(twice.hint().unwrap().contains("delete remote"));
        let secret = "https://user:token@example.com/app.git\n";
        let error = check_remote(secret).unwrap_err();
        assert!(!error.message().contains("token"));
    }

    #[test]
    fn the_main_section_lets_fold_run_the_main_agent() {
        assert!(!ProjectConfig::default().main.supervised);
        let on = ProjectConfig::from_toml("[main]\nsupervised = true\n").unwrap();
        assert!(on.main.supervised);
        assert!(
            !ProjectConfig::from_toml("[main]\n")
                .unwrap()
                .main
                .supervised
        );
        let settings = on.role(Role::Main);
        assert_eq!(settings.cache_ttl, CacheTtl::OneHour);
        assert_eq!(settings.idle_minutes, None);
        assert_eq!(settings.handoff_at, Some(HandoffAt::Default));
        let model = ProjectConfig::from_toml("[roles.main]\nmodel = \"opus\"\nhandoff_at = 50\n")
            .unwrap()
            .role(Role::Main);
        assert_eq!(model.model.as_deref(), Some("opus"));
        assert_eq!(model.handoff_at, Some(HandoffAt::Percent(50)));
        for (text, key) in [
            ("main = true", "main"),
            ("[main]\nsupervised = 1", "main.supervised"),
            ("[main]\nname = \"main\"", "main.name"),
            ("[roles.main]\nidle_minutes = 5", "roles.main.idle_minutes"),
        ] {
            let error = ProjectConfig::from_toml(text).unwrap_err();
            assert_eq!(error.code(), "invalid_config", "{text}");
            assert_eq!(
                error.details().cloned().map(serde_json::Value::Object),
                Some(serde_json::json!({"key": key})),
                "{text}"
            );
        }
    }

    #[test]
    fn the_review_section_switches_human_review_of_every_proposal_task() {
        assert!(!ProjectConfig::default().review.human_review_all);
        let on = ProjectConfig::from_toml("[review]\nhuman_review_all = true\n").unwrap();
        assert!(on.review.human_review_all);
        assert_eq!(on.integration, IntegrationConfig::default());
        let off = ProjectConfig::from_toml("[review]\nhuman_review_all = false\n").unwrap();
        assert!(!off.review.human_review_all);
        let absent = ProjectConfig::from_toml("[review]\n").unwrap();
        assert!(!absent.review.human_review_all);
        assert!(
            !ProjectConfig::from_toml("")
                .unwrap()
                .review
                .human_review_all
        );
        for (text, key) in [
            ("review = true", "review"),
            ("[review]\nhuman_review_all = 1", "review.human_review_all"),
            (
                "[review]\nhuman_review_all = \"true\"",
                "review.human_review_all",
            ),
            ("[review]\nall = true", "review.all"),
        ] {
            let error = ProjectConfig::from_toml(text).unwrap_err();
            assert_eq!(error.code(), "invalid_config", "{text}");
            assert_eq!(
                error.details().cloned().map(serde_json::Value::Object),
                Some(serde_json::json!({"key": key})),
                "{text}"
            );
        }
    }

    #[test]
    fn the_integration_section_switches_automatic_integration() {
        assert!(ProjectConfig::default().integration.automatic);
        let off = ProjectConfig::from_toml("[integration]\nautomatic = false\n").unwrap();
        assert!(!off.integration.automatic);
        assert_eq!(off.git, GitConfig::default());
        let defaults = ProjectConfig::from_toml("[integration]\n").unwrap();
        assert!(defaults.integration.automatic);
        for (text, key) in [
            ("integration = true", "integration"),
            ("[integration]\nautomatic = 1", "integration.automatic"),
            ("[integration]\nauto = true", "integration.auto"),
        ] {
            let error = ProjectConfig::from_toml(text).unwrap_err();
            assert_eq!(error.code(), "invalid_config", "{text}");
            assert_eq!(
                error.details().cloned().map(serde_json::Value::Object),
                Some(serde_json::json!({"key": key})),
                "{text}"
            );
        }
    }

    #[test]
    fn the_unnamed_remote_of_the_git_section_is_origin() {
        let config = ProjectConfig::from_toml(
            "[git]\nremote = \"../app.git\"\nbranch = \"trunk\"\npush_on_integrate = true\n[remotes.backup]\nurl = \"/b.git\"\nbranch = \"main\"\n",
        )
        .unwrap();
        assert_eq!(config.git.branch, "trunk");
        assert_eq!(
            config.remotes[UNNAMED_REMOTE],
            RemoteConfig {
                url: "../app.git".to_owned(),
                branch: "trunk".to_owned(),
                push_on_integrate: true,
            }
        );
        assert_eq!(config.remotes.len(), 2);
        let plain = ProjectConfig::from_toml("[git]\nremote = \"/a.git\"\n").unwrap();
        assert_eq!(plain.remotes[UNNAMED_REMOTE].branch, "main");
        assert!(!plain.remotes[UNNAMED_REMOTE].push_on_integrate);
        let switch_only = ProjectConfig::from_toml("[git]\npush_on_integrate = true\n").unwrap();
        assert!(switch_only.remotes.is_empty());
    }

    #[test]
    fn remote_names_are_plain_words() {
        for good in ["origin", "back-up", "a.b", "v_2", "A1"] {
            assert!(check_remote_name(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            ".a",
            "-a",
            "a..b",
            "a/b",
            "a b",
            "a:b",
            "x.lock",
            &"a".repeat(65),
        ] {
            assert_eq!(
                check_remote_name(bad).unwrap_err().code(),
                codes::INVALID_REQUEST,
                "{bad:?}"
            );
        }
    }

    #[test]
    fn branch_names_follow_the_git_rules() {
        for good in ["main", "release/1.0", "feature-x", "a_b", "v1@2"] {
            assert!(check_branch(good).is_ok(), "{good}");
        }
        for bad in [
            "", "@", "-x", "a..b", "a b", "a~1", "a^", "a:b", "a?", "a*", "a[", "a\\b", "a@{1}",
            "/a", "a/", "a//b", ".a", "a/.b", "a.lock", "a.", "a\nb",
        ] {
            assert_eq!(
                check_branch(bad).unwrap_err().code(),
                codes::INVALID_REQUEST,
                "{bad:?}"
            );
        }
        for bad in ["", "-u", "a\nb", "ext::sh -c touch% x", "EXT::sh", "fd::7"] {
            assert_eq!(
                check_remote(bad).unwrap_err().code(),
                codes::INVALID_REQUEST
            );
        }
        assert!(check_remote("git@example.com:app.git").is_ok());
        assert!(check_remote("https://example.com/ext::x.git").is_ok());
        assert!(check_remote("gcrypt::https://example.com/app.git").is_ok());
    }
}
