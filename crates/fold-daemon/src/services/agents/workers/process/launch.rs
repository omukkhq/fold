use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use fold_core::accounts::{AccountName, AccountStamp};
use fold_core::config::{RoleSettings, Runtime};
use fold_core::effort::Effort;
use fold_core::events::types;
use fold_core::experiments::Setting;
use fold_core::roles::{
    CLAUDE_NOT_FOUND, DISK_FULL, FILES, FLD_MISSING, model_of_tasks, needs_restart,
    needs_update_note, reload_note, resolve_model, restart_hint,
};
use fold_core::tool_schemas::changed_tools;
use fold_core::{AgentName, EventActor, FoldError, NewEvent, Role, WorkerState, codes};
use fold_store::StoreError;
use fold_store::agents::{self, ProcessEnd, WorkerProcessRow};
use fold_store::tasks::claims::{self, ClaimTarget, ReleaseReason};
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::process::ChildStdin;
use tokio::sync::{mpsc, watch};

use super::claude::{self, FilesError};
use super::experiment;
use super::omp;
use super::stderr::StderrTail;
use super::{
    Control, Input, Launcher, Process, Running, StartWatch, Supervisor, Turns, lock, own_binary,
    stdin_sink,
};
use crate::services::agents::accounts::lifecycle::LoginKey;
use crate::services::agents::claude::effort_supported;
use crate::services::agents::workers::account::omp_levels;
use crate::services::agents::workers::code_of;
use crate::services::agents::workers::new_session;
use crate::services::agents::{AgentError, Told, accounts};
use crate::services::events::EventBuffer;
use crate::services::projects::load_config;
use crate::services::tasks::notify_ended_requester_in_tx;
use crate::support::lower_priority;
use fold_core::accounts::LoginState;

/// What a new session that starts only to answer messages, after fold removed the files of the earlier one, is told after its hand-off.
const ANSWER_ONLY: &str = "You have a new session only to answer messages. Check your inbox; leave other work for your next assignment turn.";

impl Supervisor {
    /// Runs Claude Code for the row, which a committed command left in state `starting`: a new session, or `--resume` of the row's session. Each launch reads the model again with [`resolve_model`], from the row's requested model, the model of a task worker's tasks, the area's profile and the role's settings, never from the model the row shows, and gives no worker an advisor. `turn` is the first user turn; without one a resumed worker waits idle for its next notice. A new session records the installed fld's fingerprint of the role's skill text, also when a pause ends its start; a resumed one whose recorded fingerprint differs gets the update note before its first turn, whichever turn that is, and records the new fingerprint once that turn is written. A process that cannot start, for an unreadable configuration, files that cannot be written, a failed spawn or a process that cannot be recorded, leaves the row `failed` with `worker.failed` and gives no [`StartWatch`], so no `starting` row holds a place under the limits.
    pub(in crate::services::agents::workers) async fn launch(
        &self,
        row: &WorkerProcessRow,
        resume: bool,
        turn: Option<String>,
    ) -> Result<Option<StartWatch>, AgentError> {
        let moved = self.move_at_start(row).await?;
        let row = moved.as_ref().unwrap_or(row);
        let config = match load_config(&self.inner.paths).await {
            Ok(config) => config,
            Err(error) => {
                tracing::warn!(agent = %row.agent, code = error.code().unwrap_or(codes::INTERNAL_ERROR), "could not read the configuration for a worker");
                self.fail(row.id, &row.agent, "config").await?;
                return Ok(None);
            }
        };
        // Held until the process is in place, so no interactive main session binds meanwhile.
        let _main_start = if row.role == Role::Main {
            match self.claim_main_start(&config) {
                Ok(start) => Some(start),
                Err(refusal) => {
                    tracing::warn!(agent = %row.agent, code = code_of(&refusal), "the supervised main may not run now");
                    self.fail(row.id, &row.agent, code_of(&refusal)).await?;
                    return Ok(None);
                }
            }
        } else {
            None
        };
        // New role settings apply to a new assignment, not to an automatic resumption.
        let configured = config.role(row.role);
        let mut role_settings = configured.clone();
        let runtime = row.planned_runtime;
        role_settings.runtime = runtime;
        role_settings.model.clone_from(&row.planned_model);
        let mut settings = role_settings.clone();
        let mut area_instructions = None;
        let mut area_profile = None;
        if let Some(area) = &row.area {
            match agents::find_area(self.inner.store.read(), area).await {
                Ok(Some(area)) => {
                    settings = settings.with_area(&area.profile);
                    area_instructions = area
                        .profile
                        .instructions
                        .clone()
                        .map(|text| (area.name, text));
                    area_profile = Some(area.profile);
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(agent = %row.agent, code = error.log_code(), "could not read the area profile for a worker");
                    self.fail(row.id, &row.agent, "config").await?;
                    return Ok(None);
                }
            }
        }
        if row.role == Role::Reviewer {
            match reviewer_denies(self.inner.store.read(), row.id, settings).await {
                Ok(with_denies) => settings = with_denies,
                Err(error) => {
                    tracing::warn!(agent = %row.agent, code = error.log_code(), "could not read the area profiles of a reviewer's proposals");
                    self.fail(row.id, &row.agent, "config").await?;
                    return Ok(None);
                }
            }
        }
        let task_model = match task_model(self.inner.store.read(), row).await {
            Ok(model) => model,
            Err(error) => {
                tracing::warn!(agent = %row.agent, code = error.log_code(), "could not read the models of a task worker's tasks");
                self.fail(row.id, &row.agent, "config").await?;
                return Ok(None);
            }
        };
        let model = resolve_model(
            row.role,
            row.requested_model.as_deref(),
            task_model.as_deref(),
            area_profile.as_ref(),
            &role_settings,
        );
        if let Err(refusal) = runtime.check_launch_models(
            row.role,
            role_settings.model.as_deref(),
            [row.requested_model.as_deref(), task_model.as_deref(), model],
        ) {
            self.fail(row.id, &row.agent, refusal.code()).await?;
            return Ok(None);
        }
        let launcher = lock(&self.inner.launcher).clone();
        // The role's effort was checked against its own runtime and, for omp, its model, so a launch on another one, such as an area's model, runs at fold's default.
        let role_effort = fold_core::effort::for_assignment(&configured, runtime, model);
        let arm_launch = experiment::ArmLaunch { runtime, model };
        let launch_arm = match self
            .launch_arm(row, &config, &launcher, &arm_launch, self.inner.clock.now())
            .await
        {
            Ok(arm) => arm,
            Err(error) => {
                tracing::warn!(agent = %row.agent, code = error.log_code(), "could not read or assign the worker's experiment arm");
                self.fail(row.id, &row.agent, "config").await?;
                return Ok(None);
            }
        };
        // The arm's value applies to this launch only; the project's config stays as it is.
        let mut arm_settings = role_settings.clone();
        arm_settings.effort = role_effort;
        match launch_arm
            .as_ref()
            .and_then(|arm| arm.variable.setting(&arm.value, runtime))
        {
            Some(Setting::Effort(effort)) => arm_settings.effort = effort,
            Some(Setting::CacheTtl(ttl)) => settings.cache_ttl = ttl,
            None => {}
        }
        // Every Claude Code launch but the supervised main's turns the advisor tool off, so the route records that its turns made no advisor call.
        let advisor_disabled = runtime == Runtime::Claude && row.role != Role::Main;
        // Without an effort of the role or the arm, `default` arms included, a Claude Code launch passes fold's default; an omp launch passes it below, once omp's levels for the model are known.
        let chosen = match arm_settings.effort {
            None if runtime == Runtime::Claude => Some(Effort::DEFAULT),
            chosen => chosen,
        };
        // The route records only an effort the launch passes: a Claude Code too old for `--effort` runs at its own default.
        let mut effort = chosen.filter(|effort| {
            effort.accepted(runtime)
                && (runtime == Runtime::Omp || effort_supported(launcher.claude_version))
        });
        let (openai, seat, review, destination) = if runtime == Runtime::Omp {
            let pinned = match omp::Seat::of(row.role) {
                Some(omp::Seat::Reviewer) => self
                    .pin(row)
                    .await
                    .ok()
                    .map(|pin| (omp::Seat::Reviewer, Some(pin))),
                Some(seat) => Some((seat, None)),
                None => None,
            };
            let Some((seat, pin)) = pinned else {
                if self.finish_decided_review(row).await? {
                    return Ok(None);
                }
                self.fail(row.id, &row.agent, codes::REVIEW_CLAIM_REQUIRED)
                    .await?;
                return Ok(None);
            };
            let binding = match self.omp_binding(&config, model).await {
                Ok(binding) => binding,
                Err(error) => {
                    let code = super::super::code_of(&error);
                    tracing::warn!(agent = %row.agent, code, "the omp login of a worker is not available");
                    self.fail(row.id, &row.agent, code).await?;
                    return Ok(None);
                }
            };
            if effort.is_none() {
                effort = self.omp_default_effort(&binding, model).await;
            }
            let destination = agents::routes::destination(self.inner.store.read(), row.id).await?;
            (Some(binding), Some(seat), pin, destination)
        } else {
            (None, None, None, None)
        };
        let account = match config
            .account_for(fold_core::config::ANTHROPIC)
            .filter(|_| runtime == Runtime::Claude)
        {
            None => None,
            Some(name) => match account_binding(&launcher, name).await {
                Ok(Some(found)) => Some(found),
                Ok(None) => {
                    let held_by_omp = match launcher.accounts.clone() {
                        Some(dir) => {
                            let name = name.clone();
                            tokio::task::spawn_blocking(move || {
                                accounts::omp::holds_anthropic(&dir, &name)
                            })
                            .await
                            .ok()
                            .and_then(Result::ok)
                            .unwrap_or(false)
                        }
                        None => false,
                    };
                    let code = if held_by_omp {
                        codes::ACCOUNT_RUNTIME_MISMATCH
                    } else {
                        codes::ACCOUNT_NOT_FOUND
                    };
                    tracing::warn!(agent = %row.agent, account = %name, code, "the project names an account Claude Code cannot use on this host");
                    self.fail(row.id, &row.agent, code).await?;
                    return Ok(None);
                }
                Err(error) => {
                    tracing::warn!(agent = %row.agent, code = error.code(), "could not read the project's account for a worker");
                    self.fail(row.id, &row.agent, error.code()).await?;
                    return Ok(None);
                }
            },
        };
        // A drained or disabled login never binds, and no other login takes its place: the row waits for it without a process.
        let bound_login = match (&account, &openai) {
            (Some((stamp, _)), _) => Some(LoginKey::new(
                Runtime::Claude,
                fold_core::config::ANTHROPIC,
                &stamp.name,
            )),
            (None, Some(binding)) => binding
                .stamp
                .as_ref()
                .map(|stamp| LoginKey::new(Runtime::Omp, &binding.provider, &stamp.name)),
            (None, None) => None,
        };
        if let Some(login) = &bound_login
            && let Some(state) = self.login_refusal(row, login).await
        {
            if !self.park_for_login(row, login, state).await? {
                tracing::warn!(agent = %row.agent, "a worker changed while fold kept it from its login");
            }
            return Ok(None);
        }
        #[cfg(feature = "failpoints")]
        fail::fail_point!("launch_after_login_gate");
        let native_key = account
            .as_ref()
            .and_then(|(_, binding)| binding.native_dir())
            .map(|dir| {
                accounts::native_key(dir).ok_or(StoreError::Corrupt("native account reference"))
            })
            .transpose()?
            .or_else(|| openai.as_ref().map(|login| login.key.as_str()));
        let stamp = account
            .as_ref()
            .map(|(stamp, _)| stamp)
            .or_else(|| openai.as_ref().and_then(|login| login.stamp.as_ref()));
        let rollover = if resume {
            self.account_rollover(row, native_key).await?
        } else {
            None
        };
        // An omp session that no process opened, such as one whose first start found no login, has no conversation to resume.
        let resume = resume
            && rollover.is_none()
            && (runtime == Runtime::Claude
                || row.omp_registered_session.as_deref() == Some(row.session_id.as_str()));
        let session_id = rollover
            .as_ref()
            .map_or(row.session_id.as_str(), |(id, _)| id.as_str());
        let fingerprint = launcher.fingerprints.get(&row.role).cloned();
        let tools: Vec<(String, String)> = launcher
            .tools
            .iter()
            .map(|(name, hash)| (name.clone(), hash.clone()))
            .collect();
        // Known before the spawn, so the shell commands of an omp worker carry the tag of this very process.
        let generation = self.inner.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let prepared = match (openai.as_ref(), seat) {
            (Some(binding), Some(seat)) => {
                let worker = omp::WorkerLaunch {
                    run_tag: omp::run_tag(&self.inner.run_space, row.id, generation),
                    deny: settings.deny_commands.clone(),
                    area_instructions,
                };
                let launch = omp::OmpLaunch {
                    seat,
                    review,
                    worker,
                    model,
                    session: session_id,
                    resume,
                    effort,
                };
                self.omp_command(&launcher, binding, destination, row, launch)
                    .await
            }
            _ if runtime == Runtime::Claude => {
                let launch = claude::Launch {
                    agent: &row.agent,
                    role: row.role,
                    session_id,
                    resume,
                    model,
                    effort,
                    account: account.as_ref(),
                };
                launch
                    .command(&self.inner.paths, &launcher, settings, area_instructions)
                    .await
                    .map(|(command, fingerprint)| (command, Some(fingerprint)))
            }
            _ => Err(FilesError::Io),
        };
        let (mut command, prompt_fingerprint) = match prepared {
            Ok(prepared) => prepared,
            Err(FilesError::FldMissing) => {
                tracing::warn!(agent = %row.agent, "the fld binary of the worker's MCP server is not there");
                self.fail(row.id, &row.agent, FLD_MISSING).await?;
                return Ok(None);
            }
            Err(FilesError::Io) => {
                tracing::warn!(agent = %row.agent, "could not write the worker's files");
                self.fail(row.id, &row.agent, FILES).await?;
                return Ok(None);
            }
            Err(FilesError::DiskFull) => {
                tracing::warn!(agent = %row.agent, "could not write the worker's files: the disk is full");
                self.fail(row.id, &row.agent, DISK_FULL).await?;
                return Ok(None);
            }
        };
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // The worker leads a process group of its own, so the signals of a stop reach the commands its tools started too.
            .process_group(0)
            .kill_on_drop(true);
        lower_priority(&mut command, launcher.nice);
        let login = if stamp.is_none() {
            self.login_mark_of(runtime).await
        } else {
            None
        };
        #[cfg(feature = "failpoints")]
        fail::fail_point!("worker_launch_before_spawn");
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) if claude::missing(&error, &command, &launcher) => {
                tracing::warn!(agent = %row.agent, "found no claude on the PATH the daemon gives workers");
                self.fail(row.id, &row.agent, CLAUDE_NOT_FOUND).await?;
                return Ok(None);
            }
            Err(_) => {
                tracing::warn!(agent = %row.agent, runtime = runtime.as_str(), "could not start the worker process");
                self.fail(row.id, &row.agent, "spawn").await?;
                return Ok(None);
            }
        };
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            self.fail(row.id, &row.agent, "spawn").await?;
            return Ok(None);
        };
        let pid = child.id();
        let (input, inputs) = mpsc::unbounded_channel();
        let (exit, exited) = watch::channel(false);
        let detached = Arc::new(AtomicBool::new(false));
        let reaped = Arc::new(AtomicBool::new(false));
        let turns = Arc::new(Turns::default());
        let park_ended = Arc::new(AtomicBool::new(false));
        let (session, sessions) = watch::channel(None);
        let review = review.map(|pin| Arc::new(std::sync::Mutex::new(pin)));
        let process = Process {
            id: row.id,
            runtime,
            model: model.map(str::to_owned),
            review: review.clone(),
            agent: row.agent.clone(),
            generation,
            pid,
            resumed: resume,
            session_id: session_id.to_owned(),
            native: native_key.is_some(),
            lost_after_ready: watch::channel(false).0,
            session: Arc::new(session),
            stderr: StderrTail::read(stderr),
            turns: Arc::clone(&turns),
            park_ended: Arc::clone(&park_ended),
            confined: starts_apart(row.role),
        };
        let start = StartWatch {
            session: sessions,
            exited: exited.clone(),
        };
        if stamp.is_none() {
            self.default_login_at_start(generation, login);
        }
        let mut route = agents::routes::Route {
            runtime,
            session_id: session_id.to_owned(),
            account: stamp.map_or_else(AccountName::default_account, |s| s.name.clone()),
            account_added_at: stamp.map(|stamp| stamp.added_at),
            native: native_key.is_some(),
            native_key: native_key.map(str::to_owned),
            model: model.map(str::to_owned),
            advisor_disabled,
            effort,
            experiment_arm: launch_arm.as_ref().map(|arm| arm.id),
            prompt_fingerprint,
            pid: pid.map(i64::from),
            started_at: row.started_at,
        };
        let bound = NewEvent::new(types::WORKER_ROUTE_BOUND, EventActor::fold())?.data(json!({
            "agent": row.agent.as_str(), "role": row.role.as_str(), "runtime": runtime.as_str(),
            "account": route.account.as_str(), "fresh_session": !resume,
        }))?;
        let mut buffer = EventBuffer::new();
        let run = Running {
            generation,
            runtime,
            review,
            input: input.clone(),
            exited,
            pid,
            detached: Arc::clone(&detached),
            reaped: Arc::clone(&reaped),
            turns,
            account: stamp.cloned(),
            model: model.map(str::to_owned),
            park_ended,
        };
        lock(&self.inner.running).insert(row.agent.clone(), run.clone());
        lock(&self.inner.dormant).remove(&row.agent);
        self.inner
            .streams
            .started(&row.agent, generation, self.inner.clock.now());
        // A stop or a pause that came after the start committed but before the process was in `running` found no process to end. The row is read only now that the process is there, so either that stop or pause sees the process or this check sees it.
        let idle = turn.is_none();
        let now = self.inner.clock.now();
        let current = self
            .inner
            .store
            .write(async |tx| {
                let found = agents::find_worker_process(tx.conn(), &row.agent)
                    .await?
                    .filter(|current| {
                        current.id == row.id
                            && current.state == WorkerState::Starting
                            && current.session_id == session_id
                            && current.planned_runtime == runtime
                            && current.planned_model == row.planned_model
                    });
                let paused = agents::pause_state(tx.conn()).await?.is_paused();
                let mut update = None;
                // A new session whose start a pause ends records its fingerprint all the same, as the resume of the pause continues that session.
                if let (Some(_), Some(fingerprint)) = (&found, &fingerprint)
                    && !resume
                {
                    agents::set_fold_fingerprint(tx, row.id, fingerprint).await?;
                    agents::record_tool_schema_hashes(tx, fingerprint, &tools).await?;
                }
                if let Some(found) = found.as_ref().filter(|_| !paused) {
                    agents::set_worker_pid(tx, row.id, pid).await?;
                    route.started_at = found.started_at;
                    agents::routes::record(tx, row.id, &route).await?;
                    buffer.append(tx, &bound, now).await?;
                    agents::forget_made_up_model(tx, row.id).await?;
                    if idle {
                        agents::set_worker_state(tx, row.id, WorkerState::Idle, now).await?;
                    }
                    // An area lead or the review lead keeps the older fingerprint until the check after its turn asks it to hand off into a fresh session.
                    if let Some(fingerprint) = &fingerprint
                        && resume
                        && !hands_off_on_update(row.role)
                        && needs_update_note(found.fold_fingerprint.as_deref(), Some(fingerprint))
                    {
                        let changed = match found.fold_fingerprint.as_deref() {
                            Some(older) => {
                                let older = agents::tool_schema_hashes(tx.conn(), older).await?;
                                (!older.is_empty()).then(|| changed_tools(&older, &launcher.tools))
                            }
                            None => None,
                        };
                        update = Some(Update {
                            note: reload_note(row.role, changed.as_deref()),
                            fingerprint: fingerprint.clone(),
                            tools: tools.clone(),
                        });
                    }
                }
                Ok::<_, StoreError>((found.is_some(), paused, update))
            })
            .await;
        let (starting, paused, update) = match current {
            Ok(found) => found,
            Err(error) => {
                self.forget(&process);
                self.forget_wait_generation(generation);
                tracing::warn!(agent = %row.agent, code = error.log_code(), "could not record a worker's process");
                // Dropping the child on return kills the process.
                self.fail(row.id, &row.agent, "record").await?;
                return Ok(None);
            }
        };
        self.inner.bus.publish(buffer);
        // A paused project keeps the row `starting` for the resume, as a daemon stop keeps a running row.
        if paused {
            detached.store(true, Ordering::SeqCst);
        }
        if !starting || paused {
            tokio::spawn(
                self.clone()
                    .feed(stdin, inputs, process.clone(), None, None),
            );
            tokio::spawn(
                self.clone()
                    .drive(child, stdout, process, exit, detached, reaped),
            );
            let supervisor = self.clone();
            tokio::spawn(async move { supervisor.terminate(&run, false).await });
            return Ok(None);
        }
        // A disable that came after the gate above either finds this process in `running` or is found here; the launch that bound the login lets only a disable refuse it now.
        if let Some(held) = &bound_login
            && self.login_refusal(row, held).await == Some(LoginState::Disabled)
        {
            run.detached.store(true, Ordering::SeqCst);
            tokio::spawn(
                self.clone()
                    .feed(stdin, inputs, process.clone(), None, None),
            );
            tokio::spawn(
                self.clone()
                    .drive(child, stdout, process, exit, detached, reaped),
            );
            let supervisor = self.clone();
            let (row, held) = (row.clone(), held.clone());
            tokio::spawn(async move {
                supervisor.terminate(&run, false).await;
                supervisor.until_exit_done(&row.agent).await;
                if let Err(error) = supervisor
                    .park_for_login(&row, &held, LoginState::Disabled)
                    .await
                {
                    tracing::warn!(agent = %row.agent, code = code_of(&error), "could not hold a worker whose login was disabled at its start");
                }
            });
            return Ok(None);
        }
        if runtime == Runtime::Omp {
            self.watch_reopened_session(&process, &run);
        }
        let _ = input.send(Input::Control(Control::Initialize(self.request_id())));
        if let Some(turn) = turn {
            let _ = input.send(Input::Turn(turn));
        }
        self.inner
            .push
            .register_stdin(&row.agent, stdin_sink(input.clone()));
        tokio::spawn(self.clone().feed(
            stdin,
            inputs,
            process.clone(),
            update,
            rollover.map(|(_, context)| context),
        ));
        tokio::spawn(
            self.clone()
                .drive(child, stdout, process, exit, detached, reaped),
        );
        Ok(Some(start))
    }

    /// Authentication recovery can reopen the native session after the original start watcher saw Ready.
    fn watch_reopened_session(&self, process: &Process, run: &Running) {
        let supervisor = self.clone();
        let agent = process.agent.clone();
        let mut lost = process.lost_after_ready.subscribe();
        let mut ended = run.exited.clone();
        let was_abandoned = run.detached.clone();
        tokio::spawn(async move {
            if lost.wait_for(|signal| *signal).await.is_ok()
                && ended.wait_for(|exit| *exit).await.is_ok()
                && !was_abandoned.load(Ordering::SeqCst)
            {
                supervisor.start_lost(agent, None).await;
            }
        });
    }

    /// A native sign-in owns its transcript directory. An older installation's sessions belong to the shared default directory, never a named native login. A session whose files garbage collection removed has nothing to resume either, so its start begins a new session the same way.
    async fn account_rollover(
        &self,
        row: &WorkerProcessRow,
        native_key: Option<&str>,
    ) -> Result<Option<(String, String)>, AgentError> {
        let read = self.inner.store.read();
        let removed = agents::removed_session(read, row.id).await?.as_deref()
            == Some(row.session_id.as_str());
        let previous = agents::routes::latest(read, row.id, &row.session_id).await?;
        let runtime_changed = previous
            .as_ref()
            .map_or(Runtime::Claude, |route| route.runtime)
            != row.planned_runtime;
        if !removed
            && !runtime_changed
            && previous
                .as_ref()
                .and_then(|route| route.native_key.as_deref())
                == native_key
        {
            return Ok(None);
        }
        let (reason, answer_only, event_reason) = if removed {
            (
                "fold removed the files of your earlier session after it went unused, so you do not remember it. This is a new session for the same assignment. Use current fold records, open questions and your inbox. Do not repeat an accepted submission.",
                ANSWER_ONLY,
                "session_removed",
            )
        } else {
            (
                "This is a new runtime or account session for the same assignment. Use current fold records, open questions and your inbox. Reconcile any earlier decisions before continuing. Do not repeat an accepted submission.",
                if runtime_changed {
                    "The runtime changed. You have a new session only to answer messages. Check your inbox; leave other work for your next assignment turn."
                } else {
                    "The account changed. You have a new session only to answer messages. Check your inbox; leave other work for your next assignment turn."
                },
                if runtime_changed {
                    "runtime_changed"
                } else {
                    "account_changed"
                },
            )
        };
        let session = new_session()?;
        // A session whose files are gone always gets the hand-off of a new session, with the records and a lead's latest note, since the worker remembers nothing of it.
        let context = if self.tells_owed_work(&row.agent) {
            let text = self
                .fresh_instructions(row, &session, reason, None, &Told::default())
                .await?;
            self.role_turn(row, &text).await?
        } else if removed {
            let text = self
                .fresh_instructions(row, &session, reason, Some(ANSWER_ONLY), &Told::default())
                .await?;
            self.role_turn(row, &text).await?
        } else {
            answer_only.to_owned()
        };
        let mut buffer = EventBuffer::new();
        let changed = self
            .inner
            .store
            .write(async |tx| {
                let Some(current) = agents::find_worker_process(tx.conn(), &row.agent).await?
                else {
                    return Ok::<_, AgentError>(false);
                };
                if current.id != row.id
                    || current.session_id != row.session_id
                    || current.state != WorkerState::Starting
                    || agents::pause_state(tx.conn()).await?.is_paused()
                {
                    return Ok(false);
                }
                let now = crate::services::start_ordered_now(tx, &*self.inner.clock).await?;
                let end = if removed {
                    agents::SessionEnd::Lost
                } else if runtime_changed {
                    agents::SessionEnd::RuntimeChanged
                } else {
                    agents::SessionEnd::AccountChanged
                };
                agents::routes::change_session_for(tx, row.id, &session, end, now).await?;
                let event =
                    NewEvent::new(types::WORKER_REFRESHED, EventActor::fold())?.data(json!({
                        "agent":row.agent.as_str(), "role":row.role.as_str(), "reason":event_reason
                    }))?;
                buffer.append(tx, &event, now).await?;
                Ok(true)
            })
            .await?;
        if !changed {
            return Err(FoldError::new(
                codes::WORKER_BUSY,
                "the worker stopped or changed during account selection",
            )
            .with_hint("call list_workers to inspect the current assignment")
            .into());
        }
        lock(&self.inner.replays).remove(&row.agent);
        self.inner.bus.publish(buffer);
        Ok(Some((session, context)))
    }

    /// Records a worker whose process could not start. A row that another start replaced, or that has ended already, is left as it is. A worker that failed before its first turn gives its claims back, unless it failed because it cannot reach fold: then it keeps them, as in a pause, for the daemon start that resumes it. An omp worker also keeps them when its failure shows Needs you, such as its login, an omp too old, a model or an effort omp does not list, or a changed destination: the person's step resumes it on its own work. So does a worker whose start fails on the runtime a person moved it to.
    pub(super) async fn fail(
        &self,
        id: i64,
        agent: &AgentName,
        reason: &str,
    ) -> Result<(), AgentError> {
        self.fail_when(id, agent, reason, None, |_| true)
            .await
            .map(|_| ())
    }

    /// [`Supervisor::fail`] of a row that `still` holds for, read in the transaction that ends it. Returns whether it ended the row.
    pub(super) async fn fail_when(
        &self,
        id: i64,
        agent: &AgentName,
        reason: &str,
        error: Option<&str>,
        still: impl Fn(&WorkerProcessRow) -> bool,
    ) -> Result<bool, AgentError> {
        let now = self.inner.clock.now();
        let mut buffer = EventBuffer::new();
        let failed = self
            .inner
            .store
            .write(async |tx| {
                let current = agents::find_worker_process(tx.conn(), agent).await?;
                let Some(current) = current.filter(|current| {
                    current.id == id && current.state.is_running() && still(current)
                }) else {
                    return Ok(false);
                };
                if let Some(error) = error {
                    agents::set_exit_error(tx, id, error, now).await?;
                }
                agents::record_exit(tx, id, ProcessEnd::Failed(reason), None, now).await?;
                agents::close_open_questions(tx, id, now).await?;
                let event = NewEvent::new(types::WORKER_FAILED, EventActor::fold())?
                    .data(json!({"agent": agent.as_str(), "reason": reason}))?;
                buffer.append(tx, &event, now).await?;
                // A start that fails on the runtime a person moved the worker to keeps its work for the person's next step.
                let moved = agents::moves::find(tx.conn(), id)
                    .await?
                    .is_some_and(|found| !found.is_pending() && found.changes_runtime());
                if current.turns == 0
                    && !moved
                    && !needs_restart(reason)
                    && !(current.planned_runtime == Runtime::Omp && restart_hint(reason).is_some())
                {
                    give_back_claims(tx, &mut buffer, &current, now).await?;
                }
                notify_ended_requester_in_tx(tx, &mut buffer, agent, now).await?;
                Ok::<_, AgentError>(true)
            })
            .await?;
        self.inner.bus.publish(buffer);
        Ok(failed)
    }

    /// fold's effort for an omp launch whose role and experiment arm name none: [`Effort::DEFAULT`] when omp lists it for `model` under `binding`'s login, so the launch passes it and the route records the effort that runs. A model that lists no such level, or a list that cannot be read, leaves none, and omp runs at its own default.
    async fn omp_default_effort(
        &self,
        binding: &accounts::omp::Binding,
        model: Option<&str>,
    ) -> Option<Effort> {
        let levels = omp_levels(
            self.accounts_dir().as_deref(),
            binding.profile.as_deref(),
            model?,
        )
        .await;
        match levels {
            Ok(levels) => levels
                .filter(|levels| Effort::DEFAULT.listed(levels))
                .map(|_| Effort::DEFAULT),
            Err(error) => {
                tracing::info!(
                    code = error.code(),
                    "an omp launch without an effort runs at omp's own default, as omp's levels for its model cannot be read"
                );
                None
            }
        }
    }

    /// Whether the fld binary that a worker's MCP configuration starts is there.
    pub(super) async fn fld_present(&self) -> bool {
        let fold = lock(&self.inner.launcher).fold.clone();
        tokio::task::spawn_blocking(move || {
            fold.or_else(own_binary).is_some_and(|fold| fold.is_file())
        })
        .await
        .unwrap_or(false)
    }

    /// Writes the lines of the input channel to the process's stdin until the channel closes or a `Close` arrives, which closes stdin so Claude Code exits after its turn. Each user turn makes the worker `working`. With `update`, the first user turn starts with the update note, and the write that marks it working records the update's fingerprint.
    async fn feed(
        self,
        mut stdin: ChildStdin,
        mut inputs: mpsc::UnboundedReceiver<Input>,
        process: Process,
        mut update: Option<Update>,
        mut fresh: Option<String>,
    ) {
        while let Some(input) = inputs.recv().await {
            let (input, mut receipt, notice) = match input {
                Input::Notice(text, receipt) => (Input::Turn(text), receipt, true),
                input => (input, None, false),
            };
            let (line, turn) = match input {
                Input::Control(control) if process.runtime == Runtime::Omp => {
                    (omp::control(control), None)
                }
                Input::Control(control) => (claude::control(control), None),
                Input::Turn(text) => {
                    let (text, kept) = if notice {
                        match self.holds_for_stop(&process, text, receipt.take()).await {
                            Some(turn) => turn,
                            None => continue,
                        }
                    } else {
                        (text, receipt.take())
                    };
                    let Some((text, kept)) = self.holds_for_switch(&process, text, kept).await
                    else {
                        continue;
                    };
                    receipt = kept;
                    // A switch never starts a paid turn by itself, even when the new login needs a fresh session.
                    let noted = update.take();
                    let prefix = fresh.take();
                    let text = match prefix
                        .as_deref()
                        .or_else(|| noted.as_ref().map(|u| u.note.as_str()))
                    {
                        Some(note) => format!("{note}\n\n{text}"),
                        None => text,
                    };
                    let line = match process.runtime {
                        Runtime::Claude => claude::turn(text),
                        Runtime::Omp => {
                            let Some(line) = self.omp_turn(&process, text).await else {
                                continue;
                            };
                            Ok(line)
                        }
                    };
                    (line, Some(noted))
                }
                // Each notice is a turn by now.
                Input::Notice(..) => continue,
                Input::Close => break,
            };
            let Ok(line) = line else { continue };
            if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                break;
            }
            if let Some(noted) = turn {
                process.turns.written(receipt);
                self.turn_written(&process);
                let marked = self
                    .inner
                    .store
                    .write(async |tx| {
                        if let Some(noted) = &noted {
                            agents::set_fold_fingerprint(tx, process.id, &noted.fingerprint)
                                .await?;
                            agents::record_tool_schema_hashes(tx, &noted.fingerprint, &noted.tools)
                                .await?;
                        }
                        agents::mark_worker_working(tx, process.id).await
                    })
                    .await;
                if let Err(error) = marked {
                    tracing::warn!(agent = %process.agent, code = error.log_code(), "could not mark a worker working");
                }
            }
        }
    }
}

async fn account_binding(
    launcher: &Launcher,
    name: &AccountName,
) -> Result<Option<(AccountStamp, accounts::Binding)>, FoldError> {
    let Some(dir) = launcher.accounts.clone() else {
        return Ok(None);
    };
    let name = name.clone();
    tokio::task::spawn_blocking(move || accounts::binding(&dir, &name))
        .await
        .map_err(|_| FoldError::new(codes::INTERNAL_ERROR, "the read of the account stopped"))?
}

/// The fingerprint a resumed worker's first turn records, with the role whose update note starts that turn.
struct Update {
    /// The reload note that starts the turn.
    note: String,
    fingerprint: String,
    /// The tool schema hashes of `fingerprint`, recorded with it so a later update can name the tools that changed.
    tools: Vec<(String, String)>,
}

/// Whether a session of `role` under an older fold hands off into a fresh session instead of taking the update note: a lead's long session keeps the habits of the older text whatever a note says. The supervised main keeps its session, as the interactive main agent does.
pub(super) fn hands_off_on_update(role: Role) -> bool {
    matches!(role, Role::AreaLead | Role::ReviewLead)
}

/// A reviewer's settings with the denied commands of each area of its bound proposals' tasks, in area-name order: the rules of the area whose work it reviews hold for it too.
async fn reviewer_denies(
    pool: &fold_store::SqlitePool,
    worker_process_id: i64,
    mut settings: RoleSettings,
) -> Result<RoleSettings, StoreError> {
    for name in agents::areas_of_bound_proposals(pool, worker_process_id).await? {
        if let Some(area) = agents::find_area(pool, &name).await? {
            settings = settings.with_area_denies(&area.profile);
        }
    }
    Ok(settings)
}

/// The model of a task worker's tasks: that of the lowest task number that sets one. Another role takes no task model.
pub(super) async fn task_model(
    pool: &fold_store::SqlitePool,
    row: &WorkerProcessRow,
) -> Result<Option<String>, StoreError> {
    if row.role != Role::TaskWorker {
        return Ok(None);
    }
    let mut conn = pool.acquire().await.map_err(StoreError::from)?;
    let mut models = Vec::new();
    for task in &row.tasks {
        if let Some(found) = fold_store::tasks::fetch(&mut conn, *task).await? {
            models.push((*task, found.model));
        }
    }
    Ok(
        model_of_tasks(models.iter().map(|(task, model)| (*task, model.as_deref())))
            .map(str::to_owned),
    )
}

/// Whether a worker of `role` starts in its own start folder instead of the project folder. Every role but the main agent changes files only in a workspace, so none of its commands needs the project folder as its working directory.
pub(in crate::services::agents::workers) fn starts_apart(role: Role) -> bool {
    role != Role::Main
}

/// Releases every claim of a worker that failed before its first turn, which its lead gave it at its start, and closes its open batches inside the caller's write, so the lead can give the work to another worker at once.
async fn give_back_claims(
    tx: &mut fold_store::WriteTx,
    buffer: &mut EventBuffer,
    row: &WorkerProcessRow,
    now: fold_core::Timestamp,
) -> Result<(), AgentError> {
    let by = EventActor::fold();
    let reason = ReleaseReason::WorkerFailed;
    crate::services::reviews::close_batches_of(tx, buffer, &by, &row.agent, now).await?;
    let mut tasks = Vec::new();
    for held in claims::unreleased_of_agent(tx.conn(), row.agent_id).await? {
        let event = match held.target {
            ClaimTarget::Task(task) => {
                claims::release(tx, task, held.worker_id, reason, now).await?;
                tasks.push(task);
                NewEvent::new(types::CLAIM_RELEASED, by.clone())?
                    .task(task)
                    .data(json!({
                        "kind": "implementation",
                        "worker": held.worker.as_str(),
                        "reason": reason.as_str(),
                    }))?
            }
            ClaimTarget::Review { proposal, task } => {
                fold_store::reviews::release_review_claim(tx, proposal, reason.as_str(), now)
                    .await?;
                NewEvent::new(types::CLAIM_RELEASED, by.clone())?
                    .task(task)
                    .proposal(proposal)
                    .data(json!({
                        "kind": "review",
                        "proposal": proposal.to_string(),
                        "worker": held.worker.as_str(),
                        "reason": reason.as_str(),
                    }))?
            }
        };
        buffer.append(tx, &event, now).await?;
    }
    buffer.extend(
        crate::services::tasks::recompute(tx, &tasks, now)
            .await?
            .events,
    );
    Ok(())
}
