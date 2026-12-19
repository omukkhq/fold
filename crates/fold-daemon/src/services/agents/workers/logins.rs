use std::collections::BTreeSet;

use fold_core::accounts::{AccountName, LoginState, LoginUse, TokenCheck, login_refused};
use fold_core::config::{ANTHROPIC, Runtime};
use fold_core::turn_waits::WaitReason;
use fold_core::{Actor, FoldError, WorkerState, codes, policy};
use fold_store::agents;

use super::super::{AgentError, AgentService, accounts};
use super::limits::joined;
use super::process::LoginsApplied;
use crate::services::agents::accounts::lifecycle::{self, LoginKey, LoginStatus};
use crate::services::projects::load_config;

/// What a person's Verify of one login showed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    /// The login's status after the check: verified only when the check passed.
    pub status: LoginStatus,
    /// Why the check could not tell, when it could not; the login stays Not verified then.
    pub unchecked: Option<String>,
}

impl AgentService {
    /// Applies the host's login states to this project's workers: a disabled login loses its processes, and a row that waited for a login that may be bound again runs again.
    pub async fn apply_logins(&self) -> Result<LoginsApplied, AgentError> {
        self.supervisor()?.apply_logins().await
    }

    /// The agents of this project that depend on `login`: those whose process runs on it, those without a process that wait for it, and the queued starts that will bind it because the project selects it for the role's provider. Blocking reads only; no provider is asked.
    pub async fn login_use(&self, project: &str, login: &LoginKey) -> Result<LoginUse, AgentError> {
        let supervisor = self.supervisor()?;
        let running = supervisor.agents_on(login);
        let rows = agents::list_worker_processes(
            &mut *self
                .store
                .read()
                .acquire()
                .await
                .map_err(fold_store::StoreError::from)?,
        )
        .await?;
        let mut waiting: BTreeSet<String> = BTreeSet::new();
        for row in &rows {
            let on_login = row.wait.as_ref().is_some_and(|wait| {
                wait.reason == WaitReason::Login && wait.account.as_ref() == Some(&login.name)
            }) && row.planned_runtime == login.runtime
                && row
                    .planned_runtime
                    .provider_of(row.planned_model.as_deref())
                    == Some(login.provider.as_str());
            if on_login
                && matches!(row.state, WorkerState::Idle | WorkerState::Working)
                && !running.contains(&row.agent)
            {
                waiting.insert(row.agent.to_string());
            }
        }
        let mut starts = Vec::new();
        if let Ok(config) = load_config(supervisor.paths()).await
            && config.account_for(&login.provider) == Some(&login.name)
        {
            for entry in self.queued_starts().await? {
                let settings = config.role(entry.role);
                if settings.runtime == login.runtime
                    && settings.runtime.provider_of(settings.model.as_deref())
                        == Some(login.provider.as_str())
                {
                    starts.push(entry.name.map_or_else(
                        || format!("{} #{}", entry.role.as_str(), entry.position),
                        |name| name.to_string(),
                    ));
                }
            }
        }
        Ok(LoginUse {
            project: project.to_owned(),
            running: running.iter().map(ToString::to_string).collect(),
            waiting: waiting.into_iter().collect(),
            starts,
        })
    }

    /// Refuses a new selection of a login that the host drains or disabled: a selection is a new binding for every agent of the provider.
    pub(super) async fn check_login_open(
        &self,
        provider: &str,
        name: &AccountName,
    ) -> Result<(), FoldError> {
        let Some(dir) = self.accounts_dir() else {
            return Ok(());
        };
        let statuses =
            joined(tokio::task::spawn_blocking(move || lifecycle::statuses(&dir)).await)?;
        for runtime in Runtime::ALL {
            let state = statuses.state(&LoginKey::new(runtime, provider, name));
            if state != LoginState::Active {
                return Err(login_refused(
                    state,
                    provider,
                    name,
                    &format!(
                        "choose another login, or ask the host operator to run `fld account enable {name}`"
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Checks the login `name` of `runtime` and `provider` now, for a person's Verify, and records it as verified when the check passed. A Claude Code check is one small paid model turn, so it runs only with `confirm_paid`; an omp check reads omp's status and its RPC credential, which sends no prompt. Only a named human verifies, and never a disabled login. The check runs without a store transaction.
    pub async fn verify_login(
        &self,
        actor: &Actor,
        runtime: Runtime,
        provider: &str,
        name: &AccountName,
        confirm_paid: bool,
    ) -> Result<Verified, AgentError> {
        let starter = self.starter(actor).await?;
        policy::can_set_account(&starter).map_err(FoldError::from)?;
        name.check_not_reserved()?;
        let dir = self
            .accounts_dir()
            .ok_or_else(|| accounts::not_found(name))?;
        let key = LoginKey::new(runtime, provider, name);
        // A disabled login takes no call, a check included: only the host's enable checks it again.
        let state = {
            let (dir, key) = (dir.clone(), key.clone());
            joined(
                tokio::task::spawn_blocking(move || {
                    lifecycle::statuses(&dir).map(|found| found.state(&key))
                })
                .await,
            )?
        };
        if state == LoginState::Disabled {
            return Err(login_refused(state, provider, name, &lifecycle::enable_step(name)).into());
        }
        let now = self.clock.now();
        let unchecked = match runtime {
            Runtime::Claude => {
                if provider != ANTHROPIC {
                    return Err(accounts::runtime_mismatch(runtime, provider, name).into());
                }
                if !confirm_paid {
                    return Err(FoldError::new(
                        codes::PAID_CHECK_UNCONFIRMED,
                        "the check of a Claude Code login runs one small paid model turn",
                    )
                    .with_hint("confirm the paid check, then verify again")
                    .into());
                }
                let claude = self.supervisor()?.claude_program();
                let (dir, name) = (dir.clone(), name.clone());
                match joined(
                    tokio::task::spawn_blocking(move || {
                        accounts::check::verify_claude(&dir, &claude, &name, now)
                    })
                    .await,
                )? {
                    TokenCheck::Unchecked(why) => Some(why.words().to_owned()),
                    TokenCheck::Works | TokenCheck::Rejected => None,
                }
            }
            Runtime::Omp => {
                let binding = {
                    let (dir, provider, name) = (dir.clone(), provider.to_owned(), name.clone());
                    joined(
                        tokio::task::spawn_blocking(move || {
                            accounts::omp::binding(&dir, &provider, &name)
                        })
                        .await,
                    )?
                };
                accounts::omp::verify_status(&binding).await?;
                let stamp = binding
                    .stamp
                    .as_ref()
                    .ok_or_else(|| accounts::not_found(name))?;
                let (dir, key, added_at) = (dir.clone(), key.clone(), stamp.added_at);
                joined(
                    tokio::task::spawn_blocking(move || {
                        lifecycle::mark_verified(&dir, &key, added_at, now, None)
                    })
                    .await,
                )?;
                None
            }
        };
        let added_at = {
            let (dir, provider, name) = (dir.clone(), provider.to_owned(), name.clone());
            joined(
                tokio::task::spawn_blocking(move || match runtime {
                    Runtime::Claude => {
                        Ok(accounts::stamp(&dir, &name)?.map(|stamp| stamp.added_at))
                    }
                    Runtime::Omp => Ok(accounts::omp::find(&dir, &provider, &name)?
                        .and_then(|found| found.stamp)
                        .map(|stamp| stamp.added_at)),
                })
                .await,
            )?
        }
        .ok_or_else(|| accounts::not_found(name))?;
        let status = joined(
            tokio::task::spawn_blocking(move || lifecycle::status(&dir, &key, added_at)).await,
        )?;
        Ok(Verified { status, unchecked })
    }
}
