use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use fold_core::accounts::ACCOUNT_ENV;
use fold_core::config::ProjectConfig;
use fold_core::layout::{AGENT_ENV, AGENT_TAGS_ENV, START_DIR_ENV};
use fold_core::{AgentName, AreaName, FoldError, ProposalId, Role, codes};
use fold_store::StoreError;
use fold_store::agents::WorkerProcessRow;
use fold_store::reviews;
use serde::Serialize;
use tokio::process::Command;

use super::claude::{self, FilesError};
use super::{Control, Launcher, Process, Supervisor, lock, own_binary};
use crate::services::agents::AgentError;
use crate::services::agents::accounts::{self, omp as login};
use crate::support::{confine_git, remove_daemon_context};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ReviewPin {
    pub proposal: ProposalId,
    pub version: u32,
    pub claim: i64,
}

/// The role an omp worker serves: a reviewer, a task worker, an area lead, the review lead or the supervised main.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Seat {
    Reviewer,
    TaskWorker,
    AreaLead,
    ReviewLead,
    Main,
}

impl Seat {
    pub(super) fn of(role: Role) -> Option<Self> {
        match role {
            Role::Reviewer => Some(Self::Reviewer),
            Role::TaskWorker => Some(Self::TaskWorker),
            Role::AreaLead => Some(Self::AreaLead),
            Role::ReviewLead => Some(Self::ReviewLead),
            Role::Main => Some(Self::Main),
        }
    }

    /// Whether the seat reviews one pinned proposal version, with the prompt of the adapter. Every other seat works with the fold tools of its role and the launch prompt of its role.
    pub(super) fn pinned(self) -> bool {
        self == Self::Reviewer
    }

    /// The seat's name on the adapter's command line.
    fn arg(self) -> &'static str {
        match self {
            Self::Reviewer => "reviewer",
            Self::TaskWorker => "task-worker",
            Self::AreaLead => "area-lead",
            Self::ReviewLead => "review-lead",
            Self::Main => "main",
        }
    }
}

/// One omp launch. `model` is the resolved model, which the route records and the process's first frame must report; a request can override the role's planned model. A reviewer's launch carries its review pin; every launch carries its [`WorkerLaunch`].
pub(super) struct OmpLaunch<'a> {
    pub seat: Seat,
    pub review: Option<ReviewPin>,
    pub worker: WorkerLaunch,
    pub model: Option<&'a str>,
    pub session: &'a str,
    pub resume: bool,
    pub effort: Option<fold_core::effort::Effort>,
}

/// What the launch of every seat adds for its shell: the tag of its shell commands, the role's denied commands and the area's instructions for its launch prompt, which a reviewer's launch has none of.
pub(super) struct WorkerLaunch {
    pub run_tag: String,
    pub deny: Vec<String>,
    pub area_instructions: Option<(AreaName, String)>,
}

/// The supervisors this daemon process made so far. Each project has its own supervisor, whose worker rows and process generations count from the start apart from every other project's.
static SUPERVISORS: AtomicU64 = AtomicU64::new(0);

/// What sets the run tags of one supervisor apart from those of every other supervisor of the host: the daemon's process id and the supervisor's number in that process. The sweeps of a tag read every process of the user, so a tag that only one project's row and generation make would also match a worker of another project or of another daemon.
pub(super) fn run_space() -> String {
    format!(
        "{}.{}",
        std::process::id(),
        SUPERVISORS.fetch_add(1, Ordering::Relaxed)
    )
}

/// The tag that every shell command of the process `generation` of the worker row `row` carries as `FOLD_WORKER_RUN`, which the adapter and the daemon's sweep find it by. `space` is the supervisor's [`run_space`].
pub(super) fn run_tag(space: &str, row: i64, generation: u64) -> String {
    format!("{space}-{row}-{generation}")
}

/// Kills every process of this user whose environment holds `FOLD_WORKER_RUN=<tag>`, and every process below one, until none is left or two seconds passed: what the shell commands of an omp worker left when its adapter could not end them itself, as after a SIGKILL. A process that cleared its environment and left that tree is not found. Blocking.
pub(super) fn kill_tagged(tag: &str) {
    #[cfg(target_os = "linux")]
    {
        use std::collections::BTreeSet;
        use std::time::{Duration, Instant};

        let marker = format!("FOLD_WORKER_RUN={tag}");
        let me = std::process::id();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let table: Vec<(i32, i32)> = std::fs::read_dir("/proc")
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .filter_map(|item| item.file_name().to_str()?.parse::<i32>().ok())
                .filter_map(|pid| {
                    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
                    let ppid = stat
                        .get(stat.rfind(')')? + 1..)?
                        .split_whitespace()
                        .nth(1)?
                        .parse()
                        .ok()?;
                    Some((pid, ppid))
                })
                .collect();
            let mut found: BTreeSet<i32> = table
                .iter()
                .map(|(pid, _)| *pid)
                .filter(|pid| u32::try_from(*pid).is_ok_and(|pid| pid != me))
                .filter(|pid| {
                    std::fs::read(format!("/proc/{pid}/environ")).is_ok_and(|environ| {
                        environ
                            .split(|byte| *byte == 0)
                            .any(|item| item == marker.as_bytes())
                    })
                })
                .collect();
            loop {
                let below: Vec<i32> = table
                    .iter()
                    .filter(|(pid, ppid)| !found.contains(pid) && found.contains(ppid))
                    .map(|(pid, _)| *pid)
                    .collect();
                if below.is_empty() {
                    break;
                }
                found.extend(below);
            }
            if found.is_empty() || Instant::now() >= deadline {
                return;
            }
            for pid in found {
                if let Some(pid) = rustix::process::Pid::from_raw(pid) {
                    let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = tag;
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

    /// The omp login a launch of `model` uses: the project's account of the model's provider, omp's own login for `default`, checked now. An account that only Claude Code holds is refused, never replaced by another login.
    pub(in crate::services::agents::workers) async fn omp_binding(
        &self,
        config: &ProjectConfig,
        model: Option<&str>,
    ) -> Result<login::Binding, AgentError> {
        let model = model.ok_or_else(|| {
            FoldError::new(codes::INVALID_CONFIG, "an omp role names no model")
                .with_hint("choose a model for the role in Settings → Agents")
        })?;
        let provider = fold_core::config::omp_provider(model).ok_or_else(|| {
            FoldError::new(codes::INVALID_CONFIG, "an omp model is provider/id")
                .with_hint("choose a model that omp lists in Settings → Agents")
        })?;
        let Some(name) = config.account_for(provider).cloned() else {
            return Ok(login::default_binding(provider, model).await?);
        };
        let dir = self
            .accounts_dir()
            .ok_or_else(|| accounts::not_found(&name))?;
        let provider = provider.to_owned();
        Ok(
            tokio::task::spawn_blocking(move || accounts::named_omp(&dir, &provider, &name))
                .await
                .map_err(|_| {
                    FoldError::new(codes::INTERNAL_ERROR, "the omp account lookup stopped")
                })??,
        )
    }

    /// Whether an omp launch of `row` has what its seat needs now: a reviewer its review pin, every other seat nothing more than its row.
    pub(super) async fn seat_ready(&self, row: &WorkerProcessRow) -> Result<(), AgentError> {
        match Seat::of(row.role) {
            Some(seat) if !seat.pinned() => Ok(()),
            _ => self.pin(row).await.map(drop),
        }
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
        account: &login::Binding,
        destination: Option<(String, String)>,
        row: &WorkerProcessRow,
        launch: OmpLaunch<'_>,
    ) -> Result<(Command, Option<String>), FilesError> {
        let OmpLaunch {
            seat,
            review,
            worker,
            model,
            session,
            resume,
            effort,
        } = launch;
        let model = model.ok_or(FilesError::Io)?.to_owned();
        let review = if seat.pinned() {
            Some(review.ok_or(FilesError::Io)?)
        } else {
            None
        };
        // A reviewer's prompt is the adapter's own, so only every other seat gets a launch prompt.
        let files = claude::omp_worker_files(
            &self.inner.paths,
            &row.agent,
            row.role,
            !seat.pinned(),
            worker.area_instructions.clone(),
        )
        .await?;
        let fold = launcher.fold.clone();
        let program = tokio::task::spawn_blocking(move || {
            fold.or_else(own_binary).filter(|path| path.is_file())
        })
        .await
        .map_err(|_| FilesError::Io)?
        .ok_or(FilesError::FldMissing)?;
        let mut command = Command::new(program);
        // The shell commands of every seat get the adapter's environment, so it is the environment a Claude Code worker's shell gets; omp itself gets only its isolated login.
        remove_daemon_context(&mut command);
        command
            .envs(launcher.env.iter().map(|(key, value)| (key, value)))
            .env_remove(AGENT_TAGS_ENV)
            .env_remove(ACCOUNT_ENV);
        // The supervised main works in the project folder, the human's own repository, without a start folder, as a Claude Code supervised main does; only a worker apart from it is kept out of that repository.
        match &files.start {
            Some(start) => {
                command.env(START_DIR_ENV, start);
                confine_git(&mut command, &self.inner.paths.fold_dir());
            }
            None => {
                command.env_remove(START_DIR_ENV);
            }
        }
        for key in [
            "PATH",
            "HOME",
            "USER",
            "LANG",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_RUNTIME_DIR",
            "FOLD_HOME",
            fold_core::layout::SOCKET_ENV,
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
            .arg("omp-agent")
            .arg("--agent")
            .arg(row.agent.as_str());
        command
            .args(["--seat", seat.arg(), "--run-tag"])
            .arg(&worker.run_tag);
        for rule in &worker.deny {
            command.arg("--deny-command").arg(rule);
        }
        match (review, &files.launch_prompt) {
            (Some(review), None) => {
                command
                    .arg("--proposal")
                    .arg(review.proposal.to_string())
                    .arg("--version")
                    .arg(review.version.to_string());
            }
            (None, Some(launch_prompt)) => {
                command.arg("--launch-prompt").arg(launch_prompt);
            }
            _ => return Err(FilesError::Io),
        }
        let fingerprint = files.fingerprint;
        command
            .arg("--model")
            .arg(model)
            .arg("--session-id")
            .arg(session)
            .arg("--account")
            .arg(account.name().as_str())
            .arg("--key")
            .arg(&account.key)
            .arg("--rpc-identity")
            .arg(&account.rpc_identity);
        if let Some(identity) = &account.identity {
            command.arg("--identity").arg(identity);
        }
        if let Some(profile) = &account.profile {
            command.arg("--profile").arg(profile);
        }
        if let Some((api, base_url)) = destination {
            command
                .arg("--api")
                .arg(api)
                .arg("--base-url")
                .arg(base_url);
        }
        if resume {
            command.arg("--resume");
        }
        command.args(effort_args(effort));
        Ok((command, fingerprint))
    }

    pub(super) async fn omp_turn(&self, process: &Process, text: String) -> Option<String> {
        let Some(pin) = process.review.as_ref() else {
            // Every seat but the reviewer's takes each turn as Claude Code does: its adapter runs them in order.
            return line(&Request::Turn {
                text: &text,
                version: None,
            })
            .ok();
        };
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
        // A turn that fold holds while it finishes the reviewer goes to whatever follows the stop.
        let text =
            lock(&self.inner.finishing_turns).hold(&process.agent, process.generation, text)?;
        // A reviewer that fold stops takes no new turn, which the stop would only abort: a version that came meanwhile starts it again through its owed review after the exit.
        if active.state == fold_core::WorkerState::Stopping {
            return None;
        }
        let current = self.pin(&active).await.ok()?;
        if process.turns.is_open() {
            // Keep the wake, not a second copy of the authority. after_turn serves it against the then-current version.
            lock(&self.inner.switch_turns)
                .entry(process.agent.clone())
                .or_default()
                .push((text, None));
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
            version: Some(current.version),
        })
        .ok()
    }
}

/// The turns that reached omp reviewer processes while fold finished them after their verdict (see [`Supervisor::spawn_stop`]), by agent. A hold belongs to one process: the next process of the same agent, which an owed review can start before the stop's task has ended the hold, takes its turns as usual.
#[derive(Default)]
pub(super) struct FinishingTurns(HashMap<AgentName, Held>);

struct Held {
    generation: u64,
    turns: Vec<String>,
}

impl FinishingTurns {
    /// Holds the turns of process `generation` of `agent` from now on. A second stop of the same process keeps the turns held so far; a hold of an earlier process, whose turns no process can take now, ends.
    pub(super) fn begin(&mut self, agent: &AgentName, generation: u64) {
        let held = self.0.entry(agent.clone()).or_insert(Held {
            generation,
            turns: Vec::new(),
        });
        if held.generation != generation {
            *held = Held {
                generation,
                turns: Vec::new(),
            };
        }
    }

    /// Keeps `text` when it is a turn of the process whose hold runs, else gives it back.
    pub(super) fn hold(
        &mut self,
        agent: &AgentName,
        generation: u64,
        text: String,
    ) -> Option<String> {
        match self.0.get_mut(agent) {
            Some(held) if held.generation == generation => {
                held.turns.push(text);
                None
            }
            _ => Some(text),
        }
    }

    /// Ends the hold of `agent` and returns its turns as one turn, each text once, or `None` when none came.
    pub(super) fn end(&mut self, agent: &AgentName) -> Option<String> {
        let mut turns = self.0.remove(agent)?.turns;
        let mut seen = HashSet::new();
        turns.retain(|text| seen.insert(text.clone()));
        (!turns.is_empty()).then(|| turns.join("\n\n"))
    }
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Request<'a> {
    Init,
    Turn {
        text: &'a str,
        /// A reviewer's version; the turn of every other seat has none.
        #[serde(skip_serializing_if = "Option::is_none")]
        version: Option<u32>,
    },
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

/// The adapter's arguments for the launch's `effort`: the effort the role or the experiment arm set, which the model must list, or else fold's default for omp, which applies only when the model lists it, so omp never runs a worker at its own default of `high` unseen.
fn effort_args(effort: Option<fold_core::effort::Effort>) -> [&'static str; 2] {
    match effort {
        Some(effort) => ["--effort", effort.as_str()],
        None => [
            "--default-effort",
            fold_core::effort::Effort::OMP_DEFAULT.as_str(),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_omp_launch_passes_the_set_effort_or_folds_default() {
        use fold_core::effort::Effort;
        assert_eq!(effort_args(Some(Effort::Low)), ["--effort", "low"]);
        assert_eq!(effort_args(Some(Effort::Max)), ["--effort", "max"]);
        assert_eq!(effort_args(None), ["--default-effort", "medium"]);
    }

    fn agent() -> AgentName {
        AgentName::parse("inspector").unwrap()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_sweep_kills_the_processes_of_its_run_tag_and_their_children_only() {
        use std::os::unix::process::ExitStatusExt;

        let space = run_space();
        let tag = run_tag(&space, 7, 3);
        assert_eq!(tag, format!("{space}-7-3"));
        let spawn = |tag: &str, script: &str| {
            std::process::Command::new("sh")
                .args(["-c", script])
                .env("FOLD_WORKER_RUN", tag)
                .spawn()
                .unwrap()
        };
        let mut tagged = spawn(&tag, "sleep 30 & wait");
        // The same row and generation of another project's supervisor.
        let mut other = spawn(&run_tag(&run_space(), 7, 3), "exec sleep 30");
        // The shell must have started, with its environment, before the sweep reads it.
        let environ = format!("/proc/{}/environ", tagged.id());
        while !std::fs::read(&environ).is_ok_and(|bytes| !bytes.is_empty()) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        kill_tagged(&tag);
        assert_eq!(tagged.wait().unwrap().signal(), Some(9));
        assert_eq!(other.try_wait().unwrap(), None);
        other.kill().unwrap();
        other.wait().unwrap();
    }

    #[test]
    fn every_role_has_its_adapter_seat() {
        let seats: Vec<Option<&str>> = Role::ALL
            .into_iter()
            .map(|role| Seat::of(role).map(Seat::arg))
            .collect();
        let expected: Vec<Option<&str>> = Role::ALL
            .into_iter()
            .map(|role| match role {
                Role::Reviewer => Some("reviewer"),
                Role::TaskWorker => Some("task-worker"),
                Role::AreaLead => Some("area-lead"),
                Role::ReviewLead => Some("review-lead"),
                Role::Main => Some("main"),
            })
            .collect();
        assert_eq!(seats, expected);
    }

    #[test]
    fn a_task_workers_turn_carries_no_version() {
        assert_eq!(
            line(&Request::Turn {
                text: "build",
                version: None
            })
            .unwrap(),
            "{\"type\":\"turn\",\"text\":\"build\"}\n"
        );
        assert_eq!(
            line(&Request::Turn {
                text: "review",
                version: Some(2)
            })
            .unwrap(),
            "{\"type\":\"turn\",\"text\":\"review\",\"version\":2}\n"
        );
    }

    #[test]
    fn a_hold_keeps_only_the_turns_of_the_process_fold_finishes() {
        let mut turns = FinishingTurns::default();
        assert_eq!(
            turns.hold(&agent(), 3, "before".into()),
            Some("before".into())
        );
        turns.begin(&agent(), 3);
        assert_eq!(turns.hold(&agent(), 3, "message".into()), None);
        // The owed review can start the next process before the stop's task ends the hold: that process takes its turn.
        assert_eq!(
            turns.hold(&agent(), 4, "review".into()),
            Some("review".into())
        );
        let other = AgentName::parse("checker").unwrap();
        assert_eq!(turns.hold(&other, 3, "other".into()), Some("other".into()));
        assert_eq!(turns.end(&agent()).as_deref(), Some("message"));
        assert_eq!(
            turns.hold(&agent(), 3, "after".into()),
            Some("after".into())
        );
    }

    #[test]
    fn the_end_of_a_hold_gives_each_turn_once_and_keeps_nothing() {
        let mut turns = FinishingTurns::default();
        turns.begin(&agent(), 1);
        assert_eq!(turns.end(&agent()), None);
        assert_eq!(turns.end(&agent()), None);
        turns.begin(&agent(), 1);
        for text in ["wake", "notice", "wake"] {
            assert_eq!(turns.hold(&agent(), 1, text.into()), None);
        }
        // A second stop of the same process keeps what came.
        turns.begin(&agent(), 1);
        assert_eq!(turns.end(&agent()).as_deref(), Some("wake\n\nnotice"));
        assert!(turns.0.is_empty());
        // A hold of a process that has ended gives way to the next process's hold.
        turns.begin(&agent(), 1);
        assert_eq!(turns.hold(&agent(), 1, "stale".into()), None);
        turns.begin(&agent(), 2);
        assert_eq!(turns.end(&agent()), None);
        assert!(turns.0.is_empty());
    }
}
