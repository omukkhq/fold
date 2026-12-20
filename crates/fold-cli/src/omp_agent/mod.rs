use std::io::{self, BufRead, Read};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use fold_core::accounts::AccountName;
use fold_core::effort::Effort;
use fold_daemon::services::agents::accounts::omp::{self, Binding};
use fold_daemon::services::agents::omp::{WorkerEvent as Event, frames::FRAME};
use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncReadExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, timeout, timeout_at};

use crate::{init::host_paths, output, serve::Dirs};
use rpc::{Route, Rpc, Turn, Usage};

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the seat of an omp worker that builds offers the file tools"
    )
)]
mod files;
mod fold_tools;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the omp seats of task workers, leads and the supervised main write their prompt here once they launch"
    )
)]
mod prompt;
mod review;
mod rpc;

const STARTUP: Duration = Duration::from_secs(24);
const TURN: Duration = Duration::from_secs(15 * 60);
const DRAIN: Duration = Duration::from_secs(2);

/// The role an omp worker serves, with that role's fold tools. A seat brings the system prompt, the tools and the text of each turn; the process, login, route and usage around them are the same for every seat.
enum Seat {
    Reviewer(review::Tools),
}

impl Seat {
    async fn connect(args: &Args) -> Result<Self, fold_tools::Error> {
        review::Tools::connect(&args.agent, &args.session_id, &args.proposal, args.version)
            .await
            .map(Self::Reviewer)
    }

    fn prompt(&self) -> &'static str {
        match self {
            Self::Reviewer(_) => review::PROMPT,
        }
    }

    fn definitions(&self) -> Vec<serde_json::Value> {
        match self {
            Self::Reviewer(tools) => tools.definitions(),
        }
    }

    /// Whether the call acts for the worker, so its login is checked before the call too.
    fn writes(&self, name: &str) -> bool {
        match self {
            Self::Reviewer(_) => review::writes(name),
        }
    }

    async fn call(
        &mut self,
        name: &str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, fold_tools::Error> {
        match self {
            Self::Reviewer(tools) => tools.call(name, args).await,
        }
    }

    /// Refreshes the seat's authority for the turn of `version`.
    async fn recheck(&mut self, version: u32) -> Result<(), fold_tools::Error> {
        match self {
            Self::Reviewer(tools) => tools.recheck(version).await,
        }
    }

    /// The prompt of the supervisor's turn. A message that starts with a slash must never execute a native command.
    fn message(&self, args: &Args, version: u32, text: &str) -> String {
        match self {
            Self::Reviewer(_) => {
                format!("fold review: {} version {version}.\n{text}", args.proposal)
            }
        }
    }

    /// Whether the turn reached the end the seat needs, such as a review's verdict or a question to the humans.
    fn completed(&self) -> bool {
        match self {
            Self::Reviewer(tools) => tools.completed(),
        }
    }
}

#[derive(clap::Args)]
pub(crate) struct Args {
    #[arg(long)]
    agent: String,
    #[arg(long)]
    proposal: String,
    #[arg(long)]
    version: u32,
    /// The worker's planned `provider/id` model
    #[arg(long)]
    model: String,
    #[arg(long)]
    session_id: String,
    /// The project's account of the model's provider, `default` for omp's own login
    #[arg(long)]
    account: String,
    /// The login's OAuth identity digest; absent for a credential without an account, such as an API key
    #[arg(long)]
    identity: Option<String>,
    /// The fingerprint of the credential the RPC process must report
    #[arg(long)]
    rpc_identity: String,
    #[arg(long)]
    key: String,
    #[arg(long)]
    profile: Option<String>,
    /// The wire API that the assignment's first launch reported, with `--base-url`
    #[arg(long, requires = "base_url")]
    api: Option<String>,
    #[arg(long, requires = "api")]
    base_url: Option<String>,
    #[arg(long)]
    resume: bool,
    /// The thinking level the review runs at; without it omp's own default applies
    #[arg(long, value_parser = parse_effort)]
    effort: Option<Effort>,
}

fn parse_effort(text: &str) -> std::result::Result<Effort, String> {
    Effort::parse(text).ok_or_else(|| format!("no effort {text}"))
}

#[derive(Debug)]
enum Failure {
    Login,
    Lost,
    /// omp reported another destination for the model than the assignment's first launch.
    Route,
    /// `omp --version` printed no release at or above [`MIN_OMP`].
    Version,
    /// omp lists no such model for the bound login.
    Unlisted,
    /// The model does not list the effort, or omp runs it at another level.
    Effort,
    Protocol,
    Rejected(&'static str),
}

impl From<io::Error> for Failure {
    fn from(_: io::Error) -> Self {
        Self::Protocol
    }
}

type Result<T, E = Failure> = std::result::Result<T, E>;

fn emit(event: Event) -> io::Result<()> {
    output::line(&mut io::stdout().lock(), &serde_json::to_string(&event)?)
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Input {
    Init,
    Turn { text: String, version: u32 },
    Abort,
    Close,
}

fn invalid() -> io::Error {
    io::Error::other("invalid reviewer transport")
}

/// A dedicated thread can stop with the process while stdin remains open; a blocked Tokio stdin read would keep runtime shutdown waiting for the daemon. A full queue is fatal, never a reason to block an abort behind a turn.
fn read_input(mut reader: impl BufRead, tx: &mpsc::Sender<Input>) -> io::Result<()> {
    let mut line = Vec::new();
    loop {
        line.clear();
        if (&mut reader)
            .take(FRAME as u64)
            .read_until(b'\n', &mut line)?
            == 0
        {
            return Ok(());
        }
        if line.last() != Some(&b'\n') {
            return Err(invalid());
        }
        match serde_json::from_slice(&line).map_err(|_| invalid())? {
            Input::Abort | Input::Close => return Ok(()),
            command => tx.try_send(command).map_err(|_| invalid())?,
        }
    }
}

impl Args {
    /// The login the daemon bound, checked against the host's registration and omp's own status. omp's own login has no registration: its identity is the one the daemon checked at launch.
    async fn verified(&self, provider: &str) -> Result<Binding> {
        let expected = Binding {
            provider: provider.to_owned(),
            stamp: None,
            key: self.key.clone(),
            profile: self.profile.clone(),
            identity: self.identity.clone(),
            rpc_identity: self.rpc_identity.clone(),
        };
        let account = AccountName::parse(&self.account).map_err(|_| Failure::Login)?;
        let found = if account.is_default() {
            if self.profile.is_some() {
                return Err(Failure::Login);
            }
            expected
        } else {
            let owned = provider.to_owned();
            let found = tokio::task::spawn_blocking(move || {
                let dir = host_paths(&Dirs::from_env())?.accounts_dir();
                omp::binding(&dir, &owned, &account)
            })
            .await
            .map_err(|_| Failure::Protocol)?
            .map_err(|_| Failure::Login)?;
            if found.key != expected.key
                || found.profile != expected.profile
                || found.identity != expected.identity
                || found.rpc_identity != expected.rpc_identity
            {
                return Err(Failure::Login);
            }
            found
        };
        omp::verify_status(&found)
            .await
            .map_err(|_| Failure::Login)?;
        Ok(found)
    }

    fn destination(&self) -> Option<(String, String)> {
        Some((self.api.clone()?, self.base_url.clone()?))
    }
}

/// No project directory or project environment reaches omp. Keep durable native files under the host's private data directory, separated by registration rather than display name.
fn prepare(key: &str, session: &str) -> Result<(PathBuf, PathBuf)> {
    let dir = host_paths(&Dirs::from_env())
        .map_err(|_| Failure::Protocol)?
        .accounts_dir();
    if !fold_core::transcript::is_session_id(session) {
        return Err(Failure::Protocol);
    }
    let sessions = dir.join(format!("omp-sessions-{key}"));
    // omp cancels open_session if the session's working directory differs from the current one.
    // Scope both locations to the registration and use a stable, project-free cwd for this session.
    let cwd = sessions.join(session);
    for folder in [&sessions, &cwd] {
        match std::fs::DirBuilder::new().mode(0o700).create(folder) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
        let metadata = folder.symlink_metadata()?;
        if !metadata.is_dir()
            || metadata.uid() != rustix::process::getuid().as_raw()
            || metadata.permissions().mode() & 0o077 != 0
        {
            return Err(Failure::Protocol);
        }
    }
    Ok((cwd, sessions))
}

/// The settings overlay of a review. A call quoted from a diff must never run, and neither a promotion on a long context nor Anthropic's server-side fallback may move the review to another model.
fn review_config(definitions: &[serde_json::Value]) -> Result<serde_json::Value> {
    let mut approval = json!({});
    for tool in definitions {
        approval[tool["name"].as_str().ok_or(Failure::Protocol)?] = json!("allow");
    }
    Ok(json!({
        "autoResume":false, "advisor":{"enabled":false}, "autolearn":{"enabled":false},
        "memory":{"backend":"off"}, "dev":{"autoqa":false}, "models":{"offline":true},
        "magicKeywords":{"enabled":false}, "collab":{"autoStart":"off"},
        "retry":{"enabled":false,"modelFallback":false,"usageAwareFallback":false,"rateLimitWalksChain":false},
        "compaction":{"enabled":false,"idleEnabled":false,"midTurnEnabled":false},
        "providers":{"cacheWarming":"off","openaiExternalWebAccess":false,"anthropic":{"serverSideFallback":false}},
        "telemetry":{"otlpExportEnabled":false}, "contextPromotion":{"enabled":false},
        "tools":{"approval":approval,"commands":false,"intentTracing":false,"textToolCalls":false}
    }))
}

fn configure(cwd: &Path, config: &serde_json::Value) -> Result<()> {
    fold_vcs::atomic::write_atomic_private(&cwd.join("review.yml"), config.to_string().as_bytes())?;
    Ok(())
}

async fn check_version(binding: &Binding, cwd: &Path) -> Result<()> {
    let mut child = omp::command(binding)
        .await
        .map_err(|_| Failure::Protocol)?
        .current_dir(cwd)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()
        .ok_or(Failure::Protocol)?
        .take(32)
        .read_to_end(&mut bytes)
        .await?;
    if !child.wait().await?.success() {
        return Err(Failure::Protocol);
    }
    parse_version(&bytes)
        .filter(|found| *found >= MIN_OMP)
        .map(|_| ())
        .ok_or(Failure::Version)
}

/// The oldest omp whose RPC contract and settings the reviewer was checked against. An older omp cannot turn off its recovery of tool calls written as text, so a call quoted in a diff could run. A later release is accepted, because the reviewer checks every frame it relies on.
const MIN_OMP: (u32, u32, u32) = (19, 8, 2);

/// The version that `omp --version` prints, `omp/MAJOR.MINOR.PATCH` and a newline, and nothing else: a pre-release suffix or any other byte is refused.
fn parse_version(bytes: &[u8]) -> Option<(u32, u32, u32)> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut parts = text.strip_prefix("omp/")?.strip_suffix('\n')?.split('.');
    let mut number = || {
        parts
            .next()
            .filter(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))?
            .parse()
            .ok()
    };
    let version = (number()?, number()?, number()?);
    parts.next().is_none().then_some(version)
}

struct Native {
    rpc: Rpc<ChildStdin>,
    child: Child,
    usage: Usage,
    /// Whether omp knows the model's price. Without one omp reports a cost of zero, which fold keeps as unknown.
    priced: bool,
}

/// Whether the login's own catalog lists the model, and whether omp knows its price. A model omp does not list never starts, and neither does one that does not list the effort: omp would run it at another level.
async fn listed(binding: &Binding, model: &str, effort: Option<Effort>) -> Result<bool> {
    let models = omp::catalog(binding.profile.as_deref())
        .await
        .map_err(|_| Failure::Protocol)?;
    let found = models
        .iter()
        .find(|found| found.selector == model)
        .ok_or(Failure::Unlisted)?;
    if effort.is_some_and(|effort| !effort.listed(&found.thinking)) {
        return Err(Failure::Effort);
    }
    Ok(found.priced())
}

impl Native {
    async fn start(args: &Args, route: &Route, seat: &Seat, resume: bool) -> Result<Self> {
        let binding = args.verified(route.provider()).await?;
        let model = route.model();
        let definitions = seat.definitions();
        let key = binding.key.clone();
        let session = args.session_id.clone();
        let (cwd, sessions) = tokio::task::spawn_blocking(move || prepare(&key, &session))
            .await
            .map_err(|_| Failure::Protocol)??;
        check_version(&binding, &cwd).await?;
        let config = review_config(&definitions)?;
        let at = cwd.clone();
        tokio::task::spawn_blocking(move || configure(&at, &config))
            .await
            .map_err(|_| Failure::Protocol)??;
        let priced = listed(&binding, &model, route.effort()).await?;
        let mut child = omp::command(&binding)
            .await
            .map_err(|_| Failure::Protocol)?
            .current_dir(&cwd)
            .args([
                "--mode",
                "rpc",
                "--model",
                model.as_str(),
                "--models",
                model.as_str(),
                "--offline",
                "--no-tools",
                "--no-extensions",
                "--no-ui",
                "--no-skills",
                "--no-rules",
                "--no-context-files",
                "--no-lsp",
                "--no-title",
                "--no-pty",
                "--no-prewalk",
                "--approval-mode",
                "always-ask",
                "--system-prompt",
                seat.prompt(),
            ])
            .arg("--config")
            .arg(cwd.join("review.yml"))
            .arg("--session-dir")
            .arg(&sessions)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let reader = BufReader::new(child.stdout.take().ok_or(Failure::Protocol)?);
        let mut rpc = Rpc::new(
            reader,
            child.stdin.take().ok_or(Failure::Protocol)?,
            binding.rpc_identity,
            route.clone(),
        );
        let usage = rpc
            .register(&sessions, &args.session_id, resume, definitions)
            .await?;
        Ok(Self {
            rpc,
            child,
            usage,
            priced,
        })
    }

    /// `event` without a cost when omp knows no price for the model.
    fn priced(&self, event: Event) -> Event {
        match event {
            Event::Finished {
                input,
                output,
                cache_read,
                cache_write,
                tokens_reported,
                error,
                retry_after_ms,
                resets_at,
                ..
            } if !self.priced => Event::Finished {
                input,
                output,
                cache_read,
                cache_write,
                total_usd: None,
                baseline_usd: None,
                tokens_reported,
                error,
                retry_after_ms,
                resets_at,
            },
            other => other,
        }
    }

    async fn dispatch(&mut self, args: &Args, seat: &mut Seat, turn: &mut Turn) -> Result<()> {
        loop {
            let Some(request) = turn.request() else {
                if self.rpc.receive(turn).await? {
                    return Ok(());
                }
                continue;
            };
            // Serialize tool authority even for a parallel batch. Keep draining events during MCP, so a cancellation drops the pending call and never dispatches a queued verdict.
            let writing = seat.writes(&request.name);
            if writing {
                self.rpc.check_account(Some(turn)).await?;
            }
            let provider = self.rpc.route().provider().to_owned();
            let call = async {
                if writing {
                    args.verified(&provider).await?;
                }
                let result = seat
                    .call(&request.name, request.arguments)
                    .await
                    .map_err(|_| Failure::Protocol)?;
                args.verified(&provider).await?;
                Ok::<_, Failure>(result)
            };
            tokio::pin!(call);
            let result = loop {
                tokio::select! {
                    biased;
                    frame = self.rpc.receive(turn) => if frame? || turn.error.is_some() {
                        return Err(Failure::Rejected("interrupted"));
                    },
                    result = &mut call => break result?,
                }
            };
            self.rpc.reply(turn, request.id, result).await?;
            turn.replied(&request.call)?;
        }
    }

    async fn run_turn(
        &mut self,
        args: &Args,
        seat: &mut Seat,
        version: u32,
        text: String,
        turn: &mut Turn,
    ) -> Result<Event> {
        // Refresh both forms of authority for each queued turn, never for a guessed next version.
        self.rpc.state(&args.session_id).await?;
        seat.recheck(version).await.map_err(|_| Failure::Protocol)?;
        args.verified(self.rpc.route().provider()).await?;
        self.rpc.check_account(None).await?;
        let message = seat.message(args, version, &text);
        turn.prompting();
        *turn = self.rpc.prompt(message).await?;
        emit(Event::Started)?;
        self.dispatch(args, seat, turn).await?;
        turn.require_resolution(seat.completed());
        self.rpc.state(&args.session_id).await?;
        let after = self.rpc.stats(&args.session_id).await?;
        let event = turn.reconcile(&self.usage, &after)?;
        self.usage = after;
        Ok(self.priced(event))
    }

    async fn interrupt(&mut self, session: &str, turn: &Turn, reason: &'static str) -> Event {
        match timeout(
            Duration::from_secs(1),
            self.rpc.interrupt(session, turn, &self.usage, reason),
        )
        .await
        {
            Ok(Ok(confirmed)) => self.priced(confirmed),
            _ => turn.partial(reason),
        }
    }

    async fn close(mut self, abort: bool) -> io::Result<()> {
        let closing = async {
            self.rpc.close(abort).await;
            self.child.wait().await
        };
        match timeout(DRAIN, closing).await {
            Ok(Ok(status)) if status.success() => Ok(()),
            Ok(_) => Err(invalid()),
            Err(_) => {
                self.child.kill().await?;
                Err(invalid())
            }
        }
    }
}

async fn serve(
    args: &Args,
    rx: &mut mpsc::Receiver<Input>,
    native: &mut Option<Native>,
    active: &mut Option<Turn>,
) -> Result<()> {
    let mut route = Route::parse(&args.model, args.destination())?.with_effort(args.effort);
    if !matches!(rx.recv().await, Some(Input::Init)) {
        return Err(Failure::Protocol);
    }
    // Only the daemon's init, after it recorded our pid, can start the private MCP client.
    let mut deadline = Instant::now() + STARTUP;
    let mut seat = timeout_at(deadline, Seat::connect(args))
        .await
        .map_err(|_| Failure::Protocol)?
        .map_err(|_| Failure::Protocol)?;
    let mut pending = None;
    let mut registered = false;
    loop {
        if native.is_none() {
            match timeout_at(
                deadline,
                Native::start(args, &route, &seat, args.resume || registered),
            )
            .await
            .map_err(|_| Failure::Protocol)?
            {
                Ok(child) => {
                    // A reopened process must report the destination this one registered with.
                    route = child.rpc.route().clone();
                    let (api, base_url) = route.destination().cloned().ok_or(Failure::Protocol)?;
                    native.replace(child);
                    if !registered {
                        emit(Event::Ready {
                            resumed: args.resume,
                            model: route.model(),
                            api,
                            base_url,
                        })?;
                        registered = true;
                    }
                }
                Err(Failure::Login) => {
                    if pending.take().is_none()
                        && !matches!(rx.recv().await, Some(Input::Turn { .. }))
                    {
                        return Err(Failure::Protocol);
                    }
                    emit(Turn::default().partial("login"))?;
                    pending = rx.recv().await;
                    deadline = Instant::now() + STARTUP;
                    if !matches!(pending, Some(Input::Turn { .. })) {
                        return Err(Failure::Protocol);
                    }
                    continue;
                }
                Err(other) => return Err(other),
            }
        }
        let child = native.as_mut().ok_or(Failure::Protocol)?;
        let next = match pending.take() {
            Some(turn) => Some(turn),
            None => tokio::select! {
                biased;
                _ = child.rpc.next() => return Err(Failure::Protocol),
                input = rx.recv() => input,
            },
        };
        let Some(Input::Turn { version, text }) = next else {
            return Err(Failure::Protocol);
        };
        let turn = active.insert(Turn::default());
        let outcome = match timeout(TURN, child.run_turn(args, &mut seat, version, text, turn))
            .await
            .map_err(|_| Failure::Rejected("interrupted"))?
        {
            Err(Failure::Login | Failure::Rejected("login")) if turn.prompted() => {
                child.interrupt(&args.session_id, turn, "login").await
            }
            Err(Failure::Login | Failure::Rejected("login")) => turn.partial("login"),
            other => other?,
        };
        let login =
            matches!(&outcome, Event::Finished { error: Some(reason), .. } if reason == "login");
        emit(outcome)?;
        active.take();
        if login {
            // Keep the worker and its login wait alive, but never let a process with stale credentials serve another turn. Only new supervisor input may trigger a verified reopen.
            if let Some(child) = native.take() {
                let _ = child.close(false).await;
            }
            pending = rx.recv().await;
            if !matches!(pending, Some(Input::Turn { .. })) {
                return Err(Failure::Protocol);
            }
            deadline = Instant::now() + STARTUP;
        }
    }
}

pub(crate) async fn run(args: Args) -> io::Result<()> {
    let (tx, mut rx) = mpsc::channel(16);
    let (close, stop) = oneshot::channel();
    std::thread::Builder::new().spawn(move || {
        let result = read_input(io::stdin().lock(), &tx);
        let _ = close.send(result);
    })?;
    let mut native = None;
    let mut active = None;
    let result = tokio::select! {
        biased;
        stopped = stop => stopped.map_or(Err(Failure::Protocol), |r| r.map_err(Failure::from)),
        result = serve(&args, &mut rx, &mut native, &mut active) => result,
    };
    // The daemon's stop before the prompt left omp without a turn: nothing to abort and no turn to report.
    let active = active.filter(|turn| result.is_err() || turn.prompted());
    let mut aborted = false;
    if let Some(turn) = &active {
        let error = match result {
            Ok(()) => "interrupted",
            Err(Failure::Login) => "login",
            Err(Failure::Route) => "route",
            Err(Failure::Rejected(why)) => why,
            _ => "failed",
        };
        // An interrupt can land after the last paid tool call. Use the settled native counters if available, otherwise report only observed messages, with no dollar estimate.
        let event = if result.is_ok()
            && let Some(child) = &mut native
        {
            aborted = true;
            child.interrupt(&args.session_id, turn, error).await
        } else {
            turn.partial(error)
        };
        emit(event)?;
    }
    if let Some(native) = native {
        let closed = native
            .close(!aborted && (active.is_some() || result.is_err()))
            .await;
        if result.is_ok() {
            return closed;
        }
        if matches!(result, Err(Failure::Route)) {
            emit(Event::RouteChanged)?;
        }
    } else if matches!(result, Err(Failure::Lost)) {
        emit(Event::Lost)?;
    } else if matches!(result, Err(Failure::Route)) {
        emit(Event::RouteChanged)?;
    } else if matches!(result, Err(Failure::Version)) {
        emit(Event::Unsupported)?;
    } else if matches!(result, Err(Failure::Unlisted)) {
        emit(Event::ModelNotListed)?;
    } else if matches!(result, Err(Failure::Effort)) {
        emit(Event::EffortNotListed)?;
    } else if result.is_err() {
        emit(Event::RegistrationFailed)?;
    }
    result.map_err(|_| invalid())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_an_unpinned_or_truncated_supervisor_turn_and_stops_at_abort() {
        let (tx, mut rx) = mpsc::channel(2);
        for invalid in [
            &b"{\"type\":\"turn\",\"text\":\"missing version\"}\n"[..],
            b"{\"type\":\"turn\",\"version\":1,\"text\":\"private\"}",
            b"{\"type\":\"turn\",\"version\":1,\"text\":\"private\",\"model\":\"override\"}\n",
        ] {
            assert!(read_input(invalid, &tx).is_err());
            assert!(rx.try_recv().is_err());
        }
        let stream = b"{\"type\":\"init\"}\n{\"type\":\"abort\"}\n{\"type\":\"turn\",\"version\":1,\"text\":\"late\"}\n";
        read_input(&stream[..], &tx).unwrap();
        assert!(matches!(rx.try_recv(), Ok(Input::Init)));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn the_review_turns_off_text_tool_calls_and_every_model_switch() {
        let tools = [json!({"name": "get_proposal"})];
        let config = review_config(&tools).unwrap();
        assert_eq!(
            config["tools"]["approval"],
            json!({"get_proposal": "allow"})
        );
        assert_eq!(config["retry"]["modelFallback"], json!(false));
        for value in [
            &config["tools"]["textToolCalls"],
            &config["contextPromotion"]["enabled"],
            &config["providers"]["anthropic"]["serverSideFallback"],
        ] {
            assert_eq!(*value, json!(false));
        }
        assert_eq!(config["providers"]["cacheWarming"], json!("off"));
    }

    #[test]
    fn accepts_the_minimum_omp_and_every_later_release_only() {
        let accepted = |text: &[u8]| parse_version(text).is_some_and(|found| found >= MIN_OMP);
        for later in [
            &b"omp/19.8.2\n"[..],
            b"omp/19.8.3\n",
            b"omp/19.9.0\n",
            b"omp/19.10.0\n",
            b"omp/20.0.0\n",
        ] {
            assert!(accepted(later), "{}", String::from_utf8_lossy(later));
        }
        for refused in [
            &b"omp/19.8.1\n"[..],
            b"omp/19.7.0\n",
            b"omp/19.7.99\n",
            b"omp/18.99.99\n",
            b"omp/19.8.2",
            b"omp/19.8.2\n\n",
            b"omp/19.8.2-beta.1\n",
            b"omp/19.8\n",
            b"omp/19.8.2.1\n",
            b"omp/19..2\n",
            b"omp/+19.8.2\n",
            b"omp/ 19.8.2\n",
            b"omp 19.8.2\n",
            b"19.8.2\n",
            b"omp/19.8.99999999999\n",
            b"",
        ] {
            assert!(!accepted(refused), "{}", String::from_utf8_lossy(refused));
        }
    }
}
