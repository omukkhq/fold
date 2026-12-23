use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::io::{AsyncBufRead, AsyncWrite, AsyncWriteExt};

pub mod frames;
mod isolated;
pub use isolated::isolated;

/// Worker process to supervisor. Only typed lifecycle and accounting facts cross this pipe, never the model transcript or private MCP traffic.
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkerEvent {
    /// The process registered its session. `api` and `base_url` are where omp sends the model's requests, as its session state reported them.
    Ready {
        resumed: bool,
        model: String,
        api: String,
        base_url: String,
    },
    Started,
    ToolStart {
        id: String,
        name: String,
    },
    ToolEnd {
        id: String,
    },
    Finished {
        input: u64,
        output: u64,
        cache_read: u64,
        cache_write: u64,
        total_usd: Option<f64>,
        baseline_usd: Option<f64>,
        tokens_reported: bool,
        error: Option<String>,
        /// The delay of a usage limit's reset in milliseconds, from the time the daemon reads the line, as the provider's message named it. A process of an older fld sends neither reset field.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_after_ms: Option<u64>,
        /// The reset instant of a usage limit in UTC milliseconds, as the provider's message named it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resets_at: Option<i64>,
        /// The context of the turn's latest request that the model answered, its input read from the cache or not; absent when no request was answered.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_tokens: Option<u64>,
        /// The context of the turn's first request that the model answered: what the session held as the turn began; absent when no request was answered.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        opening_context_tokens: Option<u64>,
        /// The model's context window as omp's catalog lists it; absent when it lists none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_window: Option<u64>,
        /// The responses of the model that the turn saw, one for each assistant message omp ended; absent when it saw none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_calls: Option<u64>,
    },
    Lost,
    RegistrationFailed,
    /// The `omp` on the host PATH is older than the oldest omp fold supports, or printed no plain release version.
    Unsupported,
    /// omp lists no such model for the bound login.
    ModelNotListed,
    /// The model does not list the launch's effort, or omp reported another thinking level than the one fold set.
    EffortNotListed,
    /// omp reported another wire API or base URL for the model than the assignment's first launch did. The process sends nothing to the model after it.
    RouteChanged,
    /// The adapter refused what omp sent, or could not answer it, and ends the process. `frame` is the type of the last frame omp sent, or `closed` when omp's output ended, and `tool` the tool that frame names; both are names only, never content.
    ProtocolFailed {
        frame: Option<String>,
        tool: Option<String>,
    },
}
#[cfg(test)]
mod tests;
use frames::{FRAME, Frames};

/// Errors contain no model output, call arguments or review material.
#[derive(Debug, Error)]
pub enum Error {
    #[error("invalid or oversized RPC frame")]
    Frame,
    #[error("incompatible omp RPC protocol")]
    Protocol,
    #[error("unexpected review model or session")]
    Route,
    #[error("reviewer requested an unauthorized operation")]
    Permission,
    #[error("review interrupted or incomplete")]
    Incomplete,
    #[error("inconsistent review usage")]
    Usage,
    #[error("review transport closed")]
    Transport(#[from] std::io::Error),
}

/// Per-message counts must reconcile with the fresh session's cumulative report. Neither is a bill.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Tokens {
    fn add(&mut self, value: &Value) -> Result<(), Error> {
        for (total, key) in [
            (&mut self.input, "input"),
            (&mut self.output, "output"),
            (&mut self.cache_read, "cacheRead"),
            (&mut self.cache_write, "cacheWrite"),
        ] {
            let n = value[key].as_u64().ok_or(Error::Usage)?;
            *total = total.checked_add(n).ok_or(Error::Usage)?;
        }
        Ok(())
    }
}

/// Only these fields cross the offline review boundary. The runtime cannot see the worker session, project directory, scoring key, prior verdicts or publication tools.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Packet {
    pub proposal: String,
    pub version: u32,
    pub revision: String,
    pub requirements: Vec<String>,
    pub checks: Vec<String>,
    pub patch: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Approve,
    RequestChanges,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Assessment {
    pub verdict: Verdict,
    pub findings: Vec<String>,
}

impl Assessment {
    pub fn parse(text: &str) -> Result<Self, Error> {
        let answer: Self = serde_json::from_str(text).map_err(|_| Error::Incomplete)?;
        if matches!(answer.verdict, Verdict::Approve) != answer.findings.is_empty()
            || answer.findings.len() > 64
            || answer.findings.iter().any(|key| {
                key.is_empty()
                    || key.len() > 64
                    || !key
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            })
        {
            return Err(Error::Incomplete);
        }
        Ok(answer)
    }
}

#[derive(Serialize)]
pub struct Review {
    #[serde(flatten)]
    pub assessment: Assessment,
    pub usage: Tokens,
}

struct Rpc<R, W> {
    frames: Frames<R>,
    input: W,
    sequence: u32,
}

fn informational(frame: &Value) -> bool {
    match frame["type"].as_str() {
        Some("extension_ui_request") => {
            matches!(
                frame["method"].as_str(),
                Some("setWidget" | "notify" | "setStatus")
            ) && frame["approval"] != true
        }
        Some("notice") => frame["level"] != "error",
        Some(
            "message_start"
            | "message_update"
            | "agent_start"
            | "agent_end"
            | "turn_start"
            | "turn_end"
            | "available_commands_update"
            | "queue_update"
            | "advisor_cost_changed"
            | "session_info_update",
        ) => true,
        _ => false,
    }
}

impl<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin> Rpc<R, W> {
    async fn send(&mut self, frame: &Value) -> Result<(), Error> {
        let mut bytes = serde_json::to_vec(frame).map_err(|_| Error::Frame)?;
        if bytes.len() >= FRAME {
            return Err(Error::Frame);
        }
        bytes.push(b'\n');
        self.input.write_all(&bytes).await?;
        self.input.flush().await?;
        Ok(())
    }

    async fn event(&mut self) -> Result<Value, Error> {
        loop {
            let frame = self.frames.next().await?.ok_or(Error::Incomplete)?;
            if informational(&frame) {
                continue;
            }
            if frame["type"] == "extension_ui_request" {
                self.send(
                    &json!({"type":"extension_ui_response", "id":frame["id"], "cancelled":true}),
                )
                .await?;
                return Err(Error::Permission);
            }
            return Ok(frame);
        }
    }

    async fn call(&mut self, command: &str, mut fields: Value) -> Result<Value, Error> {
        self.sequence += 1;
        let id = self.sequence.to_string();
        fields["id"] = json!(id);
        fields["type"] = json!(command);
        self.send(&fields).await?;
        let mut reply = self.event().await?;
        if reply["type"] != "response"
            || reply["id"] != id
            || reply["command"] != command
            || reply["success"] != true
        {
            return Err(Error::Protocol);
        }
        Ok(reply["data"].take())
    }

    async fn state(&mut self, provider: &str, model: &str) -> Result<String, Error> {
        let state = self.call("get_state", json!({})).await?;
        if state["model"]["provider"] != provider || state["model"]["id"] != model {
            return Err(Error::Route);
        }
        if state["isSettled"] != true || state["hasPendingAsyncWork"] != false {
            return Err(Error::Incomplete);
        }
        state["sessionId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or(Error::Route)
    }

    async fn run(
        &mut self,
        read: impl Future<Output = Result<Packet, Error>>,
        provider: &str,
        model: &str,
    ) -> Result<Review, Error> {
        let ready = self.event().await?;
        if ready["type"] != "ready"
            || ready["protocolVersion"] != 1
            || ready["maxFrameBytes"] != FRAME
            || ready["maxReassembledFrameBytes"] != 64 * FRAME
            || !ready["supportedProtocolVersions"]
                .as_array()
                .is_some_and(|v| v.iter().any(|n| n == 2))
            || self
                .call("negotiate_protocol", json!({"protocolVersion":2}))
                .await?["protocolVersion"]
                != 2
        {
            return Err(Error::Protocol);
        }
        let session = self.state(provider, model).await?;
        let tools = self.call("set_host_tools",json!({"tools":[{
            "name":"inspect_proposal", "label":"Inspect proposal", "description":"Read the one frozen proposal, requirements and checks.",
            "loadMode":"essential", "parameters":{"type":"object","properties":{},"additionalProperties":false}
        }]})).await?;
        if tools["toolNames"] != json!(["inspect_proposal"]) {
            return Err(Error::Protocol);
        }
        let ack = self
            .call("prompt", json!({"message":"Review this proposal."}))
            .await?;
        if ack["agentInvoked"] == false {
            return Err(Error::Incomplete);
        }
        let mut turn = Turn::new(self.sequence.to_string());
        let mut pending = Some(read);
        loop {
            let frame = self.event().await?;
            match turn.accept(frame, provider, model)? {
                Action::Continue => (),
                Action::Read(id) => {
                    let packet = pending.take().ok_or(Error::Permission)?.await?;
                    let text = serde_json::to_string(&packet).map_err(|_| Error::Frame)?;
                    self.send(&json!({"type":"host_tool_result", "id":id, "result":{"content":[{"type":"text", "text":text}]}})).await?;
                }
                Action::Settled => break,
            }
        }
        if self.state(provider, model).await? != session {
            return Err(Error::Route);
        }
        let stats = self.call("get_session_stats", json!({})).await?;
        let mut totals = Tokens::default();
        totals.add(&stats["tokens"])?;
        if totals != turn.usage {
            return Err(Error::Usage);
        }
        Ok(Review {
            assessment: turn.answer.ok_or(Error::Incomplete)?,
            usage: turn.usage,
        })
    }
}

#[derive(PartialEq, Eq)]
enum Phase {
    Request,
    Inspect,
    Answer,
    Result,
    Settle,
}

struct Turn {
    prompt: String,
    phase: Phase,
    call: Option<String>,
    started: bool,
    served: bool,
    answer: Option<Assessment>,
    usage: Tokens,
}

enum Action {
    Continue,
    Read(String),
    Settled,
}

impl Turn {
    fn new(prompt: String) -> Self {
        Self {
            prompt,
            phase: Phase::Request,
            call: None,
            started: false,
            served: false,
            answer: None,
            usage: Tokens::default(),
        }
    }

    fn accept(&mut self, frame: Value, provider: &str, model: &str) -> Result<Action, Error> {
        match frame["type"].as_str() {
            Some("message_end") => {
                let m = &frame["message"];
                if m["role"] != "assistant" {
                    return Ok(Action::Continue);
                }
                if m["provider"] != provider || m["model"] != model {
                    return Err(Error::Route);
                }
                self.usage.add(&m["usage"])?;
                let [block] = m["content"].as_array().ok_or(Error::Incomplete)?.as_slice() else {
                    return Err(Error::Incomplete);
                };
                match self.phase {
                    Phase::Request
                        if m["stopReason"] == "toolUse"
                            && block["type"] == "toolCall"
                            && block["name"] == "inspect_proposal"
                            && block["arguments"] == json!({}) =>
                    {
                        self.call = Some(identifier(&block["id"])?.to_owned());
                        self.phase = Phase::Inspect;
                    }
                    Phase::Answer if m["stopReason"] == "stop" && block["type"] == "text" => {
                        self.answer = Some(Assessment::parse(
                            block["text"].as_str().ok_or(Error::Incomplete)?,
                        )?);
                        self.phase = Phase::Result;
                    }
                    _ => return Err(Error::Incomplete),
                }
            }
            // The host request can precede tool_execution_start. Both must identify the call the model actually made.
            Some(kind @ ("host_tool_call" | "tool_execution_start" | "tool_execution_end")) => {
                if self.phase != Phase::Inspect
                    || frame["toolName"] != "inspect_proposal"
                    || self.call.as_deref() != Some(identifier(&frame["toolCallId"])?)
                {
                    return Err(Error::Permission);
                }
                match kind {
                    "host_tool_call" if !self.served && frame["arguments"] == json!({}) => {
                        self.served = true;
                        return Ok(Action::Read(identifier(&frame["id"])?.to_owned()));
                    }
                    "tool_execution_start" if !self.started => self.started = true,
                    "tool_execution_end"
                        if self.started && self.served && frame["isError"] == false =>
                    {
                        self.phase = Phase::Answer
                    }
                    _ => return Err(Error::Permission),
                }
            }
            Some("prompt_result")
                if self.phase == Phase::Result
                    && frame["id"] == self.prompt
                    && frame["status"] == "completed"
                    && frame["agentInvoked"] == true =>
            {
                self.phase = Phase::Settle
            }
            Some("session_settled") if self.phase == Phase::Settle => return Ok(Action::Settled),
            _ => return Err(Error::Incomplete),
        }
        Ok(Action::Continue)
    }
}

fn identifier(id: &Value) -> Result<&str, Error> {
    id.as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or(Error::Protocol)
}

/// Fetch the frozen material only after the authorized tool call arrives. A refusal at readiness or a substituted model never triggers the read.
async fn inspect(
    reader: impl AsyncBufRead + Unpin,
    writer: impl AsyncWrite + Unpin,
    read: impl Future<Output = Result<Packet, Error>>,
    provider: &str,
    model: &str,
) -> Result<Review, Error> {
    let mut rpc = Rpc {
        frames: Frames::new(reader),
        input: writer,
        sequence: 0,
    };
    let result = rpc.run(read, provider, model).await;
    if result.is_err() {
        let _ = rpc.send(&json!({"type":"abort", "id":"cancel"})).await;
    }
    drop(rpc.input);
    let answer = result?;
    while let Some(frame) = rpc.frames.next().await? {
        if !informational(&frame) {
            return Err(Error::Protocol);
        }
    }
    Ok(answer)
}
