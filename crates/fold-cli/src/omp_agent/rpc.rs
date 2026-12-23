use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;

use fold_core::config::omp_provider;
use fold_core::effort::Effort;
use fold_core::recovery::{ResetHint, context_exhausted, reset_hint};
use fold_daemon::services::agents::accounts::omp;
use fold_daemon::services::agents::omp::frames::Frames;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

use super::{Event, FRAME, Failure, Result, emit};

/// The planned `provider/id` model of the review and where omp sends its requests: the wire API and base URL that omp reported the first time the assignment ran, or, before that, the first `get_state` of this process. A model of another provider, or a later change of destination, is refused, never run on another provider, login or endpoint.
#[derive(Clone, Debug)]
pub(super) struct Route {
    provider: String,
    id: String,
    destination: Option<(String, String)>,
    /// The thinking level fold sets after opening the session, also on a resume, so the level the session ran at before cannot stay.
    effort: Option<Effort>,
}

impl Route {
    pub(super) fn parse(model: &str, destination: Option<(String, String)>) -> Result<Self> {
        let provider = omp_provider(model).ok_or(Failure::Protocol)?;
        let id = &model[provider.len() + 1..];
        Ok(Self {
            provider: provider.to_owned(),
            id: id.to_owned(),
            destination,
            effort: None,
        })
    }

    pub(super) fn with_effort(self, effort: Option<Effort>) -> Self {
        Self { effort, ..self }
    }

    pub(super) fn effort(&self) -> Option<Effort> {
        self.effort
    }

    pub(super) fn model(&self) -> String {
        format!("{}/{}", self.provider, self.id)
    }

    pub(super) fn provider(&self) -> &str {
        &self.provider
    }

    /// The wire API and base URL, once known.
    pub(super) fn destination(&self) -> Option<&(String, String)> {
        self.destination.as_ref()
    }

    fn matches(&self, provider: &Value, id: &Value) -> bool {
        *provider == self.provider && id.as_str() == Some(self.id.as_str())
    }

    /// Keep the first destination omp reports and refuse any other one after it.
    fn check_destination(&mut self, api: &Value, base_url: &Value) -> Result<()> {
        let (Some(api), Some(base_url)) = (plain(api), plain(base_url)) else {
            return Err(Failure::Protocol);
        };
        // fold stores and shows the base URL, so one that carries a user name or password is refused rather than recorded.
        let authority = base_url
            .split_once("://")
            .map_or(base_url, |(_, rest)| rest);
        if authority
            .split(['/', '?', '#'])
            .next()
            .is_some_and(|host| host.contains('@'))
        {
            return Err(Failure::Protocol);
        }
        match &self.destination {
            Some((known_api, known_url)) if known_api == api && known_url == base_url => Ok(()),
            Some(_) => Err(Failure::Route),
            None => {
                self.destination = Some((api.to_owned(), base_url.to_owned()));
                Ok(())
            }
        }
    }
}

/// A short single-line value of omp's session state.
fn plain(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|text| !text.is_empty() && text.len() <= 512)
        .filter(|text| !text.chars().any(|c| c.is_control() || c.is_whitespace()))
}

/// The receiver is cancellation-safe. Dropping a Frames::next future halfway through a chunked message is not.
pub(super) struct Rpc<W> {
    frames: mpsc::Receiver<Value>,
    input: W,
    identity: String,
    route: Route,
    sequence: u32,
    tools: Vec<String>,
    calls: HashSet<String>,
    requests: HashSet<String>,
    /// The most tool calls this process answers.
    max_calls: usize,
    /// The type of the last frame omp sent, or `closed` once its output ended, with the tool the frame names; names only, for the row of a process the adapter ends.
    last: Option<(String, Option<String>)>,
}

impl<W: AsyncWrite + Unpin> Rpc<W> {
    pub(super) fn new(
        reader: impl AsyncBufRead + Unpin + Send + 'static,
        input: W,
        identity: String,
        route: Route,
        max_calls: usize,
    ) -> Self {
        let (sender, frames) = mpsc::channel(4);
        tokio::spawn(async move {
            let mut reader = Frames::new(reader);
            while let Ok(Some(frame)) = reader.next().await {
                match frame["type"].as_str() {
                    Some(
                        "available_commands_update"
                        | "session_info_update"
                        | "advisor_cost_changed",
                    ) => continue,
                    Some("notice") if frame["level"] != "error" => continue,
                    _ => (),
                }
                if sender.send(frame).await.is_err() {
                    break;
                }
            }
        });
        Self {
            frames,
            input,
            identity,
            route,
            sequence: 0,
            tools: Vec::new(),
            calls: HashSet::new(),
            requests: HashSet::new(),
            max_calls,
            last: None,
        }
    }

    /// The type of the last frame omp sent, or `closed`, and the tool it names.
    pub(super) fn last_frame(&self) -> (Option<String>, Option<String>) {
        self.last
            .clone()
            .map_or((None, None), |(frame, tool)| (Some(frame), tool))
    }

    /// The model's destination that this process checked against omp's session state.
    pub(super) fn route(&self) -> &Route {
        &self.route
    }

    pub(super) async fn next(&mut self) -> Result<Value> {
        let Some(frame) = self.frames.recv().await else {
            self.last = Some(("closed".to_owned(), None));
            return Err(Failure::Protocol);
        };
        let tool = frame["toolName"].as_str().and_then(name);
        self.last = Some((
            frame["type"]
                .as_str()
                .and_then(name)
                .unwrap_or("other")
                .to_owned(),
            tool.map(str::to_owned),
        ));
        Ok(frame)
    }

    async fn send(&mut self, frame: &Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(frame).map_err(|_| Failure::Protocol)?;
        if bytes.len() >= FRAME {
            return Err(Failure::Protocol);
        }
        bytes.push(b'\n');
        self.input.write_all(&bytes).await?;
        self.input.flush().await?;
        Ok(())
    }

    async fn call(&mut self, command: &str, fields: Value) -> Result<Value> {
        self.command(command, fields, None).await
    }

    async fn command(
        &mut self,
        command: &str,
        mut fields: Value,
        mut turn: Option<&mut Turn>,
    ) -> Result<Value> {
        self.sequence += 1;
        let id = self.sequence.to_string();
        fields["id"] = json!(id);
        fields["type"] = json!(command);
        self.send(&fields).await?;
        let mut frame = loop {
            let frame = self.next().await?;
            if frame["type"] == "response" {
                break frame;
            }
            let turn = turn.as_deref_mut().ok_or(Failure::Protocol)?;
            if self.accept(turn, frame)? || turn.error.is_some() {
                return Err(Failure::Rejected("interrupted"));
            }
        };
        if frame["id"] != id || frame["command"] != command {
            return Err(Failure::Protocol);
        }
        if frame["success"] == false && command == "get_logout_accounts" {
            return Err(Failure::Login);
        }
        if frame["success"] == false && command == "prompt" {
            return Err(Failure::Rejected(reason(&frame["error"])));
        }
        if frame["success"] != true {
            return Err(Failure::Protocol);
        }
        Ok(frame["data"].take())
    }

    pub(super) async fn register(
        &mut self,
        dir: &Path,
        session: &str,
        resume: bool,
        definitions: Vec<Value>,
    ) -> Result<Usage> {
        let ready = self.next().await?;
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
            return Err(Failure::Protocol);
        }
        self.check_account(None).await?;
        let opened = self
            .call(
                "open_session",
                json!({"sessionDir":dir,"sessionId":session}),
            )
            .await?;
        if opened["cancelled"] != false || opened["sessionId"] != session {
            return Err(Failure::Protocol);
        }
        if resume && opened["resumed"] == false {
            return Err(Failure::Lost);
        }
        if opened["resumed"] != resume {
            return Err(Failure::Protocol);
        }
        // Omit deltas and full transcript snapshots. A fallback, model change or unrequested background run is a protocol failure.
        let events = [
            "message_end",
            "tool_execution_start",
            "tool_execution_end",
            "retry_fallback_applied",
            "model_changed",
            "auto_retry_start",
            "cache_warming_start",
            "advisor_yielded",
        ];
        let filter = self
            .call("set_event_filter", json!({"events":events}))
            .await?;
        if filter["events"] != json!(events) {
            return Err(Failure::Protocol);
        }
        self.tools = definitions
            .iter()
            .map(|tool| identifier(&tool["name"]).map(str::to_owned))
            .collect::<Result<_>>()?;
        let mut request = json!({});
        request["tools"] = Value::Array(definitions);
        let tools = self.call("set_host_tools", request).await?;
        if self.tools.is_empty() || tools["toolNames"] != json!(self.tools) {
            return Err(Failure::Protocol);
        }
        if let Some(effort) = self.route.effort {
            self.call("set_thinking_level", json!({"level": effort.omp_level()}))
                .await?;
        }
        self.state(session).await?;
        self.stats(session).await
    }

    /// Status checks in a different process cannot prove which account the RPC process reloaded. Check the registered credential fingerprint on this connection before releasing material.
    pub(super) async fn check_account(&mut self, turn: Option<&mut Turn>) -> Result<()> {
        let reply = self
            .command(
                "get_logout_accounts",
                json!({"providerId":self.route.provider()}),
                turn,
            )
            .await?;
        if omp::rpc_identity(&reply, self.route.provider()).map_err(|_| Failure::Login)?
            != self.identity
        {
            return Err(Failure::Login);
        }
        Ok(())
    }

    pub(super) async fn state(&mut self, session: &str) -> Result<()> {
        let data = self.call("get_state", json!({})).await?;
        let model = &data["model"];
        let tools = data["dumpTools"].as_array().ok_or(Failure::Protocol)?;
        if !self.route.matches(&model["provider"], &model["id"]) {
            return Err(Failure::Protocol);
        }
        self.route
            .check_destination(&model["api"], &model["baseUrl"])?;
        // omp lowers a level above the model's highest without an error, so the level it reports must be the one set.
        if self
            .route
            .effort
            .is_some_and(|effort| data["thinkingLevel"] != effort.omp_level())
        {
            return Err(Failure::Effort);
        }
        if data["sessionId"] != session
            || data["isSettled"] != true
            || data["hasPendingAsyncWork"] != false
            || data["queuedMessageCount"] != 0
            || data["autoCompactionEnabled"] != false
            || tools.len() != self.tools.len()
            || !self
                .tools
                .iter()
                .all(|name| tools.iter().any(|t| t["name"] == *name))
        {
            return Err(Failure::Protocol);
        }
        Ok(())
    }

    pub(super) async fn stats(&mut self, session: &str) -> Result<Usage> {
        let data = self.call("get_session_stats", json!({})).await?;
        if data["sessionId"] != session {
            return Err(Failure::Protocol);
        }
        let cost = data["cost"]
            .as_f64()
            .filter(|n| n.is_finite() && *n >= 0.0)
            .ok_or(Failure::Protocol)?;
        Ok(Usage {
            tokens: Tokens::parse(&data["tokens"])?,
            cost,
        })
    }

    pub(super) async fn prompt(&mut self, message: String) -> Result<Turn> {
        let mut request = json!({});
        request["message"] = Value::String(message);
        let ack = self.call("prompt", request).await?;
        if ack["agentInvoked"] == false {
            return Err(Failure::Rejected("failed"));
        }
        Ok(Turn::new(self.sequence.to_string()))
    }

    pub(super) async fn receive(&mut self, turn: &mut Turn) -> Result<bool> {
        let frame = self.next().await?;
        self.accept(turn, frame)
    }

    fn accept(&mut self, turn: &mut Turn, frame: Value) -> Result<bool> {
        turn.accept(
            frame,
            &self.route,
            &self.tools,
            &mut self.calls,
            &mut self.requests,
            self.max_calls,
        )
    }

    pub(super) async fn reply(
        &mut self,
        turn: &mut Turn,
        request: String,
        mut result: Value,
    ) -> Result<()> {
        self.check_account(Some(turn)).await?;
        let error = result
            .as_object_mut()
            .and_then(|r| r.remove("isError"))
            .unwrap_or(Value::Bool(false));
        let mut frame = json!({"type":"host_tool_result", "id":request, "isError":error});
        frame["result"] = result;
        self.send(&frame).await
    }

    pub(super) async fn interrupt(
        &mut self,
        session: &str,
        turn: &Turn,
        before: &Usage,
        error: &'static str,
    ) -> Result<Event> {
        self.send(&json!({"type":"abort","id":"stop"})).await?;
        if turn.id.is_empty() {
            return Err(Failure::Protocol);
        }
        let (mut ack, mut result, mut settled) = (false, turn.result, false);
        // Responses that end while the abort settles: the native totals count them, and so do the model calls.
        let mut late = 0_u64;
        while !ack || !settled {
            let frame = self.next().await?;
            match frame["type"].as_str() {
                Some("response")
                    if !ack
                        && frame["id"] == "stop"
                        && frame["command"] == "abort"
                        && frame["success"] == true =>
                {
                    ack = true
                }
                Some("prompt_result") if !result && frame["id"] == turn.id => result = true,
                Some("session_settled") if result => settled = true,
                Some("tool_execution_end") => {
                    let id = identifier(&frame["toolCallId"])?;
                    if turn.active.get(id).is_some_and(|call| call.started) {
                        emit(Event::ToolEnd { id: id.to_owned() })?;
                    }
                }
                Some("message_end") if frame["message"]["role"] == "assistant" => {
                    let message = &frame["message"];
                    if !self.route.matches(&message["provider"], &message["model"]) {
                        return Err(Failure::Protocol);
                    }
                    if !turn.replays(message, &self.calls) {
                        late = late.saturating_add(1);
                    }
                }
                Some(
                    "host_tool_cancel" | "host_tool_call" | "message_end" | "tool_execution_start",
                ) => (),
                _ => return Err(Failure::Protocol),
            }
        }
        self.state(session).await?;
        let after = self.stats(session).await?;
        // Cancellation can race a paid assistant response. The settled native delta includes it, without admitting any late tool call or double-counting a replayed frame.
        let tokens = after.tokens.since(&before.tokens)?;
        if after.cost < before.cost || tokens.since(&turn.tokens).is_err() {
            return Err(Failure::Protocol);
        }
        let mut event = tokens.event(
            Some((before.cost, after.cost)),
            Some(error),
            (turn.opening, turn.context),
        );
        if let Event::Finished { model_calls, .. } = &mut event {
            let calls = turn.calls.saturating_add(late);
            *model_calls = (calls > 0).then_some(calls);
        }
        Ok(event)
    }

    pub(super) async fn close(mut self, abort: bool) {
        if abort {
            let _ = self.send(&json!({"type":"abort","id":"stop"})).await;
        }
        drop(self.input);
        while self.frames.recv().await.is_some() {}
    }
}

#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tokens {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
}

impl Tokens {
    fn parse(value: &Value) -> Result<Self> {
        Self::deserialize(value).map_err(|_| Failure::Protocol)
    }

    fn since(&self, before: &Self) -> Result<Self> {
        let delta = |a: u64, b| a.checked_sub(b).ok_or(Failure::Protocol);
        Ok(Self {
            input: delta(self.input, before.input)?,
            output: delta(self.output, before.output)?,
            cache_read: delta(self.cache_read, before.cache_read)?,
            cache_write: delta(self.cache_write, before.cache_write)?,
        })
    }

    /// The context of the input of one request: what the model read, cached or not.
    fn context(&self) -> Option<u64> {
        self.input
            .checked_add(self.cache_read)?
            .checked_add(self.cache_write)
    }

    fn event(
        &self,
        measured: Option<(f64, f64)>,
        error: Option<&str>,
        (opening_context_tokens, context_tokens): (Option<u64>, Option<u64>),
    ) -> Event {
        Event::Finished {
            input: self.input,
            output: self.output,
            cache_read: self.cache_read,
            cache_write: self.cache_write,
            tokens_reported: measured.is_some(),
            baseline_usd: measured.map(|(baseline, _)| baseline),
            total_usd: measured.map(|(_, total)| total),
            error: error.map(str::to_owned),
            retry_after_ms: None,
            resets_at: None,
            context_tokens,
            opening_context_tokens,
            context_window: None,
            model_calls: None,
        }
    }

    fn plus(&self, rhs: &Self) -> Result<Self> {
        let add = |a: u64, b| a.checked_add(b).ok_or(Failure::Protocol);
        Ok(Self {
            input: add(self.input, rhs.input)?,
            output: add(self.output, rhs.output)?,
            cache_read: add(self.cache_read, rhs.cache_read)?,
            cache_write: add(self.cache_write, rhs.cache_write)?,
        })
    }
}

#[derive(Debug, Default)]
pub(super) struct Usage {
    tokens: Tokens,
    cost: f64,
}

struct Invocation {
    name: String,
    arguments: Option<Value>,
    started: bool,
    replied: bool,
    /// Whether fold registered the tool. omp answers a call to any other name itself, with an error that goes back to the model.
    offered: bool,
}

pub(super) struct Request {
    pub id: String,
    pub call: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Default)]
pub(super) struct Turn {
    id: String,
    active: HashMap<String, Invocation>,
    queue: VecDeque<Request>,
    tokens: Tokens,
    final_message: bool,
    result: bool,
    /// Whether the prompt may have reached omp, which only then can run the turn.
    prompted: bool,
    pub error: Option<&'static str>,
    /// The reset that the message of a usage limit named.
    reset: Option<ResetHint>,
    /// The context of the turn's latest request that the model answered.
    context: Option<u64>,
    /// The context of the turn's first request that the model answered.
    opening: Option<u64>,
    /// The cost omp reported for the turn's responses, in US dollars.
    cost: f64,
    /// Whether a response came without a cost, so the turn's cost is unknown.
    uncosted: bool,
    /// The responses of the model that the turn saw.
    calls: u64,
}

impl Turn {
    fn new(id: String) -> Self {
        Self {
            id,
            prompted: true,
            ..Self::default()
        }
    }

    /// Takes over what `earlier` counted, when this turn's prompt continues it within one turn of the supervisor.
    pub(super) fn continues(&mut self, earlier: &mut Self) {
        self.tokens = std::mem::take(&mut earlier.tokens);
        self.context = earlier.context;
        self.opening = earlier.opening;
        self.reset = earlier.reset;
        self.cost = earlier.cost;
        self.uncosted = earlier.uncosted;
        self.calls = earlier.calls;
    }

    pub(super) fn prompting(&mut self) {
        self.prompted = true;
    }

    pub(super) fn prompted(&self) -> bool {
        self.prompted
    }

    pub(super) fn request(&mut self) -> Option<Request> {
        if self.result || !self.active.get(&self.queue.front()?.call)?.started {
            return None;
        }
        self.queue.pop_front()
    }

    pub(super) fn replied(&mut self, id: &str) -> Result<()> {
        self.active.get_mut(id).ok_or(Failure::Protocol)?.replied = true;
        Ok(())
    }

    fn assistant(
        &mut self,
        message: &mut Value,
        route: &Route,
        tools: &[String],
        calls: &mut HashSet<String>,
        max_calls: usize,
    ) -> Result<()> {
        // A paid response counts even when fold then refuses it, so the turn's usage stays whole; only a replay of a response already counted adds nothing.
        let replayed = self.replays(message, calls);
        if !replayed {
            self.count(message)?;
        }
        if replayed
            || !self.active.is_empty()
            || !route.matches(&message["provider"], &message["model"])
        {
            return Err(Failure::Protocol);
        }
        match message["stopReason"].as_str() {
            Some("stop") => self.final_message = true,
            Some("toolUse") => (),
            Some("aborted" | "error" | "length") => {
                self.error = Some(match message["stopReason"].as_str() {
                    Some("aborted") => "interrupted",
                    _ => self.failed(&message["errorMessage"]),
                });
                return Ok(());
            }
            _ => return Err(Failure::Protocol),
        }
        let content = message["content"].as_array_mut().ok_or(Failure::Protocol)?;
        // Parallel calls originate from the same model response. Serializing their execution cannot make an earlier-generated verdict depend on a later-observed diff.
        let mut batch = content.iter().filter(|b| b["type"] == "toolCall");
        if batch.clone().any(|b| b["name"] == "submit_review") && batch.nth(1).is_some() {
            return Err(Failure::Protocol);
        }
        for block in content.iter_mut().filter(|b| b["type"] == "toolCall") {
            let name = identifier(&block["name"])?;
            let id = identifier(&block["id"])?;
            if self.final_message
                || self.active.len() >= 64
                || calls.len() >= max_calls
                || !block["arguments"].is_object()
                || !calls.insert(id.to_owned())
            {
                return Err(Failure::Protocol);
            }
            let offered = tools.iter().any(|t| t == name);
            self.active.insert(
                id.to_owned(),
                Invocation {
                    name: name.to_owned(),
                    arguments: offered.then(|| block["arguments"].take()),
                    started: false,
                    replied: false,
                    offered,
                },
            );
        }
        if (self.final_message && content.is_empty())
            || (!self.final_message && self.active.is_empty())
        {
            return Err(Failure::Protocol);
        }
        Ok(())
    }

    /// Whether `message` repeats a response that the turn already counted: one after its final message, or one that names a tool call already seen.
    fn replays(&self, message: &Value, calls: &HashSet<String>) -> bool {
        self.final_message
            || message["content"].as_array().is_some_and(|content| {
                content.iter().any(|b| {
                    b["type"] == "toolCall" && b["id"].as_str().is_some_and(|id| calls.contains(id))
                })
            })
    }

    /// Adds one response's usage, cost and context to the turn.
    fn count(&mut self, message: &Value) -> Result<()> {
        let request = Tokens::parse(&message["usage"])?;
        self.tokens = self.tokens.plus(&request)?;
        self.calls = self.calls.saturating_add(1);
        match message["usage"]["cost"]["total"]
            .as_f64()
            .filter(|cost| cost.is_finite() && *cost >= 0.0)
        {
            Some(cost) => self.cost += cost,
            None => self.uncosted = true,
        }
        self.context = request
            .context()
            .filter(|tokens| *tokens > 0)
            .or(self.context);
        self.opening = self.opening.or(self.context);
        Ok(())
    }

    /// Native host requests can precede their tool_execution_start. Neither alone is authority to execute a call: the assistant must have named that tool, id and exact arguments.
    fn accept(
        &mut self,
        mut frame: Value,
        route: &Route,
        tools: &[String],
        calls: &mut HashSet<String>,
        requests: &mut HashSet<String>,
        max_calls: usize,
    ) -> Result<bool> {
        if self.result {
            return if frame["type"] == "session_settled" {
                Ok(true)
            } else {
                Err(Failure::Protocol)
            };
        }
        match frame["type"].as_str() {
            Some("message_end") => match frame["message"]["role"].as_str() {
                Some("assistant") if self.error.is_none() => {
                    self.assistant(&mut frame["message"], route, tools, calls, max_calls)?
                }
                Some("assistant") => {
                    if !self.replays(&frame["message"], calls) {
                        self.count(&frame["message"])?;
                    }
                    return Err(Failure::Protocol);
                }
                Some("toolResult" | "user") => (),
                _ => return Err(Failure::Protocol),
            },
            Some("host_tool_call" | "tool_execution_start" | "tool_execution_end") => {
                let dispatched = frame["arguments"].take();
                let id = identifier(&frame["toolCallId"])?;
                let call = self.active.get_mut(id).ok_or(Failure::Protocol)?;
                if frame["toolName"] != call.name {
                    return Err(Failure::Protocol);
                }
                match frame["type"].as_str().ok_or(Failure::Protocol)? {
                    "host_tool_call" if !call.offered => return Err(Failure::Protocol),
                    "host_tool_call" => {
                        let mut arguments = call.arguments.take().ok_or(Failure::Protocol)?;
                        // Codex emits null for omitted optional fields. omp removes those fields before dispatch, at any depth where the tool's schema refuses null, such as a list inside a proposal's intent. Compare canonical bodies, retaining every required and every non-null value.
                        without_dropped_nulls(&mut arguments, &dispatched);
                        let request = identifier(&frame["id"])?;
                        if arguments != dispatched || !requests.insert(request.to_owned()) {
                            return Err(Failure::Protocol);
                        }
                        self.queue.push_back(Request {
                            id: request.to_owned(),
                            call: id.to_owned(),
                            name: call.name.clone(),
                            arguments,
                        });
                    }
                    "tool_execution_start" if !call.started => {
                        call.started = true;
                        emit(Event::ToolStart {
                            id: id.to_owned(),
                            name: call.name.clone(),
                        })?;
                    }
                    "tool_execution_end"
                        if call.started
                            && if call.offered {
                                call.replied && frame["isError"].is_boolean()
                            } else {
                                frame["isError"] == true
                            } =>
                    {
                        self.active.remove(id);
                        emit(Event::ToolEnd { id: id.to_owned() })?;
                    }
                    _ => return Err(Failure::Protocol),
                }
            }
            Some("host_tool_cancel") if requests.contains(identifier(&frame["targetId"])?) => {
                return Err(Failure::Rejected("interrupted"));
            }
            Some("prompt_result")
                if frame["id"] == self.id && frame["agentInvoked"].is_boolean() =>
            {
                match frame["status"].as_str() {
                    Some("completed")
                        if self.final_message
                            && self.active.is_empty()
                            && frame["agentInvoked"] == true => {}
                    Some("error") => {
                        let outcome = self.failed(&frame["error"]);
                        if outcome != "failed" || self.error.is_none() {
                            self.error = Some(outcome);
                        }
                    }
                    Some("aborted") => self.error = Some("interrupted"),
                    _ => return Err(Failure::Protocol),
                }
                self.result = true;
            }
            _ => return Err(Failure::Protocol),
        }
        Ok(false)
    }

    pub(super) fn require_resolution(&mut self, completed: bool) {
        if !completed {
            self.error.get_or_insert("incomplete");
        }
    }

    pub(super) fn reconcile(&self, before: &Usage, after: &Usage) -> Result<Event> {
        if before.cost > after.cost || before.tokens.plus(&self.tokens)? != after.tokens {
            return Err(Failure::Protocol);
        }
        Ok(self.finished(self.tokens.event(
            Some((before.cost, after.cost)),
            self.error,
            (self.opening, self.context),
        )))
    }

    /// The turn as its responses reported it, for a turn without settled counters: their tokens, and their cost on top of `before`, the session's total as the turn began, when each of them gave one.
    pub(super) fn partial(&self, before: Option<&Usage>, error: &str) -> Event {
        let measured = before
            .filter(|_| self.calls > 0 && !self.uncosted)
            .map(|before| (before.cost, before.cost + self.cost));
        let mut event = self
            .tokens
            .event(measured, Some(error), (self.opening, self.context));
        if let Event::Finished {
            tokens_reported, ..
        } = &mut event
        {
            *tokens_reported = self.calls > 0;
        }
        self.finished(event)
    }

    /// `event` with the turn's responses as its model calls and the reset of its usage limit.
    fn finished(&self, mut event: Event) -> Event {
        if let Event::Finished { model_calls, .. } = &mut event {
            *model_calls = (self.calls > 0).then_some(self.calls);
        }
        self.with_reset(event)
    }

    /// The class of a failed request, noting the reset its message names when it is a usage limit. Only the reset leaves the process, never the provider's text.
    fn failed(&mut self, error: &Value) -> &'static str {
        let outcome = reason(error);
        if outcome == "limit" {
            let message = error.as_str().or_else(|| error["message"].as_str());
            self.reset = message.and_then(reset_hint).or(self.reset);
        }
        outcome
    }

    /// `event` with the reset of its usage limit, when a message named one.
    fn with_reset(&self, mut event: Event) -> Event {
        if let Event::Finished {
            error: Some(error),
            retry_after_ms,
            resets_at,
            ..
        } = &mut event
            && error == "limit"
        {
            match self.reset {
                Some(ResetHint::After(delay)) => {
                    *retry_after_ms = u64::try_from(delay.as_millis()).ok();
                }
                Some(ResetHint::At(at)) => *resets_at = Some(at.as_millis()),
                None => (),
            }
        }
        event
    }
}

/// Removes from the model's `arguments` each null member that omp left out of the `dispatched` body at the same place. A null that omp kept, a value it changed and a member it added stay, so they still fail the comparison.
fn without_dropped_nulls(arguments: &mut Value, dispatched: &Value) {
    match (arguments, dispatched) {
        (Value::Object(fields), Value::Object(sent)) => {
            fields.retain(|key, field| !field.is_null() || sent.contains_key(key));
            for (key, field) in fields.iter_mut() {
                if let Some(sent) = sent.get(key) {
                    without_dropped_nulls(field, sent);
                }
            }
        }
        (Value::Array(items), Value::Array(sent)) => {
            for (item, sent) in items.iter_mut().zip(sent) {
                without_dropped_nulls(item, sent);
            }
        }
        _ => (),
    }
}

/// `text` when it is a plain name of at most 64 characters, such as a frame type or a tool name.
fn name(text: &str) -> Option<&str> {
    (!text.is_empty()
        && text.len() <= 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.')))
    .then_some(text)
}

fn identifier(id: &Value) -> Result<&str> {
    id.as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256 && !s.contains(char::is_control))
        .ok_or(Failure::Protocol)
}

/// The class of a failed request, as the daemon reads it: `cost_cap` for omp's own cost cap, which it reports with that code before it sends the request, `login`, `limit`, `context` for a request that does not fit the model's context window, `network`, else `failed`.
fn reason(error: &Value) -> &'static str {
    if error["code"] == "cost_cap" {
        return "cost_cap";
    }
    match error["httpStatus"].as_u64() {
        Some(401 | 403) => return "login",
        Some(429) => return "limit",
        Some(408 | 500..=599) => return "network",
        _ => (),
    }
    let message = error
        .as_str()
        .or_else(|| error["message"].as_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if [
        "invalid_grant",
        "token expired",
        "token has expired",
        "unauthorized",
        "not logged in",
        "no api key",
        "authentication",
        "refresh token",
        "sign in again",
    ]
    .iter()
    .any(|s| message.contains(s))
    {
        "login"
    } else if context_exhausted(&message) {
        "context"
    } else if message.contains("usage limit")
        || message.contains("rate limit")
        || message.contains("quota")
    {
        "limit"
    } else if error["retryable"] == true
        || message.contains("network")
        || message.contains("timed out")
    {
        "network"
    } else {
        "failed"
    }
}

#[cfg(test)]
mod tests;
