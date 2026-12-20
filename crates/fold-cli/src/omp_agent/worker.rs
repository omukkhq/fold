use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use fold_cli::claude_files::{ON_DEMAND_FILES, ON_DEMAND_TEXTS, role_skill};
use fold_core::layout::START_DIR_ENV;
use fold_core::roles::Role;
use fold_core::{AgentName, FoldError, ProjectPaths, codes};
use fold_daemon::mcp::agents::{GET_ACTIVITY, START_WORKER};
use fold_daemon::mcp::error::tool_error;
use fold_daemon::mcp::events::WAIT_FOR_EVENTS;
use fold_daemon::mcp::identity::REGISTER_AGENT;
use fold_daemon::mcp::loading::{Seat, always_loaded};
use fold_daemon::mcp::messages::SEND_MESSAGE;
use fold_daemon::mcp::reviews::{CREATE_PROPOSAL, SUBMIT_MAIN_CHANGE, UPDATE_PROPOSAL};
use fold_daemon::mcp::tasks::CREATE_TASK_PLAN;
use fold_daemon::mcp::workspaces::{CHANGE_SHARED_FILE, GET_WORKSPACE, OPEN_MAIN_WORKSPACE};
use rmcp::model::{CallToolResult, JsonObject, Tool};
use serde_json::{Value, json};

use super::fold_tools::{self, Connection, Error, SETUP_CALL_LIMIT, deliverable, reply};
use super::{files, prompt, shell};

/// The longest a fold tool call of a task worker or a lead may take: long enough for the slowest command, such as a workspace that waits for its setup or the record of a large workspace.
const CALL_LIMIT: Duration = SETUP_CALL_LIMIT;
/// The longest `wait_for_events` call: its longest wait, 1500 seconds, and a minute more. A lead spends most of its turns in this wait, which runs the whole 1500 seconds under the one-hour prompt cache that a lead's role has by default.
const WAIT_LIMIT: Duration = Duration::from_secs(1500 + 60);

/// The tools of the seat of a task worker, a lead or the supervised main: the daemon's fold tools that its role uses, the file tools and the shell, all bound to the worker's own workspaces, which the daemon gives again for each call. A lead writes no code, so it gets no file tool that writes; it holds no workspace in its usual work, so it reads the project folder and its skill copies, and its shell runs in its start folder. The supervised main works in the project folder without a start folder, as a Claude Code supervised main does, and its file tools write only in its main workspace, the one `submit_main_change` brings onto main.
pub(super) struct Tools {
    role: Role,
    fold: Connection,
    tools: Vec<Tool>,
    files: files::Files,
    shell: shell::Shell,
    agent: String,
    root: PathBuf,
    /// The socket of the daemon that supervises the worker.
    socket: PathBuf,
    /// The absolute path of each workspace seen so far, by its id; a workspace keeps its folder for its life.
    paths: HashMap<String, PathBuf>,
    /// The supervised main's main workspace as `open_main_workspace` last gave it: its id and absolute path. `get_activity` lists only task workspaces, so the main workspace counts once that call gave it and while fold still shows it live.
    main_workspace: Option<(String, PathBuf)>,
}

/// What the seat of a task worker or a lead needs from the adapter's arguments.
pub(super) struct Launch<'a> {
    pub role: Role,
    pub agent: &'a str,
    pub run_tag: &'a str,
    pub launch_prompt: &'a Path,
    pub deny: &'a [String],
}

impl Tools {
    /// Connects to fold and writes the omp prompt. The project folder is the adapter's working directory, and the start folder comes from the worker's environment, as the daemon set both; the supervised main has none.
    pub(super) async fn connect(launch: Launch<'_>) -> Result<(Self, PathBuf), Error> {
        let root = std::env::current_dir().map_err(|_| Error)?;
        let role = launch.role;
        let start = if role == Role::Main {
            None
        } else {
            Some(
                std::env::var_os(START_DIR_ENV)
                    .map(PathBuf::from)
                    .filter(|start| start.is_absolute())
                    .ok_or(Error)?,
            )
        };
        let agent = AgentName::parse(launch.agent).map_err(|_| Error)?;
        let paths = ProjectPaths::new(&root);
        let tmp = paths.worker_dir(&agent).join("tmp");
        let socket = files::socket().ok_or(Error)?;
        let launch_file = launch.launch_prompt.to_path_buf();
        let at = start.clone();
        let daemon = socket.clone();
        let (files, prompt) = tokio::task::spawn_blocking(move || {
            let text = std::fs::read_to_string(&launch_file).map_err(|_| Error)?;
            let prompt =
                prompt::write(&paths, &agent, &text, role, at.as_deref()).map_err(|_| Error)?;
            let files = files::Files::new(
                paths.root(),
                at.as_deref(),
                agent.as_str(),
                files::daemon(daemon),
            );
            Ok::<_, Error>((files, prompt))
        })
        .await
        .map_err(|_| Error)??;
        let (fold, listed) = Connection::open(launch.agent).await?;
        let (run_tag, deny) = (launch.run_tag.to_owned(), launch.deny.to_vec());
        let shell = match start {
            Some(start) => shell::Shell::new(start, tmp, run_tag, deny),
            None => shell::Shell::main(root.clone(), tmp, run_tag, deny),
        };
        Ok((
            Self {
                role,
                fold,
                tools: offered(role, listed),
                files,
                shell,
                agent: launch.agent.to_owned(),
                root,
                socket,
                paths: HashMap::new(),
                main_workspace: None,
            },
            prompt,
        ))
    }

    pub(super) fn role(&self) -> Role {
        self.role
    }

    pub(super) fn definitions(&self) -> Vec<Value> {
        let mut definitions = fold_tools::definitions(&self.tools);
        definitions.extend(files::definitions().into_iter().filter(|definition| {
            definition["name"]
                .as_str()
                .is_some_and(|name| has_file_tool(self.role, name))
        }));
        definitions.push(shell::definition(self.role == Role::Main));
        definitions
    }

    pub(super) async fn call(&mut self, name: &str, args: Value) -> Result<Value, Error> {
        if has_file_tool(self.role, name) || name == shell::BASH {
            let own = match self.own().await {
                Ok(own) => own,
                Err(refusal) => return Ok(refusal),
            };
            if name == shell::BASH {
                // `own` read the worker's activity, which renewed its claims as the command starts; the same read renews them while it runs.
                let this = &*self;
                let activity = JsonObject::from_iter([("agent".into(), json!(this.agent))]);
                let renew = async || {
                    let _ = this.fold.invoke(GET_ACTIVITY, activity.clone()).await;
                };
                let period = shell::project_renewal_period(&this.root).await;
                return Ok(shell::renewing(period, this.shell.call(args, own), renew).await);
            }
            return Ok(self.files.call(name, args, own).await);
        }
        if !self.tools.iter().any(|tool| tool.name == name) {
            return Ok(refuse(
                "not a tool of your role",
                "use only the tools in your tool list",
            ));
        }
        let Value::Object(args) = args else {
            return Ok(refuse(
                "the arguments are not an object",
                "pass an object with the tool's arguments",
            ));
        };
        let limit = if name == WAIT_FOR_EVENTS {
            WAIT_LIMIT
        } else {
            CALL_LIMIT
        };
        let result = self.fold.invoke_within(name, args, limit).await?;
        if self.role == Role::Main && name == OPEN_MAIN_WORKSPACE {
            self.main_workspace = body(&result).and_then(|view| {
                let path = workspace_dir(&self.root, view["path"].as_str()?)?;
                Some((view["workspace"].as_str()?.to_owned(), path))
            });
        }
        Ok(deliver(result))
    }

    /// The reason to keep the worker's settled turn going once, and the body that marks the messages it carries delivered: the unread messages that the stop check of Claude Code's Stop hook finds, `None` when there are none or the daemon does not answer.
    pub(super) async fn unread(&self) -> Option<(String, Option<Value>)> {
        let root = self.root.to_str()?;
        let answer = files::post(
            self.socket.clone(),
            crate::hook::STOP_ROUTE,
            json!({"cwd": root, "agent": self.agent}),
        )
        .await
        .ok()?;
        crate::hook::unread_reason(&answer, root, &self.agent)
            .ok()
            .flatten()
    }

    /// Marks the messages of a reason that reached omp delivered, as the Stop hook does once Claude Code has its reason.
    pub(super) async fn delivered(&self, body: Value) {
        let _ = files::post(self.socket.clone(), crate::hook::STOP_DELIVERED_ROUTE, body).await;
    }

    /// The absolute paths of the worker's own live workspaces now, from `get_activity`, with each new workspace's folder from `get_workspace`, which gives it relative to the project folder; for the supervised main only its main workspace (see [`Tools::main_workspace`]). The read renews the worker's claims, the supervised main's too. A refusal for the model when fold cannot tell.
    async fn own(&mut self) -> Result<Vec<PathBuf>, Value> {
        let role = self.role;
        let unknown = || {
            refuse(
                "fold could not list your workspaces",
                if role == Role::Main {
                    "call the tool again; if it fails again, tell the humans with send_message"
                } else {
                    "call the tool again; if it fails again, send_message to your lead"
                },
            )
        };
        let args = JsonObject::from_iter([("agent".into(), json!(self.agent))]);
        let activity = self
            .fold
            .invoke(GET_ACTIVITY, args)
            .await
            .ok()
            .and_then(|result| body(&result))
            .ok_or_else(unknown)?;
        let ids: Vec<String> = activity["workers"]
            .as_array()
            .ok_or_else(unknown)?
            .iter()
            .filter(|worker| worker["worker"] == self.agent.as_str())
            .flat_map(|worker| worker["workspaces"].as_array().cloned().unwrap_or_default())
            .filter_map(|workspace| workspace["ws"].as_str().map(str::to_owned))
            .collect();
        if role == Role::Main {
            return self
                .main_workspace()
                .await
                .map(|found| found.into_iter().collect())
                .ok_or_else(unknown);
        }
        let mut own = Vec::with_capacity(ids.len());
        for id in ids {
            if !self.paths.contains_key(&id) {
                let args = JsonObject::from_iter([("ws".into(), json!(id))]);
                let path = self
                    .fold
                    .invoke(GET_WORKSPACE, args)
                    .await
                    .ok()
                    .and_then(|result| body(&result))
                    .and_then(|view| workspace_dir(&self.root, view["path"].as_str()?))
                    .ok_or_else(unknown)?;
                self.paths.insert(id.clone(), path);
            }
            own.extend(self.paths.get(&id).cloned());
        }
        Ok(own)
    }

    /// The supervised main's live main workspace: the one `open_main_workspace` last gave, while `get_workspace` still shows it open, as active or as missing while its folder is gone, and as the main workspace of this agent's worker; `Some(None)` once it closed, or before that call gave one. `None` when fold cannot tell.
    async fn main_workspace(&mut self) -> Option<Option<PathBuf>> {
        let Some((id, path)) = self.main_workspace.clone() else {
            return Some(None);
        };
        let args = JsonObject::from_iter([("ws".into(), json!(id))]);
        let result = self.fold.invoke(GET_WORKSPACE, args).await.ok()?;
        let live = body(&result).is_some_and(|view| {
            matches!(view["state"].as_str(), Some("active" | "missing"))
                && view["task"].is_null()
                && view["worker"] == self.agent.as_str()
        });
        if !live {
            self.main_workspace = None;
        }
        Some(live.then_some(path))
    }
}

/// Whether a worker of `role` has the file tool `name`. Only a task worker writes code, and the supervised main its direct changes; a lead plans and starts the workers who write it, or who review it, so it only reads and searches.
fn has_file_tool(role: Role, name: &str) -> bool {
    files::offers(name)
        && (matches!(role, Role::TaskWorker | Role::Main)
            || !matches!(name, files::WRITE_FILE | files::EDIT_FILE))
}

/// Whether the call of `name` with `args` is one of the consequential acts of a worker of `role`, so its login is checked before the call too: a task worker's proposal, a plan of an area lead or the main agent, a worker start, the main agent's direct change and change of a shared file, and a question to the humans. A plain message is not.
pub(super) fn writes(role: Role, name: &str, args: &Value) -> bool {
    match name {
        CREATE_PROPOSAL | UPDATE_PROPOSAL => role == Role::TaskWorker,
        CREATE_TASK_PLAN => matches!(role, Role::AreaLead | Role::Main),
        START_WORKER => matches!(role, Role::AreaLead | Role::ReviewLead | Role::Main),
        SUBMIT_MAIN_CHANGE | CHANGE_SHARED_FILE => role == Role::Main,
        SEND_MESSAGE => args["asks_human"] == true,
        _ => false,
    }
}

/// The fold tools a worker of `role` gets: those its role loads at every start and those named in a text it reads (see [`readable`]), never `register_agent`, since fold names the worker. A Claude Code session finds any other tool with its tool search, which omp has none of. The daemon's own schemas, descriptions and results stay as they are.
fn offered(role: Role, listed: Vec<Tool>) -> Vec<Tool> {
    let texts = readable(role);
    let always = always_loaded(Seat::Role(role));
    listed
        .into_iter()
        .filter(|tool| {
            let name = tool.name.as_ref();
            name != REGISTER_AGENT
                && (always.contains(&name) || texts.iter().any(|text| names(text, name)))
        })
        .collect()
}

/// The texts an omp worker of `role` reads: its role text, its role skill, and each on-demand file of the `fold` skill that one of these or an on-demand file it reads names, which the skill tells it to read when its work comes up. `ERRORS.md` and `REFERENCE.md` are left out: they name nearly every tool of every role.
fn readable(role: Role) -> Vec<&'static str> {
    let mut texts = vec![role.prompt(), role_skill(role)];
    let mut unread: Vec<(&str, &'static str)> = ON_DEMAND_FILES
        .iter()
        .zip(ON_DEMAND_TEXTS)
        .map(|(file, text)| (file.rsplit('/').next().unwrap_or(file), text))
        .collect();
    loop {
        let (named, rest): (Vec<_>, Vec<_>) = unread
            .into_iter()
            .partition(|(file, _)| texts.iter().any(|text| names(text, file)));
        if named.is_empty() {
            return texts;
        }
        texts.extend(named.into_iter().map(|(_, text)| text));
        unread = rest;
    }
}

/// Whether `text` names the tool `name` as a word of its own.
fn names(text: &str, name: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    text.match_indices(name)
        .any(|(at, _)| !text[..at].ends_with(word) && !text[at + name.len()..].starts_with(word))
}

/// The folder of a workspace or a review checkout: the project folder joined with the relative `path` that fold gives for it.
pub(super) fn workspace_dir(root: &Path, path: &str) -> Option<PathBuf> {
    let path = Path::new(path);
    (path.components().next().is_some()
        && path
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_))))
    .then(|| root.join(path))
}

/// The JSON body of a fold result, `None` for an error.
fn body(result: &CallToolResult) -> Option<Value> {
    if result.is_error == Some(true) {
        return None;
    }
    let text = result.content.first()?.as_text()?;
    serde_json::from_str(&text.text).ok()
}

fn refuse(message: &str, hint: &str) -> Value {
    reply(tool_error(
        &FoldError::new(codes::INVALID_REQUEST, message.to_owned()).with_hint(hint.to_owned()),
    ))
}

/// The result as omp takes it, or a refusal when it is too large for one input frame: omp would end the session on it.
fn deliver(result: CallToolResult) -> Value {
    if deliverable(&result) {
        return reply(result);
    }
    let mut refusal = tool_error(
        &FoldError::new(
            codes::INVALID_REQUEST,
            "this result is too large for omp to receive",
        )
        .with_hint("ask for less, such as one file, a short detail or fewer lines"),
    );
    // Keep fold's footer, which follows the body in its own blocks.
    refusal.content.extend(result.content.into_iter().skip(1));
    if !deliverable(&refusal) {
        refusal.content.truncate(1);
    }
    reply(refusal)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn tool(name: &str) -> Tool {
        Tool::new(
            name.to_owned(),
            "a tool",
            Arc::new(serde_json::Map::from_iter([(
                "type".to_owned(),
                json!("object"),
            )])),
        )
    }

    #[test]
    fn a_task_worker_gets_the_tools_its_role_names_and_never_register_agent() {
        let listed = [
            "create_workspace",
            "run_checks",
            "create_proposal",
            "restore_checkpoint",
            "register_agent",
            "pause_project",
            "create_task_plan",
            "define_area",
        ];
        let offered: Vec<String> = offered(
            Role::TaskWorker,
            listed.iter().map(|name| tool(name)).collect(),
        )
        .into_iter()
        .map(|tool| tool.name.into_owned())
        .collect();
        assert_eq!(
            offered,
            [
                "create_workspace",
                "run_checks",
                "create_proposal",
                "restore_checkpoint"
            ]
        );
    }

    #[test]
    fn every_always_loaded_tool_of_the_role_is_offered() {
        for role in [
            Role::TaskWorker,
            Role::AreaLead,
            Role::ReviewLead,
            Role::Main,
        ] {
            let always = always_loaded(Seat::Role(role));
            let offered = offered(role, always.iter().map(|name| tool(name)).collect());
            assert_eq!(offered.len(), always.len(), "{role}");
        }
    }

    #[test]
    fn an_area_lead_gets_the_tools_its_role_names_and_never_register_agent() {
        let listed = [
            "create_task_plan",
            "start_worker",
            "wait_for_events",
            "write_handoff",
            "claim_request",
            "submit_request_draft",
            "complete_task",
            "set_worker_limits",
            "register_agent",
            "integrate_proposal",
            "run_checks",
            "open_main_workspace",
        ];
        let offered: Vec<String> = offered(
            Role::AreaLead,
            listed.iter().map(|name| tool(name)).collect(),
        )
        .into_iter()
        .map(|tool| tool.name.into_owned())
        .collect();
        assert_eq!(
            offered,
            [
                "create_task_plan",
                "start_worker",
                "wait_for_events",
                "write_handoff",
                "claim_request",
                "submit_request_draft",
                "complete_task",
                "set_worker_limits"
            ]
        );
    }

    #[test]
    fn a_call_that_waits_for_a_setup_outlasts_the_setups_own_limit() {
        use fold_core::reviews::checks::CHECK_TIMEOUT;
        // A setup that runs to its limit answers with setup_failure before the adapter gives up on the call.
        const {
            assert!(CALL_LIMIT.as_secs() >= CHECK_TIMEOUT.as_secs() + 2 * 60);
            assert!(SETUP_CALL_LIMIT.as_secs() == CALL_LIMIT.as_secs());
        }
    }

    #[test]
    fn a_lead_reads_and_searches_files_and_writes_none() {
        for name in [files::READ_FILE, files::GLOB, files::GREP] {
            for role in [
                Role::TaskWorker,
                Role::AreaLead,
                Role::ReviewLead,
                Role::Main,
            ] {
                assert!(has_file_tool(role, name), "{role} {name}");
            }
        }
        for name in [files::WRITE_FILE, files::EDIT_FILE] {
            assert!(!has_file_tool(Role::AreaLead, name), "{name}");
            assert!(!has_file_tool(Role::ReviewLead, name), "{name}");
            assert!(has_file_tool(Role::TaskWorker, name), "{name}");
            assert!(has_file_tool(Role::Main, name), "{name}");
        }
        assert!(!has_file_tool(Role::TaskWorker, shell::BASH));
    }

    #[test]
    fn the_supervised_main_gets_the_tools_its_role_names_and_never_register_agent() {
        let listed = [
            "create_task_plan",
            "start_worker",
            "wait_for_events",
            "open_main_workspace",
            "record_changes",
            "compare_revisions",
            "sync_workspace",
            "submit_main_change",
            "change_shared_file",
            "write_handoff",
            "restore_checkpoint",
            "register_agent",
            "create_review_plan",
            "list_review_plans",
        ];
        let offered: Vec<String> =
            offered(Role::Main, listed.iter().map(|name| tool(name)).collect())
                .into_iter()
                .map(|tool| tool.name.into_owned())
                .collect();
        assert_eq!(
            offered,
            [
                "create_task_plan",
                "start_worker",
                "wait_for_events",
                "open_main_workspace",
                "record_changes",
                "compare_revisions",
                "sync_workspace",
                "submit_main_change",
                "change_shared_file",
                "write_handoff",
                "restore_checkpoint"
            ]
        );
    }

    #[test]
    fn a_plan_a_worker_start_a_direct_change_and_a_question_to_the_humans_check_the_mains_login_first()
     {
        let main = |name, args| writes(Role::Main, name, &args);
        assert!(main(CREATE_TASK_PLAN, json!({})));
        assert!(main(START_WORKER, json!({"role": "area_lead"})));
        assert!(main(SUBMIT_MAIN_CHANGE, json!({})));
        assert!(main(CHANGE_SHARED_FILE, json!({})));
        assert!(main(SEND_MESSAGE, json!({"asks_human": true})));
        assert!(!main(SEND_MESSAGE, json!({"to": "web-lead"})));
        assert!(!main(OPEN_MAIN_WORKSPACE, json!({})));
        assert!(!main(CREATE_PROPOSAL, json!({})));
        assert!(!writes(Role::TaskWorker, SUBMIT_MAIN_CHANGE, &json!({})));
        assert!(!writes(Role::AreaLead, CHANGE_SHARED_FILE, &json!({})));
    }

    #[test]
    fn a_proposal_and_a_question_to_the_humans_check_the_login_first() {
        let task_worker = |name, args| writes(Role::TaskWorker, name, &args);
        assert!(task_worker(CREATE_PROPOSAL, json!({})));
        assert!(task_worker(UPDATE_PROPOSAL, json!({})));
        assert!(task_worker(SEND_MESSAGE, json!({"asks_human": true})));
        assert!(!task_worker(SEND_MESSAGE, json!({"to": "lead"})));
        assert!(!task_worker(SEND_MESSAGE, json!({"asks_human": false})));
        assert!(!task_worker("get_task", json!({})));
        assert!(!task_worker(START_WORKER, json!({})));
    }

    #[test]
    fn a_plan_a_worker_start_and_a_question_to_the_humans_check_an_area_leads_login_first() {
        let lead = |name, args| writes(Role::AreaLead, name, &args);
        assert!(lead(CREATE_TASK_PLAN, json!({})));
        assert!(lead(START_WORKER, json!({"role": "task_worker"})));
        assert!(lead(SEND_MESSAGE, json!({"asks_human": true})));
        assert!(!lead(SEND_MESSAGE, json!({"to": "main"})));
        assert!(!lead("wait_for_events", json!({})));
        assert!(!lead(CREATE_PROPOSAL, json!({})));
    }

    #[test]
    fn a_worker_start_and_a_question_to_the_humans_check_the_review_leads_login_first() {
        let lead = |name, args| writes(Role::ReviewLead, name, &args);
        assert!(lead(START_WORKER, json!({"role": "reviewer"})));
        assert!(lead(SEND_MESSAGE, json!({"asks_human": true})));
        assert!(!lead(SEND_MESSAGE, json!({"to": "main"})));
        assert!(!lead(CREATE_TASK_PLAN, json!({})));
        assert!(!lead("list_proposals", json!({})));
    }

    #[test]
    fn the_review_lead_gets_the_tools_its_role_names_and_never_register_agent() {
        let listed = [
            "list_proposals",
            "start_worker",
            "create_review_plan",
            "wait_for_events",
            "write_handoff",
            "takeover_claim",
            "register_agent",
            "create_workspace",
            "create_task_plan",
            "run_checks",
        ];
        let offered: Vec<String> = offered(
            Role::ReviewLead,
            listed.iter().map(|name| tool(name)).collect(),
        )
        .into_iter()
        .map(|tool| tool.name.into_owned())
        .collect();
        assert_eq!(
            offered,
            [
                "list_proposals",
                "start_worker",
                "create_review_plan",
                "wait_for_events",
                "write_handoff",
                "takeover_claim"
            ]
        );
    }

    #[test]
    fn every_tool_named_in_a_file_the_role_reads_is_offered() {
        let listed: Vec<String> = fold_daemon::mcp::tool_schema_hashes().into_keys().collect();
        for role in [
            Role::TaskWorker,
            Role::AreaLead,
            Role::ReviewLead,
            Role::Main,
        ] {
            let offered: Vec<String> =
                offered(role, listed.iter().map(|name| tool(name)).collect())
                    .into_iter()
                    .map(|tool| tool.name.into_owned())
                    .collect();
            assert!(!offered.iter().any(|name| name == REGISTER_AGENT), "{role}");
            let mut read = vec![role.prompt(), role_skill(role)];
            // A file that the role's skill or another file it reads names, by its name or by its path below the project folder.
            while let Some(text) = ON_DEMAND_FILES
                .iter()
                .zip(ON_DEMAND_TEXTS)
                .find(|(file, text)| {
                    let name = file.rsplit('/').next().unwrap();
                    !read.contains(text) && read.iter().any(|seen| seen.contains(name))
                })
                .map(|(_, text)| text)
            {
                read.push(text);
            }
            for text in &read {
                for name in listed
                    .iter()
                    .filter(|name| name.as_str() != REGISTER_AGENT && names(text, name))
                {
                    assert!(offered.contains(name), "{role} {name}");
                }
            }
            assert!(offered.len() < listed.len(), "{role}");
        }
        // A tool named only in an on-demand file the role reads.
        let only = |role: Role, name: &str| {
            assert!(
                !names(role.prompt(), name) && !names(role_skill(role), name),
                "{role} {name}"
            );
            assert!(offered(role, vec![tool(name)]).len() == 1, "{role} {name}");
        };
        only(Role::Main, "restore_checkpoint");
        only(Role::AreaLead, "set_worker_limits");
        only(Role::ReviewLead, "takeover_claim");
        only(Role::TaskWorker, "approve_request_draft");
    }

    #[test]
    fn a_name_counts_only_as_a_word_of_its_own() {
        assert!(names("call `run_checks` now", "run_checks"));
        assert!(names("run_checks(task)", "run_checks"));
        assert!(!names("call list_check_runs", "check_run"));
        assert!(!names("get_check_runs", "get_check_run"));
    }

    #[test]
    fn a_workspace_folder_is_below_the_project_folder() {
        let root = Path::new("/srv/app");
        assert_eq!(
            workspace_dir(root, ".fold/ws/t-1"),
            Some(PathBuf::from("/srv/app/.fold/ws/t-1"))
        );
        for path in ["/etc", "../x", ".fold/ws/../../x", ""] {
            assert_eq!(workspace_dir(root, path), None, "{path}");
        }
    }
}
