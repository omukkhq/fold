use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use fold_core::accounts::{
    AccountName, DEFAULT_ACCOUNT, SwitchLaunch, SwitchOutcome, SwitchResult, switch_result,
};
use fold_core::config::{
    ACCOUNT_KEY, ACCOUNTS_SECTION, ANTHROPIC, ROLES_SECTION, Runtime, is_provider,
};
use fold_core::effort::Effort;
use fold_core::events::types;
use fold_core::profiles::looks_like_credential;
use fold_core::{
    Actor, AgentName, FoldError, NewEvent, ProjectConfig, Role, Timestamp, codes, policy,
};
use fold_store::agents::routes::Route;
use fold_store::agents::{self, WorkerProcessRow};
use fold_vcs::atomic::EditLock;
use serde_json::{Value, json};
use toml_edit::{DocumentMut, InlineTable, Item, Table, TableLike, value};

use super::super::{AgentError, AgentService, accounts};
use super::WorkerFacts;
use super::limits::{REWRITE, joined, replace, restore};
use crate::services::events::EventBuffer;
use crate::support::config_io;

/// The project's Anthropic account and the accounts of the host it can choose, by name only: `default`, Claude Code's own login, first while that login is on the host, then the host's Claude Code accounts in name order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectAccount {
    pub account: AccountName,
    pub accounts: Vec<AccountName>,
}

/// One login a project can select for a provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountChoice {
    pub name: AccountName,
    /// The harnesses this account holds a login of, Claude Code first; empty for `default`, which is each harness's own login.
    pub runtimes: Vec<Runtime>,
    /// Whether the account holds a login of every harness that a role on the provider runs on now, and none of them is drained or disabled.
    pub usable: bool,
    /// Where each login of the account stands, in the order of `runtimes`.
    pub logins: Vec<ChoiceLogin>,
}

/// How fold holds one login of an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginKind {
    /// A `claude setup-token` token that fold stores and gives to workers in their environment.
    SetupToken,
    /// A Claude Code login in a private folder of its own.
    Native,
    /// A login in a private omp profile.
    Omp,
}

/// One login of an account choice: its harness, how fold holds it, its state and whether fold verified it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceLogin {
    pub runtime: Runtime,
    pub kind: LoginKind,
    pub status: accounts::lifecycle::LoginStatus,
}

/// The selection of one provider and the logins the host holds for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderAccounts {
    pub provider: String,
    /// `default` when the project selects none.
    pub account: AccountName,
    pub choices: Vec<AccountChoice>,
    /// The runtimes of the roles whose model goes to this provider.
    pub runtimes: Vec<Runtime>,
}

/// The first turn of a worker that a person started again after it failed on the project's new account.
pub const SWITCH_RETRY_TURN: &str = "fold started you again after the project's account changed and your earlier start failed. Check your claims, your inbox and your workspace, then continue your work.";

/// One agent that a provider's latest saved selection concerns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchAgent {
    pub agent: AgentName,
    pub outcome: SwitchOutcome,
    /// Why a failed agent failed, as its row keeps it.
    pub reason: Option<String>,
}

/// What the latest selection a person saved for a provider achieved, while the project still selects that account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountSwitch {
    /// The account the selection replaced; `None` when it was no account name.
    pub previous: Option<AccountName>,
    pub by: String,
    pub selected_at: Timestamp,
    pub result: SwitchResult,
    /// The managed agents on the provider, in name order.
    pub agents: Vec<SwitchAgent>,
}

fn planned_provider(row: &WorkerProcessRow) -> Option<&str> {
    row.planned_runtime
        .provider_of(row.planned_model.as_deref())
}

/// The provider a worker's selection is: the one of its latest launch in its session while it runs, and the one its assignment plans when it has no process, since its next start launches the plan, which Continue with current role settings can have moved to another provider.
fn worker_provider<'a>(row: &'a WorkerProcessRow, route: Option<&'a Route>) -> Option<&'a str> {
    match route {
        Some(route) if row.state.is_running() => route.runtime.provider_of(route.model.as_deref()),
        _ => planned_provider(row),
    }
}

/// Each provider's [`AccountSwitch`], read from its latest saved selection, the workers' rows and launches, and `proven`, the workers whose latest launch ran a successful turn. A provider whose config names another account than its latest saved selection, as after a hand edit, has none.
pub(crate) fn account_switches(
    config: &ProjectConfig,
    selections: Vec<agents::AccountSelectionRow>,
    workers: &[WorkerProcessRow],
    facts: &WorkerFacts<'_>,
    proven: &HashSet<i64>,
) -> BTreeMap<String, AccountSwitch> {
    let mut switches = BTreeMap::new();
    for selection in selections {
        if account_name(config, &selection.provider) != selection.new_account.as_str() {
            continue;
        }
        let provider = Some(selection.provider.as_str());
        let mut members: Vec<SwitchAgent> = workers
            .iter()
            .filter_map(|row| {
                let route = facts.route_of(row).map(|(route, _)| route);
                if worker_provider(row, route) != provider {
                    return None;
                }
                let on_provider =
                    |route: &&Route| route.runtime.provider_of(route.model.as_deref()) == provider;
                // A worker whose assignment Continue moved here after it failed on another provider never launched on this one: its failure is none of this selection's.
                if route.is_some_and(|route| !on_provider(&route)) {
                    return None;
                }
                // An idle lead with no work keeps no process; its latest launch still names the login it moved to.
                let launch = route.filter(on_provider).map(|route| SwitchLaunch {
                    account: &route.account,
                    proven: proven.contains(&row.id),
                });
                let outcome = fold_core::accounts::switch_outcome(
                    row.state,
                    row.stopped_at,
                    row.failed_reason.as_deref(),
                    launch,
                    &selection.new_account,
                    selection.selected_at,
                )?;
                Some(SwitchAgent {
                    agent: row.agent.clone(),
                    reason: (outcome == SwitchOutcome::Failed)
                        .then(|| row.failed_reason.clone())
                        .flatten(),
                    outcome,
                })
            })
            .collect();
        members.sort_by(|a, b| a.agent.cmp(&b.agent));
        switches.insert(
            selection.provider,
            AccountSwitch {
                previous: selection.old_account,
                by: selection.actor,
                selected_at: selection.selected_at,
                result: switch_result(members.iter().map(|member| member.outcome)),
                agents: members,
            },
        );
    }
    switches
}

pub(crate) struct RoleChange {
    pub role: Role,
    pub runtime: Runtime,
    pub model: Option<String>,
    /// `None` keeps the effort the file has, for a client that does not know efforts.
    pub effort: Option<EffortChange>,
    pub expected_runtime: Runtime,
    pub expected_model: Option<String>,
    pub expected_account: Option<String>,
}

/// A role's new effort and the effort the human saw, which the file must still hold. `None` is fold's default effort.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EffortChange {
    pub effort: Option<Effort>,
    pub expected: Option<Effort>,
}

pub(crate) enum SettingsChange {
    Account {
        provider: String,
        /// `None` selects `default`, the harness's own login.
        account: Option<AccountName>,
        expected_account: Option<String>,
    },
    Roles {
        roles: Vec<RoleChange>,
        confirm_provider_change: bool,
    },
}

/// The roles that a planned config sends to each provider, which a save checks before it writes. An unavailable provider must not prevent a repair of another route or a move away from that provider.
#[derive(Default)]
struct Destinations {
    /// Some role runs on Claude Code with the Anthropic account.
    claude: bool,
    /// The provider, model and effort of each omp role whose login a save checks.
    omp: Vec<(String, String, Option<Effort>)>,
    /// A named account selected for a provider no role uses yet: it must exist on the host.
    named: Option<(String, AccountName)>,
}

struct Planned {
    config: ProjectConfig,
    write: Option<(String, Value)>,
    check: Destinations,
    /// The provider, the replaced account when it is a name, and the new account of a changed account selection.
    selection: Option<(String, Option<AccountName>, AccountName)>,
}

fn stale() -> FoldError {
    FoldError::new(codes::STALE_VERSION, "the project's agent settings changed")
        .with_hint("refresh Settings and check the selected accounts and roles before saving again")
}

fn account_name<'a>(config: &'a ProjectConfig, provider: &str) -> &'a str {
    config
        .account_for(provider)
        .map_or(DEFAULT_ACCOUNT, AccountName::as_str)
}

fn check_selection(
    config: &ProjectConfig,
    provider: &str,
    expected: Option<&str>,
) -> Result<(), FoldError> {
    if expected.is_some_and(|name| {
        let name = if name.is_empty() {
            DEFAULT_ACCOUNT
        } else {
            name
        };
        name != account_name(config, provider)
    }) {
        return Err(stale());
    }
    Ok(())
}

fn set_text(table: &mut dyn TableLike, key: &str, text: Option<&str>) {
    let Some(text) = text else {
        table.remove(key);
        return;
    };
    if let Some(existing) = table.get_mut(key).and_then(Item::as_value_mut) {
        let mut replacement = toml_edit::Value::from(text);
        *replacement.decor_mut() = existing.decor().clone();
        *existing = replacement;
    } else {
        table.insert(key, value(text));
    }
}

fn section<'a>(
    document: &'a mut DocumentMut,
    name: &str,
) -> Result<&'a mut dyn TableLike, FoldError> {
    document
        .entry(name)
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or_else(|| FoldError::new(codes::INVALID_CONFIG, format!("{name} must be a table")))
}

fn role_section(document: &mut DocumentMut, role: Role) -> Result<&mut dyn TableLike, FoldError> {
    let root = document.entry(ROLES_SECTION).or_insert_with(|| {
        let mut table = Table::new();
        table.set_implicit(true);
        Item::Table(table)
    });
    let inline = root.is_inline_table();
    let invalid = || FoldError::new(codes::INVALID_CONFIG, "each role must be a table");
    let roles = root.as_table_like_mut().ok_or_else(invalid)?;
    let key = role.as_str();
    if !roles.contains_key(key) {
        let section = if inline {
            value(InlineTable::new())
        } else {
            Item::Table(Table::new())
        };
        roles.insert(key, section);
    }
    roles
        .get_mut(key)
        .and_then(Item::as_table_like_mut)
        .ok_or_else(invalid)
}

fn edit_roles(
    document: &mut DocumentMut,
    config: &ProjectConfig,
    roles: &[RoleChange],
    confirm_provider_change: bool,
    check: &mut Destinations,
) -> Result<Option<Value>, FoldError> {
    if roles.is_empty() || roles.len() > Role::ALL.len() {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            "supply the changed roles, each once",
        ));
    }
    let mut changes = Vec::new();
    for (index, row) in roles.iter().enumerate() {
        if roles[..index].iter().any(|other| other.role == row.role) {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                "a role occurs more than once",
            ));
        }
        let section = config.roles.get(row.role.as_str());
        let runtime = section.and_then(|s| s.runtime).unwrap_or_default();
        let model = section.and_then(|s| s.model.as_deref());
        let effort = section.and_then(|s| s.effort);
        let EffortChange {
            effort: new_effort,
            expected: expected_effort,
        } = row.effort.unwrap_or(EffortChange {
            effort,
            expected: effort,
        });
        if model.is_some_and(|model| !runtime.admits_model(model)) {
            return Err(
                FoldError::new(codes::INVALID_CONFIG, "the role has an unsupported model")
                    .with_hint("correct the model in .fold/config.toml before changing this role"),
            );
        }
        if runtime != row.expected_runtime
            || model != row.expected_model.as_deref()
            || effort != expected_effort
        {
            return Err(stale());
        }
        let moved = runtime != row.runtime || model != row.model.as_deref();
        if !moved && effort == new_effort {
            continue;
        }
        if row.role == Role::Main && !config.main.supervised {
            return Err(FoldError::new(
                codes::MAIN_NOT_SUPERVISED,
                "the personal main session is not managed by fold",
            ));
        }
        if let Some(new) = new_effort.filter(|new| !new.accepted(row.runtime)) {
            return Err(FoldError::new(
                codes::INVALID_CONFIG,
                format!(
                    "{} takes no effort {new}; choose one of {}",
                    row.runtime.label(),
                    Effort::choices(row.runtime)
                ),
            )
            .with_hint("choose an effort of the role's runtime, or the default"));
        }
        row.runtime
            .check_models(row.role, row.model.as_deref(), [])?;
        if row.model.as_deref() == Some("fold-dev-stub") && !cfg!(feature = "dev-launcher") {
            return Err(FoldError::new(
                codes::INVALID_CONFIG,
                "the development model requires the development launcher",
            )
            .with_hint("choose a Claude Code model for this role"));
        }
        let provider = row
            .runtime
            .provider_of(row.model.as_deref())
            .ok_or_else(|| FoldError::new(codes::INVALID_CONFIG, "the role names no provider"))?;
        check_selection(config, provider, row.expected_account.as_deref())?;
        // A new runtime is a new destination even on the same provider: another harness receives the work.
        if moved
            && (runtime != row.runtime || runtime.provider_of(model) != Some(provider))
            && (!confirm_provider_change || row.expected_account.is_none())
        {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                "confirm the new destination and its account before changing a role's runtime or provider",
            )
            .with_hint(
                "review the destination account and model, then send expected_account with the provider confirmation",
            ));
        }
        match (row.runtime, row.model.as_deref()) {
            (Runtime::Omp, Some(model)) => {
                check
                    .omp
                    .push((provider.to_owned(), model.to_owned(), new_effort));
            }
            _ => check.claude = true,
        }
        let table = role_section(document, row.role)?;
        if runtime != row.runtime {
            set_text(table, "runtime", Some(row.runtime.as_str()));
        }
        if model != row.model.as_deref() {
            set_text(table, "model", row.model.as_deref());
        }
        if effort != new_effort {
            set_text(table, "effort", new_effort.map(Effort::as_str));
        }
        changes.push(json!({
            "role": row.role.as_str(),
            "old": { "runtime": runtime, "model": model, "effort": effort },
            "new": { "runtime": row.runtime, "model": row.model, "effort": new_effort },
        }));
    }
    Ok((!changes.is_empty()).then(|| json!({ "roles": changes })))
}

fn edit_account(
    document: &mut DocumentMut,
    config: &ProjectConfig,
    provider: &str,
    account: Option<&AccountName>,
    expected_account: Option<&str>,
    check: &mut Destinations,
) -> Result<Option<Value>, FoldError> {
    if !is_provider(provider) {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            "a provider is an id as omp names it, such as anthropic or openai-codex",
        ));
    }
    let old = account_name(config, provider);
    let name = account.map(AccountName::as_str);
    let selected = name.unwrap_or(DEFAULT_ACCOUNT);
    // A request whose answer was lost finds its own selection in place: it changes nothing, so it is no conflict.
    if old != selected {
        check_selection(config, provider, expected_account)?;
    }
    if account.is_some_and(|name| looks_like_credential(name.as_str()) || name.is_default()) {
        return Err(FoldError::new(
            codes::INVALID_ACCOUNT_NAME,
            "choose a named account for this provider, or default",
        ));
    }
    // Even a re-selection must report a login that its roles cannot use.
    for role in Role::ALL {
        let settings = config.role(role);
        if settings.runtime.provider_of(settings.model.as_deref()) != Some(provider)
            || (role == Role::Main && !config.main.supervised)
        {
            continue;
        }
        match (settings.runtime, settings.model) {
            (Runtime::Omp, Some(model)) => {
                if !check
                    .omp
                    .iter()
                    .any(|(p, m, _)| p == provider && *m == model)
                {
                    check
                        .omp
                        .push((provider.to_owned(), model, settings.effort));
                }
            }
            _ => check.claude = true,
        }
    }
    if let Some(name) = account
        && !check.claude
        && check.omp.is_empty()
    {
        check.named = Some((provider.to_owned(), name.clone()));
    }
    if old == selected {
        return Ok(None);
    }
    if provider == ANTHROPIC {
        set_text(document.as_table_mut(), ACCOUNT_KEY, name);
    } else {
        let table = section(document, ACCOUNTS_SECTION)?;
        set_text(table, provider, name);
        if table.is_empty() {
            document.remove(ACCOUNTS_SECTION);
        }
    }
    Ok(Some(json!({
        "provider": provider,
        "old": Some(old).filter(|name| !looks_like_credential(name)),
        "new": selected,
    })))
}

/// Parse the complete result before writing so hand edits and Settings obey the same role restrictions.
fn plan(original: Option<&str>, change: &SettingsChange) -> Result<Planned, FoldError> {
    let text = original.unwrap_or_default();
    let mut config = ProjectConfig::from_toml(text)?;
    let mut document: DocumentMut = text.parse().map_err(|_| {
        FoldError::new(codes::INVALID_CONFIG, "config.toml is not valid TOML")
            .with_hint("fix .fold/config.toml before changing the project settings")
    })?;
    let mut check = Destinations::default();
    let data = match change {
        SettingsChange::Account {
            provider,
            account,
            expected_account,
        } => edit_account(
            &mut document,
            &config,
            provider,
            account.as_ref(),
            expected_account.as_deref(),
            &mut check,
        )?,
        SettingsChange::Roles {
            roles,
            confirm_provider_change,
        } => edit_roles(
            &mut document,
            &config,
            roles,
            *confirm_provider_change,
            &mut check,
        )?,
    };
    let selection = match change {
        SettingsChange::Account {
            provider, account, ..
        } if data.is_some() => {
            let old = AccountName::parse(account_name(&config, provider))
                .ok()
                .filter(|name| !looks_like_credential(name.as_str()));
            let new = account.clone().unwrap_or_else(AccountName::default_account);
            Some((provider.clone(), old, new))
        }
        _ => None,
    };
    let write = if let Some(data) = data {
        let text = document.to_string();
        config = ProjectConfig::from_toml(&text)?;
        Some((text, data))
    } else {
        None
    };
    Ok(Planned {
        config,
        write,
        check,
        selection,
    })
}

fn read_original(path: &Path) -> Result<Option<String>, FoldError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(config_io(&error)),
    }
}

/// The models omp lists for each login on the host, cached for a short while: listing runs omp once per login.
static CATALOGS: std::sync::LazyLock<Catalogs> = std::sync::LazyLock::new(Catalogs::default);

/// One login's models and when omp listed them.
type Listed = (std::time::Instant, Vec<accounts::omp::CatalogModel>);

/// The inode and time of change of the host's index of omp logins. Each change of it renames a new file into place.
type IndexMark = (u64, std::time::SystemTime);

#[derive(Default)]
struct CatalogState {
    /// The index of omp logins the entries were listed under.
    index: Option<IndexMark>,
    /// Counts each clearing, so a listing that started before one is not kept.
    generation: u64,
    /// By omp profile; `None` is omp's own login.
    entries: HashMap<Option<String>, Listed>,
}

#[derive(Default)]
struct Catalogs {
    state: tokio::sync::Mutex<CatalogState>,
}

const CATALOG_SECONDS: u64 = 300;

impl Catalogs {
    /// The models of the login in `profile`. A change of the index of omp logins, as `fld account login`, `link` or `remove` make, clears every entry; `fresh` lists the login again whatever is kept.
    async fn of(
        &self,
        profile: Option<&str>,
        index: Option<IndexMark>,
        fresh: bool,
    ) -> Result<Vec<accounts::omp::CatalogModel>, FoldError> {
        self.of_with(profile, index, fresh, || accounts::omp::catalog(profile))
            .await
    }

    async fn of_with<F: Future<Output = Result<Vec<accounts::omp::CatalogModel>, FoldError>>>(
        &self,
        profile: Option<&str>,
        index: Option<IndexMark>,
        fresh: bool,
        list: impl FnOnce() -> F,
    ) -> Result<Vec<accounts::omp::CatalogModel>, FoldError> {
        let key = profile.map(str::to_owned);
        let generation = {
            let mut state = self.state.lock().await;
            if state.index != index {
                state.entries.clear();
                state.index = index;
                state.generation += 1;
            }
            if !fresh
                && let Some((at, models)) = state.entries.get(&key)
                && at.elapsed().as_secs() < CATALOG_SECONDS
            {
                return Ok(models.clone());
            }
            state.generation
        };
        let models = list().await?;
        let mut state = self.state.lock().await;
        if state.generation == generation {
            state
                .entries
                .insert(key, (std::time::Instant::now(), models.clone()));
        }
        Ok(models)
    }
}

async fn index_mark(dir: Option<&Path>) -> Option<IndexMark> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = tokio::fs::metadata(accounts::omp::index_path(dir?))
        .await
        .ok()?;
    Some((meta.ino(), meta.modified().ok()?))
}

/// The thinking levels omp lists for `model` under the login of `profile`; `None` when omp lists no such model. A miss lists the login again, as a save does.
pub(super) async fn omp_levels(
    dir: Option<&Path>,
    profile: Option<&str>,
    model: &str,
) -> Result<Option<Vec<String>>, FoldError> {
    let index = index_mark(dir).await;
    let find = |listed: Vec<accounts::omp::CatalogModel>| {
        listed
            .into_iter()
            .find(|found| found.selector == model)
            .map(|found| found.thinking)
    };
    Ok(match find(CATALOGS.of(profile, index, false).await?) {
        Some(levels) => Some(levels),
        None => find(CATALOGS.of(profile, index, true).await?),
    })
}

fn not_listed(model: &str, provider: &str) -> FoldError {
    FoldError::new(
        codes::OMP_MODEL_NOT_LISTED,
        format!("omp lists no model {model} for the selected {provider} login"),
    )
    .with_hint(format!(
        "choose a model that `omp models {provider}` lists, or sign omp in to {provider} and select that login in Settings → Accounts; fold read omp's list again for this save"
    ))
}

/// What a save checked for one omp role: the login it binds, and for a registered login the binding a commit compares under the host lock.
struct CheckedOmp {
    registered: Option<accounts::omp::Binding>,
}

impl AgentService {
    /// [`account_switches`] of the saved selections.
    pub(crate) async fn switches_of(
        &self,
        config: &ProjectConfig,
        workers: &[WorkerProcessRow],
        facts: &WorkerFacts<'_>,
    ) -> Result<BTreeMap<String, AccountSwitch>, AgentError> {
        let selections = agents::latest_selections(self.store.read()).await?;
        if selections.is_empty() {
            return Ok(BTreeMap::new());
        }
        let proven = agents::proven_launches(self.store.read()).await?;
        Ok(account_switches(
            config, selections, workers, facts, &proven,
        ))
    }

    /// Starts again, in its own session, each of `agents` that failed after the provider's latest saved selection, which must still be `expected_account`; an agent that is no longer failed, as after a retry whose answer was lost, is left as it is. Each start reads the selection again, so an agent whose login is still broken fails again and stays in the list.
    pub(crate) async fn retry_switch(
        &self,
        actor: &Actor,
        provider: &str,
        expected_account: &str,
        agents: &[AgentName],
    ) -> Result<ProjectConfig, AgentError> {
        policy::can_set_account(&self.starter(actor).await?).map_err(FoldError::from)?;
        let paths = self.config_paths().ok_or_else(|| {
            FoldError::new(
                codes::INTERNAL_ERROR,
                "this service knows no project folder",
            )
        })?;
        let config = crate::services::projects::load_config(paths).await?;
        check_selection(&config, provider, Some(expected_account))?;
        let switches = self.current_switches(&config).await?;
        let switch = switches.get(provider).ok_or_else(|| {
            FoldError::new(
                codes::INVALID_REQUEST,
                "no saved selection of this provider is in force",
            )
            .with_hint("select the account in Settings → Accounts")
        })?;
        let mut first_error = None;
        for agent in agents {
            let failed = switch
                .agents
                .iter()
                .any(|member| &member.agent == agent && member.outcome == SwitchOutcome::Failed);
            if !failed {
                continue;
            }
            if let Err(error) = self
                .resume_worker(actor, agent, SWITCH_RETRY_TURN.to_owned())
                .await
            {
                // A retry sent twice at once finds the agent started by the other one: the agent is served, so this retry did no wrong.
                if self
                    .get_worker(agent)
                    .await
                    .is_ok_and(|row| row.state != fold_core::WorkerState::Failed)
                {
                    continue;
                }
                tracing::warn!(%agent, code = super::code_of(&error), "could not start a worker again on the selected account");
                first_error.get_or_insert(error);
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(config),
        }
    }

    /// [`AgentService::switches_of`] the current workers.
    pub(crate) async fn current_switches(
        &self,
        config: &ProjectConfig,
    ) -> Result<BTreeMap<String, AccountSwitch>, AgentError> {
        let workers = self.list_current_workers().await?;
        let facts = self.worker_facts(&workers).await?;
        self.switches_of(config, &workers, &facts).await
    }

    pub(super) fn accounts_dir(&self) -> Option<PathBuf> {
        self.workers.as_ref()?.accounts_dir()
    }

    /// The account `.fold/config.toml` names for Anthropic, `default` without one, which shows even when Claude Code's own login is gone, and the Claude Code accounts a person can choose: `default` while that login is on the host (see [`super::Supervisor::claude_login`]), then the host's accounts. A file that cannot be read names `default`; accounts that cannot be read list none.
    pub async fn project_account(&self) -> ProjectAccount {
        self.project_account_for(self.worker_config().await.as_ref())
            .await
    }

    pub(crate) async fn project_account_for(
        &self,
        config: Option<&ProjectConfig>,
    ) -> ProjectAccount {
        let account = config
            .and_then(|config| config.account.clone())
            .unwrap_or_else(AccountName::default_account);
        let host: Vec<AccountName> = match self.accounts_dir() {
            Some(dir) => tokio::task::spawn_blocking(move || accounts::available(&dir))
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default()
                .into_iter()
                .map(|entry| entry.name)
                .collect(),
            None => Vec::new(),
        };
        let login = match &self.workers {
            Some(workers) => workers.claude_login().await,
            None => false,
        };
        let accounts = login
            .then(AccountName::default_account)
            .into_iter()
            .chain(host)
            .collect();
        ProjectAccount { account, accounts }
    }

    /// The selection and choices of every provider the project or the host names: Anthropic, the providers of the roles' models, the providers of `[accounts]` and those of the host's omp logins. Registration alone does not establish a live login.
    pub(crate) async fn provider_accounts(
        &self,
        config: Option<&ProjectConfig>,
    ) -> Vec<ProviderAccounts> {
        self.provider_accounts_with(config, None).await
    }

    /// [`AgentService::provider_accounts`] that also lists `extra`, a provider the project has just stopped naming.
    pub(crate) async fn provider_accounts_with(
        &self,
        config: Option<&ProjectConfig>,
        extra: Option<&str>,
    ) -> Vec<ProviderAccounts> {
        let default_config = ProjectConfig::default();
        let config = config.unwrap_or(&default_config);
        let claude = self.project_account_for(Some(config)).await;
        let omp: Vec<accounts::omp::Registration> = match self.accounts_dir() {
            Some(dir) => tokio::task::spawn_blocking(move || accounts::omp::list(&dir))
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default(),
            None => Vec::new(),
        };
        let (claude_logins, statuses) = match self.accounts_dir() {
            Some(dir) => tokio::task::spawn_blocking(move || {
                (
                    accounts::list(&dir).unwrap_or_default(),
                    accounts::lifecycle::statuses(&dir).ok(),
                )
            })
            .await
            .unwrap_or_default(),
            None => (Vec::new(), None),
        };
        let login_of = |runtime: Runtime, provider: &str, name: &AccountName| {
            let key = accounts::lifecycle::LoginKey::new(runtime, provider, name);
            let (kind, added_at) = match runtime {
                Runtime::Claude => {
                    let found = claude_logins.iter().find(|entry| &entry.name == name)?;
                    let kind = if found.native {
                        LoginKind::Native
                    } else {
                        LoginKind::SetupToken
                    };
                    (kind, found.added_at)
                }
                Runtime::Omp => {
                    let found = omp
                        .iter()
                        .find(|login| &login.name == name && login.provider == provider)?;
                    (LoginKind::Omp, found.added_at)
                }
            };
            // A lifecycle file that cannot be read shows each login disabled, as every launch then treats it.
            let status = statuses.as_ref().map_or_else(
                || accounts::lifecycle::LoginStatus {
                    state: fold_core::accounts::LoginState::Disabled,
                    ..Default::default()
                },
                |found| found.of(&key, added_at),
            );
            Some(ChoiceLogin {
                runtime,
                kind,
                status,
            })
        };
        let mut providers: BTreeSet<String> = BTreeSet::from([ANTHROPIC.to_owned()]);
        providers.extend(config.accounts.keys().cloned());
        providers.extend(extra.map(str::to_owned));
        providers.extend(omp.iter().map(|login| login.provider.clone()));
        for role in Role::ALL {
            let settings = config.role(role);
            if let Some(provider) = settings.runtime.provider_of(settings.model.as_deref()) {
                providers.insert(provider.to_owned());
            }
        }
        providers
            .into_iter()
            .map(|provider| {
                let runtimes = config.provider_runtimes(&provider);
                let anthropic = provider == ANTHROPIC;
                let offer_default = !anthropic
                    || claude.accounts.first().is_some_and(AccountName::is_default)
                    || runtimes.contains(&Runtime::Omp);
                // One choice per name: a name can hold a Claude Code login and an omp login of Anthropic.
                let mut parts: BTreeMap<AccountName, accounts::Parts> = BTreeMap::new();
                if anthropic {
                    for name in claude.accounts.iter().filter(|name| !name.is_default()) {
                        parts.entry(name.clone()).or_default().claude = true;
                    }
                }
                for login in omp.iter().filter(|login| login.provider == provider) {
                    parts.entry(login.name.clone()).or_default().omp = true;
                }
                let choices: Vec<AccountChoice> = offer_default
                    .then(|| AccountChoice {
                        name: AccountName::default_account(),
                        runtimes: Vec::new(),
                        usable: true,
                        logins: Vec::new(),
                    })
                    .into_iter()
                    .chain(parts.into_iter().map(|(name, held)| {
                        let logins: Vec<ChoiceLogin> = held
                            .runtimes()
                            .into_iter()
                            .filter_map(|runtime| login_of(runtime, &provider, &name))
                            .collect();
                        let open = logins.iter().all(|login| {
                            login.status.state == fold_core::accounts::LoginState::Active
                        });
                        AccountChoice {
                            runtimes: held.runtimes(),
                            usable: open && runtimes.iter().all(|runtime| held.has(*runtime)),
                            logins,
                            name,
                        }
                    }))
                    .collect();
                ProviderAccounts {
                    account: config
                        .account_for(&provider)
                        .cloned()
                        .unwrap_or_else(AccountName::default_account),
                    provider,
                    choices,
                    runtimes,
                }
            })
            .collect()
    }

    /// The thinking levels omp lists for an omp role's `model` under the login the project selects for its provider; `None` when omp lists no such model. The login itself is checked when a save selects it and when a worker starts on it.
    pub(crate) async fn omp_model_levels(
        &self,
        config: &ProjectConfig,
        model: &str,
    ) -> Result<Option<Vec<String>>, AgentError> {
        let binding = self.supervisor()?.omp_binding(config, Some(model)).await?;
        Ok(omp_levels(
            self.accounts_dir().as_deref(),
            binding.profile.as_deref(),
            model,
        )
        .await?)
    }

    /// The chat models omp lists for omp's own login and for each registered omp login, each login's models only of its own provider. A login whose models cannot be read lists none.
    pub(crate) async fn omp_models(&self) -> Result<Vec<accounts::omp::CatalogModel>, FoldError> {
        let catalogs = &*CATALOGS;
        let dir = self.accounts_dir();
        let index = index_mark(dir.as_deref()).await;
        let mut models = catalogs.of(None, index, false).await?;
        let logins: Vec<accounts::omp::Registration> = match dir {
            Some(dir) => {
                joined(tokio::task::spawn_blocking(move || accounts::omp::list(&dir)).await)?
            }
            None => Vec::new(),
        };
        for login in logins {
            let Ok(listed) = catalogs.of(Some(&login.profile), index, false).await else {
                continue;
            };
            for model in listed {
                if model.provider == login.provider
                    && !models.iter().any(|known| known.selector == model.selector)
                {
                    models.push(model);
                }
            }
        }
        models.sort_by(|a, b| a.selector.cmp(&b.selector));
        Ok(models)
    }

    /// The accounts whose login a worker's turn found refused, unless the account got a token newer than its newest refusal: a switch to one of them is no fix. Claude Code's own login stays refused until a turn on it is answered, since fold cannot tell a new login of it from the old one here.
    pub(in crate::services::agents::workers) async fn refused_accounts(
        &self,
    ) -> BTreeSet<AccountName> {
        let Ok(refusals) = agents::refused_logins(self.store.read()).await else {
            return BTreeSet::new();
        };
        if refusals.is_empty() {
            return BTreeSet::new();
        }
        let added: HashMap<AccountName, Timestamp> = match self.accounts_dir() {
            Some(dir) => tokio::task::spawn_blocking(move || accounts::list(&dir))
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default()
                .into_iter()
                .map(|entry| (entry.name, entry.added_at))
                .collect(),
            None => HashMap::new(),
        };
        refusals
            .into_iter()
            .filter(|(account, refused_at)| {
                added
                    .get(account)
                    .is_none_or(|added_at| added_at <= refused_at)
            })
            .map(|(account, _)| account)
            .collect()
    }

    async fn check_claude_account(&self, account: Option<&AccountName>) -> Result<(), FoldError> {
        let Some(name) = account else {
            let login = match &self.workers {
                Some(workers) => workers.claude_login().await,
                None => false,
            };
            if !login {
                return Err(accounts::default_not_found());
            }
            return Ok(());
        };
        let dir = self
            .accounts_dir()
            .ok_or_else(|| accounts::not_found(name))?;
        let lookup = name.clone();
        // The omp index is read only to name a refusal, so a broken one never stops a Claude Code selection.
        let omp_only = joined(
            tokio::task::spawn_blocking(move || {
                Ok(if accounts::has_claude(&dir, &lookup)? {
                    None
                } else {
                    Some(accounts::parts(&dir, ANTHROPIC, &lookup)?.omp)
                })
            })
            .await,
        )?;
        match omp_only {
            None => Ok(()),
            Some(true) => Err(accounts::runtime_mismatch(Runtime::Claude, ANTHROPIC, name)),
            Some(false) => Err(accounts::not_found(name)),
        }
    }

    /// Check the login of one omp role now: its identity and RPC credential with the role's model, that omp lists the model for that login, and that the model lists the role's effort.
    async fn check_omp(
        &self,
        config: &ProjectConfig,
        provider: &str,
        model: &str,
        effort: Option<Effort>,
    ) -> Result<CheckedOmp, FoldError> {
        let (binding, registered) = match config.account_for(provider).cloned() {
            None => (accounts::omp::default_binding(provider, model).await?, None),
            Some(name) => {
                let dir = self
                    .accounts_dir()
                    .ok_or_else(|| accounts::not_found(&name))?;
                let owned = provider.to_owned();
                let binding = joined(
                    tokio::task::spawn_blocking(move || accounts::named_omp(&dir, &owned, &name))
                        .await,
                )?;
                accounts::omp::verify(&binding, model).await?;
                (binding.clone(), Some(binding))
            }
        };
        let index = index_mark(self.accounts_dir().as_deref()).await;
        let profile = binding.profile.as_deref();
        let find = |listed: Vec<accounts::omp::CatalogModel>| {
            listed.into_iter().find(|found| found.selector == model)
        };
        // A login omp got after the last listing can list the model now, so a miss lists the login again before the refusal.
        let found = match find(CATALOGS.of(profile, index, false).await?) {
            Some(found) => found,
            None => find(CATALOGS.of(profile, index, true).await?)
                .ok_or_else(|| not_listed(model, provider))?,
        };
        if let Some(effort) = effort.filter(|effort| !effort.listed(&found.thinking)) {
            return Err(accounts::omp::effort_not_listed(
                model,
                effort,
                &found.thinking,
            ));
        }
        Ok(CheckedOmp { registered })
    }

    /// Serialize account and role edits with limit changes and `fld remote`.
    /// Compare only the selections the operator saw, then preserve unrelated
    /// edits. Only account changes wake workers; role edits affect new work.
    pub(crate) async fn save_settings(
        &self,
        actor: &Actor,
        change: SettingsChange,
    ) -> Result<ProjectConfig, AgentError> {
        let starter = self.starter(actor).await?;
        policy::can_set_account(&starter).map_err(FoldError::from)?;
        let path = self
            .config_paths()
            .ok_or_else(|| {
                FoldError::new(
                    codes::INTERNAL_ERROR,
                    "this service knows no project folder",
                )
            })?
            .config();
        let kind = match &change {
            SettingsChange::Account { .. } => types::WORKERS_ACCOUNT_CHANGED,
            SettingsChange::Roles { .. } => types::WORKERS_ROLES_CHANGED,
        };
        // Check each destination without holding the settings lock or the store writer: a check runs omp. Recheck registrations under the host lock at commit.
        let (candidate, current) = {
            let path = path.clone();
            let change_ref = &change;
            let original = joined(tokio::task::spawn_blocking(move || read_original(&path)).await)?;
            let current = original
                .as_deref()
                .and_then(|text| ProjectConfig::from_toml(text).ok());
            (plan(original.as_deref(), change_ref)?, current)
        };
        let mut verified = Vec::new();
        for (provider, model, effort) in &candidate.check.omp {
            let checked = self
                .check_omp(&candidate.config, provider, model, *effort)
                .await?;
            verified.push((provider.clone(), checked.registered));
        }
        if let SettingsChange::Account {
            provider,
            account: Some(name),
            ..
        } = &change
            && current
                .as_ref()
                .and_then(|config| config.account_for(provider))
                != Some(name)
        {
            self.check_login_open(provider, name).await?;
        }
        if let Some((provider, name)) = &candidate.check.named {
            let dir = self
                .accounts_dir()
                .ok_or_else(|| accounts::not_found(name))?;
            let (owned, lookup) = (provider.clone(), name.clone());
            let found = joined(
                tokio::task::spawn_blocking(move || {
                    let held = accounts::parts(&dir, &owned, &lookup)?;
                    Ok(if held.omp {
                        Some(Some(accounts::named_omp(&dir, &owned, &lookup)?))
                    } else if held.claude {
                        Some(None)
                    } else {
                        None
                    })
                })
                .await,
            )?;
            match found {
                None => return Err(accounts::not_found(name).into()),
                Some(Some(binding)) => {
                    accounts::omp::verify_listed(&binding).await?;
                    verified.push((provider.clone(), Some(binding)));
                }
                Some(None) => {}
            }
        }
        let _rewrite = REWRITE.lock().await;
        let (_file_lock, _account_lock, original, planned) = {
            let path = path.clone();
            let dir = self.accounts_dir();
            joined(
                tokio::task::spawn_blocking(move || {
                    // A deleted project must not get its `.fold/` directory back.
                    if !path.parent().is_some_and(Path::is_dir) {
                        return Err(config_io(&std::io::ErrorKind::NotFound.into()));
                    }
                    let file = EditLock::acquire(&path).map_err(|error| config_io(&error))?;
                    let original = read_original(&path)?;
                    let planned = plan(original.as_deref(), &change)?;
                    let unchecked = planned.check.omp.iter().any(|(provider, _, _)| {
                        !verified.iter().any(|(checked, _)| checked == provider)
                    });
                    if unchecked {
                        return Err(stale());
                    }
                    let account = if verified.iter().any(|(_, registered)| registered.is_some()) {
                        let dir = dir.as_deref().ok_or_else(stale)?;
                        let lock = accounts::omp::lock(dir)?;
                        for (provider, registered) in &verified {
                            let current = match planned.config.account_for(provider) {
                                None => None,
                                Some(name) => Some(accounts::named_omp(dir, provider, name)?),
                            };
                            if &current != registered {
                                return Err(stale());
                            }
                        }
                        Some(lock)
                    } else {
                        None
                    };
                    Ok((file, account, original, planned))
                })
                .await,
            )?
        };
        if planned.check.claude {
            self.check_claude_account(planned.config.account_for(ANTHROPIC))
                .await?;
        }
        let Some((text, data)) = planned.write else {
            return Ok(planned.config);
        };
        let event = NewEvent::new(kind, actor.event_actor())?.data(data)?;
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let mut renamed = false;
        let written = self
            .store
            .write(async |tx| {
                buffer.append(tx, &event, now).await?;
                if let Some((provider, old, new)) = &planned.selection {
                    agents::record_selection(
                        tx,
                        provider,
                        old.as_ref(),
                        new,
                        actor.event_actor().as_str(),
                        now,
                    )
                    .await?;
                }
                let path = path.clone();
                joined(tokio::task::spawn_blocking(move || replace(&path, &text)).await)?;
                renamed = true;
                #[cfg(feature = "failpoints")]
                fail::fail_point!("account_before_commit", |_| Err(AgentError::from(
                    FoldError::new(codes::INTERNAL_ERROR, "stopped before the commit")
                )));
                Ok::<_, AgentError>(())
            })
            .await;
        if let Err(error) = written {
            if renamed {
                let restored = joined(
                    tokio::task::spawn_blocking(move || restore(&path, original.as_deref())).await,
                );
                if let Err(failed) = restored {
                    tracing::warn!(
                        code = failed.code(),
                        "the settings stayed in config.toml without their event"
                    );
                }
            }
            return Err(error);
        }
        self.bus.publish(buffer);
        // Each replacement releases its own waiting turn only after binding the selected account.
        if kind == types::WORKERS_ACCOUNT_CHANGED
            && let Some(workers) = &self.workers
        {
            workers.owed_turns_changed();
        }
        Ok(planned.config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(text: &str) -> AccountName {
        AccountName::parse(text).unwrap()
    }

    const CODEX: &str = "openai-codex/gpt-6.3-astra";

    fn failed_row(id: i64, agent: &str) -> WorkerProcessRow {
        WorkerProcessRow {
            id,
            agent_id: id,
            agent: AgentName::parse(agent).unwrap(),
            role: Role::Reviewer,
            area_id: None,
            area: None,
            model: None,
            requested_model: None,
            planned_runtime: Runtime::Omp,
            planned_model: Some(CODEX.to_owned()),
            planned_destination: None,
            omp_registered_session: None,
            session_id: agent.to_owned(),
            pid: None,
            state: fold_core::WorkerState::Failed,
            started_by: "review-lead".to_owned(),
            started_at: Timestamp::from_millis(5).unwrap(),
            stopped_at: Some(Timestamp::from_millis(20).unwrap()),
            idle_since: None,
            turns: 0,
            cost_micro_usd: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            context_tokens: 0,
            exit_code: Some(1),
            failed_reason: Some("exited".to_owned()),
            last_error: None,
            last_error_at: None,
            failed_turns: 0,
            fold_fingerprint: None,
            wait: None,
            stop: None,
            park: None,
            tasks: Vec::new(),
            proposals: Vec::new(),
            work_moved_on: false,
        }
    }

    fn launch(
        row: &WorkerProcessRow,
        runtime: Runtime,
        model: Option<&str>,
        account: &str,
    ) -> Route {
        Route {
            runtime,
            account: name(account),
            account_added_at: Some(Timestamp::from_millis(1).unwrap()),
            native: false,
            native_key: None,
            model: model.map(str::to_owned),
            advisor_disabled: false,
            effort: None,
            experiment_arm: None,
            prompt_fingerprint: None,
            session_id: row.session_id.clone(),
            started_at: row.started_at,
            pid: None,
        }
    }

    #[test]
    fn a_failed_worker_counts_against_the_selection_of_the_provider_its_next_start_launches() {
        let config = ProjectConfig::from_toml(
            "account = \"work-a\"\n[accounts]\nopenai-codex = \"gpt-1\"\n",
        )
        .unwrap();
        let at = Timestamp::from_millis(10).unwrap();
        let selection = |provider: &str, new: &str| agents::AccountSelectionRow {
            provider: provider.to_owned(),
            old_account: None,
            new_account: name(new),
            actor: "human:ana".to_owned(),
            selected_at: at,
        };
        // Continue moved it from Claude Code on Anthropic to omp on openai-codex after it failed.
        let moved = failed_row(1, "moved");
        let refused = failed_row(2, "refused");
        let proven = failed_row(3, "proven");
        let routes = [
            launch(&moved, Runtime::Claude, None, "work-a"),
            launch(&refused, Runtime::Omp, Some(CODEX), "gpt-1"),
            launch(&proven, Runtime::Omp, Some(CODEX), "gpt-1"),
        ]
        .into_iter()
        .map(|route| (route.session_id.clone(), route))
        .collect();
        let facts = WorkerFacts {
            supervisor: None,
            generations: HashMap::new(),
            routes,
            previous: HashMap::new(),
            moves: HashMap::new(),
        };
        let switches = account_switches(
            &config,
            vec![
                selection(ANTHROPIC, "work-a"),
                selection("openai-codex", "gpt-1"),
            ],
            &[moved, refused, proven],
            &facts,
            &HashSet::from([3]),
        );
        assert_eq!(
            switches[ANTHROPIC].agents,
            [],
            "its next start is not on Anthropic"
        );
        assert_eq!(switches[ANTHROPIC].result, SwitchResult::Applied);
        assert_eq!(
            switches["openai-codex"].agents,
            [SwitchAgent {
                agent: AgentName::parse("refused").unwrap(),
                outcome: SwitchOutcome::Failed,
                reason: Some("exited".to_owned()),
            }],
            "only the launch on gpt-1 that ran no turn failed its activation"
        );
        assert_eq!(switches["openai-codex"].result, SwitchResult::Failed);
    }

    fn edit(
        original: Option<&str>,
        account: Option<&AccountName>,
    ) -> Result<Option<String>, FoldError> {
        let planned = plan(
            original,
            &SettingsChange::Account {
                provider: ANTHROPIC.to_owned(),
                account: account.cloned(),
                expected_account: None,
            },
        )?;
        Ok(planned.write.map(|(text, _)| text))
    }

    const ASTRA: &str = "openai-codex/gpt-6.3-astra";

    #[test]
    fn enabling_omp_keeps_the_existing_login_selections_and_other_role_fields() {
        let original = "account = 'studio'\n[accounts]\nopenai-codex = 'codex'\n[roles.reviewer]\nmodel = \"opus\" # review model\nmcp = ['fold']\nidle_minutes = 2\n";
        let change = SettingsChange::Roles {
            roles: vec![RoleChange {
                role: Role::Reviewer,
                runtime: Runtime::Omp,
                model: Some(ASTRA.to_owned()),
                effort: None,
                expected_runtime: Runtime::Claude,
                expected_model: Some("opus".to_owned()),
                expected_account: Some("codex".to_owned()),
            }],
            confirm_provider_change: true,
        };
        let planned = plan(Some(original), &change).unwrap();
        assert_eq!(
            planned.check.omp,
            vec![("openai-codex".to_owned(), ASTRA.to_owned(), None)]
        );
        assert!(!planned.check.claude);
        let (text, _) = planned.write.unwrap();
        assert_eq!(
            text,
            original.replace("opus", ASTRA) + "runtime = \"omp\"\n"
        );
        assert_eq!(planned.config.role(Role::Reviewer).runtime, Runtime::Omp);
    }

    #[test]
    fn a_move_to_omp_on_the_same_provider_still_needs_confirmation() {
        let original = "[roles.reviewer]\nmodel = \"opus\"\nmcp = ['fold']\n";
        let change = |confirm: bool, expected: Option<&str>| SettingsChange::Roles {
            roles: vec![RoleChange {
                role: Role::Reviewer,
                runtime: Runtime::Omp,
                model: Some("anthropic/claude-opus-5-5".to_owned()),
                effort: None,
                expected_runtime: Runtime::Claude,
                expected_model: Some("opus".to_owned()),
                expected_account: expected.map(str::to_owned),
            }],
            confirm_provider_change: confirm,
        };
        for (confirm, expected) in [(false, Some("default")), (true, None)] {
            assert_eq!(
                plan(Some(original), &change(confirm, expected))
                    .err()
                    .map(|error| error.code()),
                Some(codes::INVALID_REQUEST)
            );
        }
        let planned = plan(Some(original), &change(true, Some("default"))).unwrap();
        assert_eq!(
            planned.check.omp,
            vec![(
                ANTHROPIC.to_owned(),
                "anthropic/claude-opus-5-5".to_owned(),
                None
            )]
        );
    }

    #[test]
    fn an_effort_change_alone_writes_only_the_effort_and_needs_no_provider_confirmation() {
        let original = "[roles.task_worker]\nmodel = \"sonnet\" # builder\n";
        let change = |effort: Option<Effort>, expected: Option<Effort>| SettingsChange::Roles {
            roles: vec![RoleChange {
                role: Role::TaskWorker,
                runtime: Runtime::Claude,
                model: Some("sonnet".to_owned()),
                effort: Some(EffortChange { effort, expected }),
                expected_runtime: Runtime::Claude,
                expected_model: Some("sonnet".to_owned()),
                expected_account: None,
            }],
            confirm_provider_change: false,
        };
        let planned = plan(Some(original), &change(Some(Effort::Medium), None)).unwrap();
        let (text, data) = planned.write.unwrap();
        assert_eq!(text, format!("{original}effort = \"medium\"\n"));
        assert_eq!(data["roles"][0]["new"]["effort"], "medium");
        assert_eq!(
            planned.config.role(Role::TaskWorker).effort,
            Some(Effort::Medium)
        );
        // The effort the human saw must still be the file's.
        let stale = plan(Some(&text), &change(None, None)).err().unwrap();
        assert_eq!(stale.code(), codes::STALE_VERSION);
        let cleared = plan(Some(&text), &change(None, Some(Effort::Medium))).unwrap();
        assert_eq!(cleared.write.unwrap().0, original);
        // Claude Code has no minimal effort.
        let refused = plan(Some(original), &change(Some(Effort::Minimal), None))
            .err()
            .unwrap();
        assert_eq!(refused.code(), codes::INVALID_CONFIG);
    }

    #[test]
    fn a_change_without_an_effort_keeps_the_file_effort_and_checks_it_on_the_new_route() {
        let original = "[roles.reviewer]\nmodel = \"opus\"\neffort = \"max\"\n";
        let change = |runtime: Runtime, model: &str| SettingsChange::Roles {
            roles: vec![RoleChange {
                role: Role::Reviewer,
                runtime,
                model: Some(model.to_owned()),
                effort: None,
                expected_runtime: Runtime::Claude,
                expected_model: Some("opus".to_owned()),
                expected_account: Some("default".to_owned()),
            }],
            confirm_provider_change: true,
        };
        let planned = plan(Some(original), &change(Runtime::Claude, "sonnet")).unwrap();
        let (text, data) = planned.write.unwrap();
        assert_eq!(text, original.replace("opus", "sonnet"));
        assert_eq!(data["roles"][0]["new"]["effort"], "max");
        // A move to omp keeps the effort, so the save checks that omp's model lists it.
        let planned = plan(Some(original), &change(Runtime::Omp, ASTRA)).unwrap();
        assert_eq!(
            planned.check.omp,
            vec![(
                "openai-codex".to_owned(),
                ASTRA.to_owned(),
                Some(Effort::Max)
            )]
        );
    }

    #[test]
    fn an_omp_role_effort_is_checked_against_its_model_with_the_login() {
        let original =
            "[roles.reviewer]\nruntime = \"omp\"\nmodel = \"openai-codex/gpt-6.3-astra\"\n";
        let change = SettingsChange::Roles {
            roles: vec![RoleChange {
                role: Role::Reviewer,
                runtime: Runtime::Omp,
                model: Some(ASTRA.to_owned()),
                effort: Some(EffortChange {
                    effort: Some(Effort::Minimal),
                    expected: None,
                }),
                expected_runtime: Runtime::Omp,
                expected_model: Some(ASTRA.to_owned()),
                expected_account: None,
            }],
            confirm_provider_change: false,
        };
        let planned = plan(Some(original), &change).unwrap();
        assert_eq!(
            planned.check.omp,
            vec![(
                "openai-codex".to_owned(),
                ASTRA.to_owned(),
                Some(Effort::Minimal)
            )]
        );
    }

    #[test]
    fn each_provider_keeps_its_own_account_and_default_removes_the_entry() {
        let change = |provider: &str, account: Option<&str>| SettingsChange::Account {
            provider: provider.to_owned(),
            account: account.map(name),
            expected_account: None,
        };
        let planned = plan(
            Some("account = 'studio'\n"),
            &change("openai-codex", Some("codex")),
        )
        .unwrap();
        let (text, data) = planned.write.unwrap();
        assert_eq!(
            text,
            "account = 'studio'\n\n[accounts]\nopenai-codex = \"codex\"\n"
        );
        assert_eq!(data["old"], "default");
        assert_eq!(data["new"], "codex");
        assert_eq!(
            planned
                .config
                .account_for("openai-codex")
                .map(AccountName::as_str),
            Some("codex")
        );
        assert_eq!(
            planned
                .config
                .account_for(ANTHROPIC)
                .map(AccountName::as_str),
            Some("studio")
        );
        let cleared = plan(Some(&text), &change("openai-codex", None)).unwrap();
        assert_eq!(cleared.write.unwrap().0, "account = 'studio'\n");
        let stale = plan(
            Some(&text),
            &SettingsChange::Account {
                provider: "openai-codex".to_owned(),
                account: None,
                expected_account: Some("default".to_owned()),
            },
        );
        assert_eq!(
            stale.err().map(|error| error.code()),
            Some(codes::STALE_VERSION)
        );
        assert_eq!(
            plan(None, &change("Open AI", Some("codex")))
                .err()
                .map(|error| error.code()),
            Some(codes::INVALID_REQUEST)
        );
    }

    #[test]
    fn the_account_goes_before_the_first_table_and_every_other_byte_stays() {
        let template = fold_core::CONFIG_TEMPLATE;
        let text = edit(Some(template), Some(&name("work-a")))
            .unwrap()
            .unwrap();
        assert_eq!(
            text.replace("account = \"work-a\"\n", ""),
            template,
            "{text}"
        );
        assert_eq!(
            ProjectConfig::from_toml(&text).unwrap().account,
            Some(name("work-a"))
        );

        let sections = "# top\nlease_minutes = 9 # mine\n\n[workers]\ntask_worker = 2\n\n[roles.main]\nmodel = \"opus\"\n";
        let text = edit(Some(sections), Some(&name("work-a")))
            .unwrap()
            .unwrap();
        let config = ProjectConfig::from_toml(&text).unwrap();
        assert_eq!(config.account, Some(name("work-a")));
        assert_eq!(config.workers.task_worker, 2);
        assert_eq!(config.lease_minutes, 9);
        let account_at = text.find("account = \"work-a\"").unwrap();
        assert!(account_at < text.find("[workers]").unwrap(), "{text}");

        let switched = edit(Some(&text), Some(&name("work-b"))).unwrap();
        assert_eq!(
            switched.unwrap(),
            text.replace("account = \"work-a\"", "account = \"work-b\"")
        );
        assert_eq!(edit(Some(&text), None).unwrap().unwrap(), sections);
        assert_eq!(edit(Some(&text), Some(&name("work-a"))).unwrap(), None);
        assert_eq!(edit(None, None).unwrap(), None);
        assert_eq!(
            edit(None, Some(&name("work-a"))).unwrap().as_deref(),
            Some("account = \"work-a\"\n")
        );
    }

    #[test]
    fn a_broken_file_is_refused_before_any_write() {
        let error = edit(Some("lease_minutes = \"x\"\n"), Some(&name("work-a"))).unwrap_err();
        assert_eq!(error.code(), codes::INVALID_CONFIG);
    }

    fn model(selector: &str) -> accounts::omp::CatalogModel {
        let (provider, id) = selector.split_once('/').unwrap();
        accounts::omp::CatalogModel {
            provider: provider.to_owned(),
            id: id.to_owned(),
            selector: selector.to_owned(),
            name: id.to_owned(),
            pricing: None,
            thinking: Vec::new(),
            context_window: None,
        }
    }

    #[tokio::test]
    async fn the_catalog_is_listed_again_after_a_change_of_logins_or_on_request() {
        let catalogs = Catalogs::default();
        let listings = std::cell::Cell::new(0);
        let list = |selector: &'static str| {
            listings.set(listings.get() + 1);
            std::future::ready(Ok(vec![model(selector)]))
        };
        let first = (1, std::time::SystemTime::UNIX_EPOCH);
        let selectors = |models: Vec<accounts::omp::CatalogModel>| -> Vec<String> {
            models.into_iter().map(|model| model.selector).collect()
        };
        let read = async |index, fresh, selector| {
            selectors(
                catalogs
                    .of_with(None, Some(index), fresh, || list(selector))
                    .await
                    .unwrap(),
            )
        };
        assert_eq!(read(first, false, "a/one").await, ["a/one"]);
        assert_eq!(read(first, false, "a/two").await, ["a/one"], "kept");
        assert_eq!(listings.get(), 1);
        assert_eq!(
            read(first, true, "a/two").await,
            ["a/two"],
            "listed again on request"
        );
        let linked = (2, std::time::SystemTime::UNIX_EPOCH);
        assert_eq!(
            read(linked, false, "a/three").await,
            ["a/three"],
            "a new index clears every login"
        );
        assert_eq!(listings.get(), 3);
        // A listing that started before the index changed is returned but not kept.
        let stale = catalogs.of_with(None, Some(linked), true, || async {
            catalogs
                .of_with(Some("other"), Some(first), false, || list("b/four"))
                .await
                .unwrap();
            Ok(vec![model("a/old")])
        });
        assert_eq!(selectors(stale.await.unwrap()), ["a/old"]);
        assert_eq!(read(first, false, "a/five").await, ["a/five"]);
    }
}
