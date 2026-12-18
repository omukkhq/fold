use std::collections::HashSet;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use fold_core::layout::{AGENT_ENV, AGENT_TAGS_ENV};
use fold_core::{FoldError, codes};
use fold_daemon::mcp::error::tool_error;
use fold_daemon::mcp::messages::{ACKNOWLEDGE_MESSAGE, GET_INBOX, SEND_MESSAGE};
use fold_daemon::mcp::reviews::{GET_PROPOSAL, GET_PROPOSAL_DIFF, SUBMIT_REVIEW};
use fold_daemon::services::agents::omp::frames::FRAME;
use rmcp::model::{CallToolRequestParams, CallToolResult, JsonObject, Tool};
use rmcp::service::RunningService;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use tokio::process::{Child, Command};
use tokio::time::timeout;

use crate::mcp::{MESSAGING_SOCKET_ENV, MESSAGING_TOKEN_ENV};

#[derive(Debug, thiserror::Error)]
#[error("the private fold reviewer connection could not verify the assignment")]
pub(super) struct Error;

const LIMIT: Duration = Duration::from_secs(30);
/// omp refuses an input frame of `FRAME` bytes or more; this leaves room for the host result envelope.
const DELIVERABLE: usize = FRAME - 1024;

pub(super) struct Tools {
    client: RunningService<RoleClient, ()>,
    _child: Child,
    tools: Vec<Tool>,
    assignment: Assignment,
}

impl Tools {
    pub(super) async fn connect(
        agent: &str,
        session: &str,
        proposal: &str,
        version: u32,
    ) -> Result<Self, Error> {
        // Only this descendant of the supervised worker gets the MCP pipes. Never run a project-supplied server command or reuse an interactive session's inbox.
        let mut child = Command::new(std::env::current_exe().map_err(|_| Error)?)
            .arg("mcp")
            .env(AGENT_ENV, agent)
            .env_remove(AGENT_TAGS_ENV)
            .env_remove(MESSAGING_SOCKET_ENV)
            .env_remove(MESSAGING_TOKEN_ENV)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| Error)?;
        let pipes = (
            child.stdout.take().ok_or(Error)?,
            child.stdin.take().ok_or(Error)?,
        );
        timeout(LIMIT, async {
            let client = ().serve(pipes).await.map_err(|_| Error)?;
            let tools = project(client.list_all_tools().await.map_err(|_| Error)?)?;
            let mut host = Self {
                client,
                _child: child,
                tools,
                assignment: Assignment::new(agent, session, proposal, version),
            };
            host.recheck(version).await?;
            Ok(host)
        })
        .await
        .map_err(|_| Error)?
    }

    pub(super) fn definitions(&self) -> Vec<Value> {
        self.tools
            .iter()
            .map(|tool| {
                json!({
                    "name":tool.name, "label":tool.name, "loadMode":"essential",
                    "description":tool.description, "parameters":tool.input_schema.as_ref(),
                })
            })
            .collect()
    }

    /// Only supervisor input can advance the pin. This private registration read does not count as an inspection by the reviewer.
    pub(super) async fn recheck(&mut self, version: u32) -> Result<(), Error> {
        let assignment = &mut self.assignment;
        if version < assignment.version {
            return Err(Error);
        }
        let args = JsonObject::from_iter([
            ("id".into(), json!(assignment.proposal)),
            ("version".into(), json!(version)),
            ("reviewer_session".into(), json!(assignment.session)),
        ]);
        let result = invoke(&self.client, GET_PROPOSAL, args).await?;
        assignment.pin(&bound_body(&result)?, version)
    }

    pub(super) fn completed(&self) -> bool {
        self.assignment.submitted || self.assignment.awaiting_answer
    }

    pub(super) async fn call(&mut self, name: &str, args: Value) -> Result<Value, Error> {
        let Some(tool) = self.tools.iter().find(|t| t.name == name) else {
            return Ok(refuse("use only the tools of the assigned review"));
        };
        let args = match self.assignment.arguments(tool, args) {
            Ok(args) => args,
            Err(hint) => return Ok(refuse(hint)),
        };
        let echo = args.get("path").or_else(|| args.get("verdict")).cloned();
        let result = invoke(&self.client, name, args).await?;
        self.assignment.deliver(name, echo.as_ref(), result)
    }
}

async fn invoke(
    client: &RunningService<RoleClient, ()>,
    name: &str,
    args: JsonObject,
) -> Result<CallToolResult, Error> {
    let request = CallToolRequestParams::new(name.to_owned()).with_arguments(args);
    timeout(LIMIT, client.call_tool(request))
        .await
        .map_err(|_| Error)?
        .map_err(|_| Error)
}

fn bound_body(result: &CallToolResult) -> Result<Value, Error> {
    let text = result
        .content
        .first()
        .and_then(|block| block.as_text())
        .ok_or(Error)?;
    let body: Value = serde_json::from_str(&text.text).map_err(|_| Error)?;
    if result.is_error == Some(true) || body["reviewer_bound"] != true {
        return Err(Error);
    }
    Ok(body)
}

fn reply(result: CallToolResult) -> Value {
    // fold sends its footer in a separate block, including on tool errors.
    json!({"content":result.content, "isError":result.is_error.unwrap_or(false)})
}

fn deliverable(result: &CallToolResult) -> bool {
    serde_json::to_vec(&result.content).is_ok_and(|bytes| bytes.len() < DELIVERABLE)
}

fn refuse(hint: &'static str) -> Value {
    reply(tool_error(
        &FoldError::new(codes::INVALID_REQUEST, "not an assigned review call").with_hint(hint),
    ))
}

fn review_tool(name: &str) -> bool {
    matches!(name, GET_PROPOSAL | GET_PROPOSAL_DIFF | SUBMIT_REVIEW)
}

/// Restrict the daemon's actual schemas. In particular, never send a write to an older daemon that could silently ignore the binding argument.
fn project(mut listed: Vec<Tool>) -> Result<Vec<Tool>, Error> {
    let names = [
        GET_PROPOSAL,
        GET_PROPOSAL_DIFF,
        SUBMIT_REVIEW,
        GET_INBOX,
        ACKNOWLEDGE_MESSAGE,
        SEND_MESSAGE,
    ];
    let mut tools = Vec::with_capacity(names.len());
    for name in names {
        let index = listed.iter().position(|t| t.name == name).ok_or(Error)?;
        let mut tool = listed.swap_remove(index);
        let schema = Arc::make_mut(&mut tool.input_schema);
        let props = schema
            .get_mut("properties")
            .and_then(Value::as_object_mut)
            .ok_or(Error)?;
        let target = if review_tool(name) { "id" } else { "proposal" };
        if ![target, "version", "reviewer_session"]
            .iter()
            .all(|key| props.contains_key(*key))
        {
            return Err(Error);
        }
        let fields: &[&str] = match name {
            GET_PROPOSAL => {
                tool.description = Some("Read the full assigned proposal, task, intent, evidence, checks and changed files before reviewing.".into());
                &["id", "version"]
            }
            GET_PROPOSAL_DIFF => {
                tool.description = Some("Read one changed file's complete diff against the base. Read each path from get_proposal.".into());
                &["id", "version", "path"]
            }
            SUBMIT_REVIEW => {
                tool.description = Some("Submit your decision for the inspected version after reading the proposal and every changed file. Include findings and check results.".into());
                &["id", "version", "verdict", "body", "comments"]
            }
            GET_INBOX => &[],
            ACKNOWLEDGE_MESSAGE => &["ids"],
            SEND_MESSAGE => &[
                "to",
                "body",
                "reply_to",
                "choices",
                "questions",
                "asks_human",
                "no_reply",
            ],
            _ => return Err(Error),
        };
        props.retain(|key, _| fields.contains(&key.as_str()));
        if props.len() != fields.len() {
            return Err(Error);
        }
        if review_tool(name) {
            props.insert("version".into(), json!({"type":"integer", "minimum":1, "description":"Exact assigned version number, e.g. 2 for v2."}));
            if name == SUBMIT_REVIEW {
                props.insert(
                    "verdict".into(),
                    json!({"type":"string", "enum":["approve", "request_changes"]}),
                );
            }
            if name == GET_PROPOSAL_DIFF {
                props.insert(
                    "path".into(),
                    json!({"type":"string", "description":"One changed path from get_proposal."}),
                );
                schema.insert("required".into(), json!(["id", "version", "path"]));
            } else if name == GET_PROPOSAL {
                schema.insert("required".into(), json!(["id", "version"]));
            }
        }
        schema.insert("additionalProperties".into(), Value::Bool(false));
        tools.push(tool);
    }
    Ok(tools)
}

struct Assignment {
    agent: String,
    session: String,
    proposal: String,
    version: u32,
    unread: Option<HashSet<String>>,
    submitted: bool,
    awaiting_answer: bool,
}

impl Assignment {
    fn new(agent: &str, session: &str, proposal: &str, version: u32) -> Self {
        Self {
            agent: agent.into(),
            session: session.into(),
            proposal: proposal.into(),
            version,
            unread: None,
            submitted: false,
            awaiting_answer: false,
        }
    }

    fn pin(&mut self, body: &Value, version: u32) -> Result<(), Error> {
        self.verify(body, version)?;
        if self.submitted && self.version == version {
            return Err(Error);
        }
        // An interrupted turn may have received a diff from fold but never delivered it to the model.
        self.version = version;
        self.unread = None;
        self.submitted = false;
        self.awaiting_answer = false;
        Ok(())
    }

    fn verify(&self, body: &Value, version: u32) -> Result<(), Error> {
        if body["id"] != self.proposal
            || body["version"] != format!("v{version}")
            || body["current_version"] != body["version"]
            || body["state"] != "open"
            || body["turn"] != "with_reviewer"
            || body["checks_failed"] != false
            || body["claim"]["holder"] != self.agent
            || body["claim"]["stale"] != false
        {
            return Err(Error);
        }
        Ok(())
    }

    fn arguments(&self, tool: &Tool, args: Value) -> Result<JsonObject, &'static str> {
        let Value::Object(mut args) = args else {
            return Err("pass an object with the tool's arguments");
        };
        if self.submitted {
            return Err("stop after submitting a decision and wait for a new assignment");
        }
        let name = tool.name.as_ref();
        if args
            .keys()
            .any(|key| tool.input_schema["properties"].get(key).is_none())
        {
            return Err("use only the arguments in the tool's schema");
        }
        if review_tool(name) {
            if args.get("id").and_then(Value::as_str) != Some(self.proposal.as_str())
                || args.get("version").and_then(Value::as_u64) != Some(u64::from(self.version))
            {
                return Err("pass the assigned proposal id and exact integer version");
            }
            match name {
                GET_PROPOSAL => {
                    args.insert("detail".into(), json!("full"));
                }
                GET_PROPOSAL_DIFF
                    if self.unread.is_none() || !args.get("path").is_some_and(Value::is_string) =>
                {
                    return Err("call get_proposal first and pass one changed path");
                }
                SUBMIT_REVIEW => {
                    if self.awaiting_answer {
                        return Err(
                            "wait for a reply to your question before submitting a decision",
                        );
                    }
                    if !self.unread.as_ref().is_some_and(HashSet::is_empty) {
                        return Err(
                            "read get_proposal and get_proposal_diff for every changed path; if a diff is binary or too large, send_message to the review lead instead",
                        );
                    }
                    if !matches!(
                        args.get("verdict").and_then(Value::as_str),
                        Some("approve" | "request_changes")
                    ) {
                        return Err("give your own verdict: approve or request_changes");
                    }
                }
                _ => {}
            }
        } else {
            args.insert("proposal".into(), json!(self.proposal));
            args.insert("version".into(), json!(self.version));
        }
        args.insert("reviewer_session".into(), json!(self.session));
        Ok(args)
    }

    /// A read the model never receives must not count as an inspection. A write has already happened and is recorded.
    fn deliver(
        &mut self,
        name: &str,
        echo: Option<&Value>,
        result: CallToolResult,
    ) -> Result<Value, Error> {
        if matches!(name, GET_PROPOSAL | GET_PROPOSAL_DIFF | GET_INBOX) && !deliverable(&result) {
            let mut refusal = tool_error(
                &FoldError::new(
                    codes::INVALID_REQUEST,
                    "this result is too large for the reviewer to receive",
                )
                .with_hint(
                    "send_message to the review lead that the proposal needs another reviewer",
                ),
            );
            // Keep fold's footer, which follows the body in its own blocks.
            refusal.content.extend(result.content.into_iter().skip(1));
            if !deliverable(&refusal) {
                refusal.content.truncate(1);
            }
            return Ok(reply(refusal));
        }
        if result.is_error != Some(true) {
            self.record(name, echo, &bound_body(&result)?)?;
        }
        Ok(reply(result))
    }

    fn record(&mut self, name: &str, echo: Option<&Value>, body: &Value) -> Result<(), Error> {
        match name {
            GET_PROPOSAL => {
                self.verify(body, self.version)?;
                if self.unread.is_none() {
                    let files = body["files"]
                        .as_array()
                        .filter(|files| !files.is_empty())
                        .ok_or(Error)?;
                    self.unread = Some(
                        files
                            .iter()
                            .map(|file| file["path"].as_str().map(str::to_owned).ok_or(Error))
                            .collect::<Result<_, _>>()?,
                    );
                }
            }
            GET_PROPOSAL_DIFF => {
                if body["version"] != format!("v{}", self.version)
                    || body.get("path") != echo
                    || body.get("since") != Some(&Value::Null)
                {
                    return Err(Error);
                }
                if body["binary"] == false && body["too_large"] != true && body["hunks"].is_array()
                {
                    self.unread
                        .as_mut()
                        .ok_or(Error)?
                        .remove(body["path"].as_str().ok_or(Error)?);
                }
            }
            SUBMIT_REVIEW => {
                if body["id"] != self.proposal
                    || body["version"] != format!("v{}", self.version)
                    || body.get("verdict") != echo
                {
                    return Err(Error);
                }
                self.submitted = true;
            }
            SEND_MESSAGE => {
                // A note to another agent is not a question waiting for a human. Only fold knows the resolved recipients.
                self.awaiting_answer |= body["awaiting_answer"] == true;
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use rmcp::model::ContentBlock;

    use super::*;

    fn listed() -> Vec<Tool> {
        let mut tools = fold_daemon::mcp::reviews::tools();
        tools.extend(fold_daemon::mcp::messages::tools());
        tools
    }

    fn proposal(version: &str) -> Value {
        json!({"id":"P-3", "version":version, "current_version":version, "state":"open", "turn":"with_reviewer", "checks_failed":false,
            "claim":{"holder":"review", "stale":false}, "files":[{"path":"one"},{"path":"two"}]})
    }

    #[test]
    fn an_ordinary_daemon_or_read_is_not_authority_to_write() {
        let mut tools = listed();
        let submit = tools
            .iter_mut()
            .find(|tool| tool.name == SUBMIT_REVIEW)
            .unwrap();
        Arc::make_mut(&mut submit.input_schema)
            .get_mut("properties")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("reviewer_session");
        assert!(project(tools).is_err());
        let ordinary =
            CallToolResult::success(vec![ContentBlock::text(proposal("v1").to_string())]);
        assert!(bound_body(&ordinary).is_err());
        for (field, value) in [
            ("/claim/holder", json!("other")),
            ("/claim/stale", json!(true)),
            ("/current_version", json!("v2")),
            ("/turn", json!("with_author")),
            ("/id", json!("P-4")),
        ] {
            let mut body = proposal("v1");
            *body.pointer_mut(field).unwrap() = value;
            assert!(
                Assignment::new("review", "private", "P-3", 1)
                    .pin(&body, 1)
                    .is_err()
            );
        }
    }

    #[test]
    fn model_arguments_cannot_select_another_assignment_or_inject_an_identity() {
        let tools = project(listed()).unwrap();
        let assignment = Assignment::new("review", "private", "P-3", 1);
        assert!(!tools.iter().any(|tool| tool.name == "integrate_proposal"));
        for tool in &tools {
            assert!(
                !tool.input_schema["properties"]
                    .as_object()
                    .unwrap()
                    .contains_key("reviewer_session")
            );
            assert!(
                assignment
                    .arguments(tool, json!({"reviewer_session":"other"}))
                    .is_err()
            );
            if review_tool(&tool.name) {
                assert!(
                    assignment
                        .arguments(tool, json!({"id":"P-4","version":1}))
                        .is_err()
                );
                assert!(
                    assignment
                        .arguments(tool, json!({"id":"P-3","version":2}))
                        .is_err()
                );
            } else {
                let args = assignment.arguments(tool, json!({})).unwrap();
                assert_eq!(args["reviewer_session"], "private");
                assert_eq!(args["proposal"], "P-3");
                assert_eq!(args["version"], 1);
                assert!(
                    assignment
                        .arguments(tool, json!({"proposal":"P-4"}))
                        .is_err()
                );
            }
        }
    }

    #[test]
    fn a_decision_needs_the_reviewers_own_complete_read_of_that_version() {
        let mut a = Assignment::new("review", "private", "P-3", 1);
        let tools = project(listed()).unwrap();
        let submit = tools
            .iter()
            .find(|tool| tool.name == SUBMIT_REVIEW)
            .unwrap();
        let decision = |a: &Assignment, verdict: &str| {
            a.arguments(
                submit,
                json!({"id":"P-3", "version":a.version, "verdict":verdict, "body":"findings"}),
            )
        };
        a.pin(&proposal("v1"), 1).unwrap();
        assert!(decision(&a, "approve").is_err());
        a.record(GET_PROPOSAL, None, &proposal("v1")).unwrap();
        let mut diff =
            json!({"version":"v1", "path":"one", "since":null, "binary":false, "hunks":[]});
        let inspect = |a: &mut Assignment, body: &Value| {
            a.record(GET_PROPOSAL_DIFF, Some(&body["path"]), body)
        };
        inspect(&mut a, &diff).unwrap();
        inspect(&mut a, &diff).unwrap();
        assert!(decision(&a, "request_changes").is_err());
        diff["path"] = json!("two");
        for key in ["binary", "too_large"] {
            diff[key] = json!(true);
            inspect(&mut a, &diff).unwrap();
            assert!(decision(&a, "approve").is_err());
            diff[key] = json!(false);
        }
        diff["since"] = json!("v0");
        assert!(inspect(&mut a, &diff).is_err());
        diff["since"] = Value::Null;
        inspect(&mut a, &diff).unwrap();
        assert!(decision(&a, "reject").is_err());
        let args = decision(&a, "request_changes").unwrap();
        assert_eq!(args["verdict"], "request_changes");
        assert_eq!(args["body"], "findings");
        a.record(
            SUBMIT_REVIEW,
            args.get("verdict"),
            &json!({"id":"P-3", "version":"v1", "verdict":"request_changes"}),
        )
        .unwrap();
        assert!(decision(&a, "approve").is_err());
        a.pin(&proposal("v2"), 2).unwrap();
        assert!(decision(&a, "approve").is_err());
        a.record(GET_PROPOSAL, None, &proposal("v2")).unwrap();
        assert!(inspect(&mut a, &diff).is_err());
        diff["version"] = json!("v2");
        for path in ["one", "two"] {
            diff["path"] = json!(path);
            inspect(&mut a, &diff).unwrap();
        }
        let mut approval = decision(&a, "approve").unwrap();
        assert_eq!(approval["version"], 2);
        approval.remove("reviewer_session");
        approval.insert("version".into(), json!(1));
        assert!(a.arguments(submit, Value::Object(approval)).is_err());
    }

    #[test]
    fn only_a_confirmed_human_question_puts_the_current_turn_on_hold() {
        let mut a = Assignment::new("review", "private", "P-3", 1);
        let tools = project(listed()).unwrap();
        let submit = tools
            .iter()
            .find(|tool| tool.name == SUBMIT_REVIEW)
            .unwrap();
        let approval = || json!({"id":"P-3","version":1,"verdict":"approve","body":"review"});
        a.unread = Some(HashSet::new());
        a.record(SEND_MESSAGE, None, &json!({"awaiting_answer":false}))
            .unwrap();
        assert!(!a.awaiting_answer);
        assert!(a.arguments(submit, approval()).is_ok());
        a.record(SEND_MESSAGE, None, &json!({"awaiting_answer":true}))
            .unwrap();
        assert!(a.awaiting_answer);
        assert!(a.arguments(submit, approval()).is_err());
        a.pin(&proposal("v1"), 1).unwrap();
        assert!(!a.awaiting_answer);
        assert!(a.arguments(submit, approval()).is_err());
    }

    #[test]
    fn an_undeliverable_read_is_refused_and_never_counts_as_inspected() {
        let mut a = Assignment::new("review", "private", "P-3", 1);
        let mut detail = proposal("v1");
        detail["reviewer_bound"] = json!(true);
        let text =
            |body: &Value| CallToolResult::success(vec![ContentBlock::text(body.to_string())]);
        a.deliver(GET_PROPOSAL, None, text(&detail)).unwrap();
        let path = json!("one");
        let mut diff = json!({"version":"v1", "path":"one", "since":null, "binary":false, "hunks":[], "reviewer_bound":true});
        diff["hunks"] = json!(["x".repeat(FRAME)]);
        let mut large = text(&diff);
        large.content.push(ContentBlock::text("fold: 1 unread"));
        let refused = a.deliver(GET_PROPOSAL_DIFF, Some(&path), large).unwrap();
        assert_eq!(refused["isError"], true);
        assert_eq!(refused["content"][1]["text"], "fold: 1 unread");
        assert!(serde_json::to_vec(&refused).unwrap().len() < DELIVERABLE);
        assert!(a.unread.as_ref().unwrap().contains("one"));
        diff["hunks"] = json!([]);
        let delivered = a
            .deliver(GET_PROPOSAL_DIFF, Some(&path), text(&diff))
            .unwrap();
        assert_eq!(delivered["isError"], false);
        assert!(!a.unread.as_ref().unwrap().contains("one"));
    }

    #[test]
    fn the_host_keeps_the_daemons_tool_error_and_footer() {
        let mut body = proposal("v1");
        body["reviewer_bound"] = json!(true);
        let success = CallToolResult::success(vec![
            ContentBlock::text(body.to_string()),
            ContentBlock::text("fold: 1 unread"),
        ]);
        assert_eq!(bound_body(&success).unwrap(), body);
        let result = reply(success);
        assert_eq!(result["isError"], false);
        assert_eq!(result["content"][1]["text"], "fold: 1 unread");
        let mut error = tool_error(&FoldError::new(codes::STALE_VERSION, "obsolete"));
        error.content.push(ContentBlock::text("fold: 2 unread"));
        let result = reply(error);
        assert_eq!(result["isError"], true);
        let body: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["error"]["code"], "stale_version");
        assert_eq!(result["content"][1]["text"], "fold: 2 unread");
    }
}
