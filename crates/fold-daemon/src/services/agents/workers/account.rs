use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use fold_core::accounts::{AccountName, DEFAULT_ACCOUNT};
use fold_core::config::{ACCOUNT_KEY, OPENAI_ACCOUNT_KEY, ROLES_SECTION, Runtime};
use fold_core::events::types;
use fold_core::profiles::looks_like_credential;
use fold_core::{Actor, FoldError, NewEvent, ProjectConfig, Role, Timestamp, codes, policy};
use fold_store::agents;
use fold_vcs::atomic::EditLock;
use serde_json::{Value, json};
use toml_edit::{DocumentMut, InlineTable, Item, Table, TableLike, value};

use super::super::{AgentError, AgentService, accounts};
use super::limits::{REWRITE, joined, replace, restore};
use crate::services::events::EventBuffer;
use crate::support::config_io;

/// The project's account and the accounts of the host it can choose, by name only: `default`, Claude Code's own login, first while that login is on the host, then the host's accounts in name order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectAccount {
    pub account: AccountName,
    pub accounts: Vec<AccountName>,
}

pub(crate) struct RoleChange {
    pub role: Role,
    pub runtime: Runtime,
    pub model: Option<String>,
    pub expected_runtime: Runtime,
    pub expected_model: Option<String>,
    pub expected_account: Option<String>,
}

pub(crate) enum SettingsChange {
    Account {
        runtime: Runtime,
        account: Option<AccountName>,
        expected_account: Option<String>,
    },
    Roles {
        roles: Vec<RoleChange>,
        confirm_provider_change: bool,
    },
}

/// An unavailable provider must not prevent a repair of another route or a move away from that provider.
#[derive(Default)]
struct Destinations {
    claude: bool,
    omp: bool,
}

struct Planned {
    config: ProjectConfig,
    write: Option<(String, Value)>,
    check: Destinations,
}

fn stale() -> FoldError {
    FoldError::new(codes::STALE_VERSION, "the project's agent settings changed")
        .with_hint("refresh Settings and check the selected accounts and roles before saving again")
}

fn account_name(config: &ProjectConfig, runtime: Runtime) -> Option<&str> {
    match runtime {
        Runtime::Claude => Some(
            config
                .account
                .as_ref()
                .map_or(DEFAULT_ACCOUNT, AccountName::as_str),
        ),
        Runtime::Omp => config.openai_account.as_ref().map(AccountName::as_str),
    }
}

fn check_selection(
    config: &ProjectConfig,
    runtime: Runtime,
    expected: Option<&str>,
) -> Result<(), FoldError> {
    if expected.is_some_and(|name| name != account_name(config, runtime).unwrap_or_default()) {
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
        if model.is_some_and(|model| !runtime.accepts_model(model)) {
            return Err(
                FoldError::new(codes::INVALID_CONFIG, "the role has an unsupported model")
                    .with_hint("correct the model in .fold/config.toml before changing this role"),
            );
        }
        if runtime != row.expected_runtime || model != row.expected_model.as_deref() {
            return Err(stale());
        }
        check_selection(config, row.runtime, row.expected_account.as_deref())?;
        if runtime == row.runtime && model == row.model.as_deref() {
            continue;
        }
        if row.role == Role::Main && !config.main.supervised {
            return Err(FoldError::new(
                codes::MAIN_NOT_SUPERVISED,
                "the personal main session is not managed by fold",
            ));
        }
        if runtime.provider() != row.runtime.provider()
            && (!confirm_provider_change || row.expected_account.is_none())
        {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                "confirm the new provider and destination account before changing a role's runtime",
            )
            .with_hint(
                "review the destination account and model, then send expected_account with the provider confirmation",
            ));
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
        match row.runtime {
            Runtime::Claude => check.claude = true,
            Runtime::Omp => check.omp = true,
        }
        let table = role_section(document, row.role)?;
        if runtime != row.runtime {
            set_text(table, "runtime", Some(row.runtime.as_str()));
        }
        if model != row.model.as_deref() {
            set_text(table, "model", row.model.as_deref());
        }
        changes.push(json!({
            "role": row.role.as_str(),
            "old": { "runtime": runtime, "model": model },
            "new": { "runtime": row.runtime, "model": row.model },
        }));
    }
    Ok((!changes.is_empty()).then(|| json!({ "roles": changes })))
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
            runtime,
            account,
            expected_account,
        } => {
            check_selection(&config, *runtime, expected_account.as_deref())?;
            if account
                .as_ref()
                .is_some_and(|name| looks_like_credential(name.as_str()) || name.is_default())
            {
                return Err(FoldError::new(
                    codes::INVALID_ACCOUNT_NAME,
                    "choose a named account for this provider",
                ));
            }
            let old = account_name(&config, *runtime);
            let name = account.as_ref().map(AccountName::as_str);
            let (key, selected) = match runtime {
                Runtime::Claude => {
                    // Even a re-selection of `default` must report a missing login.
                    check.claude = true;
                    (ACCOUNT_KEY, Some(name.unwrap_or(DEFAULT_ACCOUNT)))
                }
                Runtime::Omp => (OPENAI_ACCOUNT_KEY, name),
            };
            if old == selected {
                None
            } else {
                if *runtime == Runtime::Omp {
                    if selected.is_none()
                        && config
                            .roles
                            .values()
                            .any(|role| role.runtime == Some(Runtime::Omp))
                    {
                        return Err(openai_in_use());
                    }
                    check.omp = selected.is_some();
                }
                set_text(document.as_table_mut(), key, name);
                Some(json!({
                    "provider": runtime.provider(),
                    "old": old.filter(|name| !looks_like_credential(name)),
                    "new": selected,
                }))
            }
        }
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
    let write = if let Some(data) = data {
        let text = document.to_string();
        config = ProjectConfig::from_toml(&text)?;
        Some((text, data))
    } else {
        None
    };
    if check.omp && config.openai_account.is_none() {
        return Err(
            FoldError::new(codes::INVALID_CONFIG, "no OpenAI account is selected").with_hint(
                "select a registered OpenAI account in Settings → Accounts before enabling omp",
            ),
        );
    }
    Ok(Planned {
        config,
        write,
        check,
    })
}

fn openai_in_use() -> FoldError {
    FoldError::new(
        codes::ACCOUNT_IN_USE,
        "this project still needs its OpenAI account",
    )
    .with_hint(
        "choose another OpenAI account or move the role and finish its open assignments first",
    )
}

fn read_original(path: &Path) -> Result<Option<String>, FoldError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(config_io(&error)),
    }
}

impl AgentService {
    fn accounts_dir(&self) -> Option<PathBuf> {
        self.workers.as_ref()?.accounts_dir()
    }

    /// The account `.fold/config.toml` names, `default` without one, which shows even when Claude Code's own login is gone, and the accounts a person can choose: `default` while that login is on the host (see [`super::Supervisor::claude_login`]), then the host's accounts. A file that cannot be read names `default`; accounts that cannot be read list none.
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

    /// List only the host's registration labels, never a provider or its credential store. Registration alone does not establish a live login.
    pub(crate) async fn project_openai_account(
        &self,
        config: Option<&ProjectConfig>,
    ) -> (Option<AccountName>, Vec<AccountName>) {
        let selected = config.and_then(|config| config.openai_account.clone());
        let accounts = match self.accounts_dir() {
            Some(dir) => tokio::task::spawn_blocking(move || accounts::openai::list(&dir))
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default()
                .into_iter()
                .map(|entry| entry.name)
                .collect(),
            None => Vec::new(),
        };
        (selected, accounts)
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
        if account.is_none() {
            let login = match &self.workers {
                Some(workers) => workers.claude_login().await,
                None => false,
            };
            if !login {
                return Err(accounts::default_not_found());
            }
        }
        if let Some(name) = account {
            let dir = self
                .accounts_dir()
                .ok_or_else(|| accounts::not_found(name))?;
            let lookup = name.clone();
            let found =
                joined(tokio::task::spawn_blocking(move || accounts::stamp(&dir, &lookup)).await)?;
            if found.is_none() {
                return Err(accounts::not_found(name));
            }
        }
        Ok(())
    }

    /// Check the exact native identity without holding the settings lock or the store writer. Recheck its registration under the host lock at commit.
    async fn verify_openai(
        &self,
        path: PathBuf,
        change: SettingsChange,
    ) -> Result<(SettingsChange, Option<accounts::openai::Binding>), FoldError> {
        let dir = self.accounts_dir();
        let (change, binding) = joined(
            tokio::task::spawn_blocking(move || {
                let candidate = plan(read_original(&path)?.as_deref(), &change)?;
                let binding = if candidate.check.omp {
                    Some(openai_binding(dir.as_deref(), &candidate.config)?)
                } else {
                    None
                };
                Ok((change, binding))
            })
            .await,
        )?;
        if let Some(target) = &binding {
            accounts::openai::verify(target).await?;
        }
        Ok((change, binding))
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
        let (kind, may_enable_omp, clearing_omp) = match &change {
            SettingsChange::Account {
                runtime, account, ..
            } => (
                types::WORKERS_ACCOUNT_CHANGED,
                *runtime == Runtime::Omp && account.is_some(),
                *runtime == Runtime::Omp && account.is_none(),
            ),
            SettingsChange::Roles { roles, .. } => (
                types::WORKERS_ROLES_CHANGED,
                roles.iter().any(|row| row.runtime == Runtime::Omp),
                false,
            ),
        };
        let (change, verified) = if may_enable_omp {
            self.verify_openai(path.clone(), change).await?
        } else {
            (change, None)
        };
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
                    let account = if planned.check.omp {
                        let dir = dir.as_deref().ok_or_else(stale)?;
                        let lock = accounts::openai::lock(dir)?;
                        let current = openai_binding(Some(dir), &planned.config)?;
                        if verified.as_ref() != Some(&current) {
                            return Err(stale());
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
            self.check_claude_account(planned.config.account.as_ref())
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
                if clearing_omp && agents::routes::omp_in_use(tx.conn()).await? {
                    return Err(openai_in_use().into());
                }
                buffer.append(tx, &event, now).await?;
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

fn openai_binding(
    dir: Option<&Path>,
    config: &ProjectConfig,
) -> Result<accounts::openai::Binding, FoldError> {
    let dir = dir.ok_or_else(|| {
        FoldError::new(
            codes::ACCOUNT_NOT_FOUND,
            "this host has no registered OpenAI accounts",
        )
        .with_hint("register a named OpenAI login with `fld account login NAME --provider openai`")
    })?;
    let name = config.openai_account.as_ref().ok_or_else(stale)?;
    accounts::openai::binding(dir, name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(text: &str) -> AccountName {
        AccountName::parse(text).unwrap()
    }

    fn edit(
        original: Option<&str>,
        account: Option<&AccountName>,
    ) -> Result<Option<String>, FoldError> {
        let planned = plan(
            original,
            &SettingsChange::Account {
                runtime: Runtime::Claude,
                account: account.cloned(),
                expected_account: None,
            },
        )?;
        Ok(planned.write.map(|(text, _)| text))
    }

    #[test]
    fn enabling_omp_keeps_the_existing_login_selections_and_other_role_fields() {
        let original = "account = 'studio'\nopenai_account = 'codex'\n[roles.reviewer]\nmodel = \"opus\" # review model\nmcp = ['fold']\nidle_minutes = 2\n";
        let change = SettingsChange::Roles {
            roles: vec![RoleChange {
                role: Role::Reviewer,
                runtime: Runtime::Omp,
                model: Some(fold_core::config::ASTRA.to_owned()),
                expected_runtime: Runtime::Claude,
                expected_model: Some("opus".to_owned()),
                expected_account: Some("codex".to_owned()),
            }],
            confirm_provider_change: true,
        };
        let planned = plan(Some(original), &change).unwrap();
        assert!(planned.check.omp && !planned.check.claude);
        let (text, _) = planned.write.unwrap();
        assert_eq!(
            text,
            original.replace("opus", fold_core::config::ASTRA) + "runtime = \"omp\"\n"
        );
        assert_eq!(planned.config.role(Role::Reviewer).runtime, Runtime::Omp);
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
}
