use std::sync::atomic::Ordering;

use fold_core::config::ProjectConfig;
use fold_core::layout::AGENT_ENV;
use fold_core::{FoldError, ProposalId, Role, codes};
use fold_store::StoreError;
use fold_store::agents::WorkerProcessRow;
use fold_store::reviews;
use serde::Serialize;
use tokio::process::Command;

use super::claude::FilesError;
use super::{Control, Launcher, Process, Supervisor, lock, own_binary};
use crate::services::agents::AgentError;
use crate::services::agents::accounts::openai;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ReviewPin {
    pub proposal: ProposalId,
    pub version: u32,
    pub claim: i64,
}

/// One omp launch. `model` is the resolved model, which the route records and the process's first frame must report; a request can override the role's planned model.
pub(super) struct OmpLaunch<'a> {
    pub review: ReviewPin,
    pub model: Option<&'a str>,
    pub session: &'a str,
    pub resume: bool,
}

fn not_assigned() -> FoldError {
    FoldError::new(
        codes::REVIEW_CLAIM_REQUIRED,
        "the reviewer needs one current proposal and its review claim",
    )
    .with_hint("call get_proposal and ask the review lead to check the assignment")
}

impl Supervisor {
    /// The verdict may have committed just before the daemon lost the RPC reply. A completed version must never start another review turn.
    pub(super) async fn finish_decided_review(
        &self,
        row: &WorkerProcessRow,
    ) -> Result<bool, AgentError> {
        let [proposal] = row.proposals.as_slice() else {
            return Ok(false);
        };
        let mut events = crate::services::events::EventBuffer::new();
        let finished = self
            .inner
            .store
            .write(async |tx| {
                let Some(current) =
                    fold_store::agents::find_worker_process(tx.conn(), &row.agent).await?
                else {
                    return Ok::<_, AgentError>(false);
                };
                if current.id != row.id
                    || current.session_id != row.session_id
                    || current.state != fold_core::WorkerState::Starting
                {
                    return Ok(false);
                }
                let Some(info) = reviews::get_proposal(tx.conn(), *proposal).await? else {
                    return Ok(false);
                };
                if info.state == reviews::ProposalState::Open && info.latest_verdict.is_none() {
                    return Ok(false);
                }
                let now = self.inner.clock.now();
                fold_store::agents::record_exit(
                    tx,
                    row.id,
                    fold_store::agents::ProcessEnd::Stopped,
                    None,
                    now,
                )
                .await?;
                events
                    .append(tx, &super::stop::stopped_event(&current, None, false)?, now)
                    .await?;
                crate::services::tasks::notify_ended_requester_in_tx(
                    tx,
                    &mut events,
                    &row.agent,
                    now,
                )
                .await?;
                Ok(true)
            })
            .await?;
        self.inner.bus.publish(events);
        Ok(finished)
    }

    pub(in crate::services::agents::workers) async fn openai_binding(
        &self,
        config: &ProjectConfig,
    ) -> Result<openai::Binding, AgentError> {
        let missing = || {
            FoldError::new(
                codes::ACCOUNT_NOT_FOUND,
                "no OpenAI account is available for this review",
            )
            .with_hint("select an OpenAI login in Settings → Accounts")
        };
        let dir = self.accounts_dir().ok_or_else(missing)?;
        let name = config.openai_account.clone().ok_or_else(missing)?;
        Ok(
            tokio::task::spawn_blocking(move || openai::binding(&dir, &name))
                .await
                .map_err(|_| {
                    FoldError::new(codes::INTERNAL_ERROR, "the OpenAI account lookup stopped")
                })??,
        )
    }

    pub(super) async fn pin(&self, row: &WorkerProcessRow) -> Result<ReviewPin, AgentError> {
        let [proposal] = row.proposals.as_slice() else {
            return Err(not_assigned().into());
        };
        if row.role != Role::Reviewer {
            return Err(not_assigned().into());
        }
        let mut read = self
            .inner
            .store
            .read()
            .begin()
            .await
            .map_err(StoreError::from)?;
        let claim = reviews::unreleased_review_claim(&mut *read, *proposal)
            .await?
            .filter(|claim| claim.worker.as_str() == row.agent.as_str() && claim.stale_at.is_none())
            .ok_or_else(not_assigned)?;
        let version =
            crate::services::agents::reviewer::pending_version(&mut read, *proposal, &row.agent)
                .await?;
        if reviews::batches::open_batch_of(&mut *read, *proposal)
            .await?
            .is_some()
        {
            return Err(not_assigned().into());
        }
        Ok(ReviewPin {
            proposal: *proposal,
            version,
            claim: claim.id,
        })
    }

    pub(super) async fn omp_command(
        &self,
        launcher: &Launcher,
        account: &openai::Binding,
        row: &WorkerProcessRow,
        launch: OmpLaunch<'_>,
    ) -> Result<Command, FilesError> {
        let OmpLaunch {
            review,
            model,
            session,
            resume,
        } = launch;
        let model = model.ok_or(FilesError::Io)?.to_owned();
        let fold = launcher.fold.clone();
        let program = tokio::task::spawn_blocking(move || {
            fold.or_else(own_binary).filter(|path| path.is_file())
        })
        .await
        .map_err(|_| FilesError::Io)?
        .ok_or(FilesError::FldMissing)?;
        let mut command = Command::new(program);
        // This is a private fold client, not the model process. Only it inherits the socket location and the worker's project directory.
        command.env_clear();
        for key in [
            "PATH",
            "HOME",
            "USER",
            "LANG",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_RUNTIME_DIR",
            "FOLD_HOME",
        ] {
            if let Some(value) = launcher
                .env
                .iter()
                .rev()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.into())
                .or_else(|| std::env::var_os(key))
            {
                command.env(key, value);
            }
        }
        command
            .env(AGENT_ENV, row.agent.as_str())
            .current_dir(self.inner.paths.root())
            .arg("omp-reviewer")
            .arg("--agent")
            .arg(row.agent.as_str())
            .arg("--proposal")
            .arg(review.proposal.to_string())
            .arg("--version")
            .arg(review.version.to_string())
            .arg("--model")
            .arg(model)
            .arg("--session-id")
            .arg(session)
            .arg("--account")
            .arg(account.stamp.name.as_str())
            .arg("--key")
            .arg(&account.key)
            .arg("--identity")
            .arg(&account.identity);
        if let Some(profile) = &account.profile {
            command.arg("--profile").arg(profile);
        }
        if resume {
            command.arg("--resume");
        }
        Ok(command)
    }

    pub(super) async fn omp_turn(&self, process: &Process, text: String) -> Option<String> {
        let pin = process.review.as_ref()?;
        let active = {
            let mut conn = self.inner.store.read().acquire().await.ok()?;
            fold_store::agents::find_worker_process(&mut conn, &process.agent)
                .await
                .ok()??
        };
        if active.id != process.id
            || active.session_id != process.session_id
            || active.pid != process.pid.map(i64::from)
        {
            return None;
        }
        let current = self.pin(&active).await.ok()?;
        if process.open_turns.load(Ordering::SeqCst) > 0 {
            // Keep the wake, not a second copy of the authority. after_turn serves it against the then-current version.
            lock(&self.inner.switch_turns)
                .entry(process.agent.clone())
                .or_default()
                .push(text);
            self.owed_turns_changed();
            return None;
        }
        let mut bound = lock(pin);
        if bound.claim != current.claim {
            return None;
        }
        *bound = current;
        line(&Request::Turn {
            text: &text,
            version: current.version,
        })
        .ok()
    }
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Request<'a> {
    Init,
    Turn { text: &'a str, version: u32 },
    Abort,
    Close,
}

fn line(frame: &Request<'_>) -> Result<String, serde_json::Error> {
    let mut line = serde_json::to_string(frame)?;
    line.push('\n');
    Ok(line)
}

pub(super) fn control(command: Control) -> Result<String, serde_json::Error> {
    line(&match command {
        Control::Initialize(_) => Request::Init,
        Control::Interrupt(_) => Request::Abort,
        Control::Permission { .. } | Control::Unsupported(_) => Request::Close,
    })
}
