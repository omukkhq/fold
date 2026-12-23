use std::process::Stdio;
use std::time::Duration;

use fold_core::layout::{AGENT_ENV, AGENT_TAGS_ENV};
use fold_core::reviews::checks::CHECK_TIMEOUT;
use fold_daemon::services::agents::omp::frames::FRAME;
use rmcp::model::{CallToolRequestParams, CallToolResult, JsonObject, Tool};
use rmcp::service::RunningService;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use tokio::process::{Child, Command};
use tokio::time::timeout;

use crate::mcp::{MESSAGING_SOCKET_ENV, MESSAGING_TOKEN_ENV};

#[derive(Debug, thiserror::Error)]
#[error("the private fold connection of the omp worker failed")]
pub(super) struct Error;

const LIMIT: Duration = Duration::from_secs(30);
/// The longest a fold call that can wait for the `[setup]` of `fold-checks.toml` in a new folder may take, such as a workspace, a review checkout or a recorded fix: the setup's own limit, [`CHECK_TIMEOUT`] unless the file names another, and two minutes more to make the folder and start the setup. A setup that runs to its limit then answers with its failure, never with the end of the connection.
pub(super) const SETUP_CALL_LIMIT: Duration = Duration::from_secs(CHECK_TIMEOUT.as_secs() + 2 * 60);
/// omp refuses an input frame of `FRAME` bytes or more; this leaves room for the host result envelope.
pub(super) const DELIVERABLE: usize = FRAME - 1024;

/// The worker's private `fld mcp` client, which the daemon binds to the worker through its process tree.
pub(super) struct Connection {
    client: RunningService<RoleClient, ()>,
    _child: Child,
}

impl Connection {
    /// The connection and the tools the daemon lists on it.
    pub(super) async fn open(agent: &str) -> Result<(Self, Vec<Tool>), Error> {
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
            let listed = client.list_all_tools().await.map_err(|_| Error)?;
            Ok((
                Self {
                    client,
                    _child: child,
                },
                listed,
            ))
        })
        .await
        .map_err(|_| Error)?
    }

    pub(super) async fn invoke(
        &self,
        name: &str,
        args: JsonObject,
    ) -> Result<CallToolResult, Error> {
        self.invoke_within(name, args, LIMIT).await
    }

    /// [`Connection::invoke`] that waits up to `limit` for the result.
    pub(super) async fn invoke_within(
        &self,
        name: &str,
        args: JsonObject,
        limit: Duration,
    ) -> Result<CallToolResult, Error> {
        let request = CallToolRequestParams::new(name.to_owned()).with_arguments(args);
        timeout(limit, self.client.call_tool(request))
            .await
            .map_err(|_| Error)?
            .map_err(|_| Error)
    }
}

/// The host tool definitions omp registers for `tools`.
pub(super) fn definitions(tools: &[Tool]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| {
            json!({
                "name":tool.name, "label":tool.name, "loadMode":"essential",
                "description":tool.description, "parameters":tool.input_schema.as_ref(),
            })
        })
        .collect()
}

pub(super) fn reply(result: CallToolResult) -> Value {
    // fold sends its footer in a separate block, including on tool errors.
    json!({"content":result.content, "isError":result.is_error.unwrap_or(false)})
}

pub(super) fn deliverable(result: &CallToolResult) -> bool {
    serde_json::to_vec(&result.content).is_ok_and(|bytes| bytes.len() < DELIVERABLE)
}
