use std::io::{self, BufRead, Read};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use fold_core::accounts::AccountName;
use fold_core::effort::Effort;
use fold_core::roles::Role;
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

mod files;
mod fold_tools;
mod prompt;
mod review;
mod rpc;
mod shell;
mod stderr_log;
mod worker;

pub(crate) use prompt::skill_body;

const STARTUP: Duration = Duration::from_secs(24);
/// The most of its own time the model of a reviewer's turn may take. The time of its tool calls does not count, since each call has a limit of its own, such as a checkout that waits for its setup or a test run in its shell. The turn of a task worker, a lead or the supervised main has no limit of its own.
const TURN: Duration = Duration::from_secs(15 * 60);
/// The longest turn of a reviewer, its tool calls included, so even a turn that calls its slow tools again and again ends.
const TURN_MOST: Duration = Duration::from_secs(2 * 60 * 60);
/// The most tool calls one process of a reviewer answers.
const REVIEW_CALLS: usize = 1024;
/// The most tool calls one process of a task worker, a lead or the supervised main answers, enough for a long build or a long watch in one session.
const WORKER_CALLS: usize = 1 << 20;
const DRAIN: Duration = Duration::from_secs(2);

/// The role an omp worker serves, with that role's tools. A seat brings the system prompt, the tools and the text of each turn; the process, login, route and usage around them are the same for every seat.
enum Seat {
    Reviewer(Box<review::Tools>),
    /// The tools of a task worker, a lead or the supervised main and the file of its system prompt.
    Worker(Box<worker::Tools>, PathBuf),
}

/// The seat the daemon names on the command line.
#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum SeatKind {
    Reviewer,
    TaskWorker,
    AreaLead,
    ReviewLead,
    /// The supervised main, which fold starts; the user's own interactive main session stays Claude Code.
    Main,
}

impl SeatKind {
    /// The role of a seat that works with fold, file and shell tools; `None` for the reviewer.
    fn worker_role(self) -> Option<Role> {
        match self {
            Self::Reviewer => None,
            Self::TaskWorker => Some(Role::TaskWorker),
            Self::AreaLead => Some(Role::AreaLead),
            Self::ReviewLead => Some(Role::ReviewLead),
            Self::Main => Some(Role::Main),
        }
    }
}

impl Seat {
    async fn connect(args: &Args) -> Result<Self, fold_tools::Error> {
        match (args.seat.worker_role(), &args.proposal, args.version) {
            (None, Some(proposal), Some(version)) => {
                let shell = review::Shell {
                    run_tag: &args.run_tag,
                    deny: &args.deny_commands,
                };
                review::Tools::connect(&args.agent, &args.session_id, proposal, version, shell)
                    .await
                    .map(|tools| Self::Reviewer(Box::new(tools)))
            }
            (Some(role), None, None) => {
                let Some(launch_prompt) = &args.launch_prompt else {
                    return Err(fold_tools::Error);
                };
                let launch = worker::Launch {
                    role,
                    agent: &args.agent,
                    run_tag: &args.run_tag,
                    launch_prompt,
                    deny: &args.deny_commands,
                };
                let (tools, prompt) = worker::Tools::connect(launch).await?;
                Ok(Self::Worker(Box::new(tools), prompt))
            }
            _ => Err(fold_tools::Error),
        }
    }

    /// The options that give omp the seat's system prompt.
    fn prompt(&self) -> [std::ffi::OsString; 2] {
        match self {
            Self::Reviewer(tools) => ["--system-prompt".into(), tools.system_prompt().into()],
            Self::Worker(_, file) => ["--append-system-prompt".into(), file.clone().into()],
        }
    }

    fn definitions(&self) -> Vec<serde_json::Value> {
        match self {
            Self::Reviewer(tools) => tools.definitions(),
            Self::Worker(tools, _) => tools.definitions(),
        }
    }

    /// Whether the call with `args` acts for the worker, so its login is checked before the call too.
    fn writes(&self, name: &str, args: &serde_json::Value) -> bool {
        match self {
            Self::Reviewer(_) => review::writes(name),
            Self::Worker(tools, _) => worker::writes(tools.role(), name, args),
        }
    }

    async fn call(
        &mut self,
        name: &str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, fold_tools::Error> {
        match self {
            Self::Reviewer(tools) => tools.call(name, args).await,
            Self::Worker(tools, _) => tools.call(name, args).await,
        }
    }

    /// Refreshes the seat's authority for the turn of `version`, which only a reviewer's turn carries.
    async fn recheck(&mut self, version: Option<u32>) -> Result<(), fold_tools::Error> {
        match (self, version) {
            (Self::Reviewer(tools), Some(version)) => tools.recheck(version).await,
            (Self::Worker(..), None) => Ok(()),
            _ => Err(fold_tools::Error),
        }
    }

    /// The prompt of the supervisor's turn. A message that starts with a slash must never execute a native command.
    fn message(&self, args: &Args, version: Option<u32>, text: &str) -> String {
        match self {
            Self::Reviewer(_) => format!(
                "fold review: {} version {}.\n{text}",
                args.proposal.as_deref().unwrap_or_default(),
                version.unwrap_or_default()
            ),
            Self::Worker(..) => format!("fold:\n{text}"),
        }
    }

    /// Whether the turn reached the end the seat needs, such as a review's verdict or a question to the humans. The turn of a task worker, a lead or the supervised main ends where it ends it.
    fn completed(&self) -> bool {
        match self {
            Self::Reviewer(tools) => tools.completed(),
            Self::Worker(..) => true,
        }
    }

    /// The reason to keep a settled turn going once, with the body that marks its messages delivered: the unread messages of a task worker, a lead or the supervised main, as Claude Code's Stop hook finds them; a reviewer's turn ends at its verdict or question.
    async fn unread(&self) -> Option<(String, Option<serde_json::Value>)> {
        match self {
            Self::Reviewer(_) => None,
            Self::Worker(tools, _) => tools.unread().await,
        }
    }

    async fn delivered(&self, body: serde_json::Value) {
        if let Self::Worker(tools, _) = self {
            tools.delivered(body).await;
        }
    }

    /// The clock of a new turn of the seat.
    fn turn_clock(&self) -> TurnClock {
        match self {
            Self::Reviewer(_) => TurnClock::new(Instant::now(), TURN, TURN_MOST),
            Self::Worker(..) => TurnClock::new(Instant::now(), Duration::MAX, Duration::MAX),
        }
    }

    fn calls(&self) -> usize {
        match self {
            Self::Reviewer(_) => REVIEW_CALLS,
            Self::Worker(..) => WORKER_CALLS,
        }
    }
}

#[derive(clap::Args)]
pub(crate) struct Args {
    #[arg(long, value_enum)]
    seat: SeatKind,
    #[arg(long)]
    agent: String,
    /// The reviewer's proposal
    #[arg(long, required_if_eq("seat", "reviewer"))]
    proposal: Option<String>,
    /// The reviewer's version of the proposal
    #[arg(long, required_if_eq("seat", "reviewer"))]
    version: Option<u32>,
    /// The tag of this process of the worker, unique on the host, which every shell command of the worker carries as `FOLD_WORKER_RUN`
    #[arg(long)]
    run_tag: String,
    /// The file of the role's prompt, which the daemon composed for this launch
    #[arg(long, required_if_eq_any([("seat", "task-worker"), ("seat", "area-lead"), ("seat", "review-lead"), ("seat", "main")]))]
    launch_prompt: Option<PathBuf>,
    /// A `Bash(...)` rule of the role's denied commands; repeated
    #[arg(long = "deny-command")]
    deny_commands: Vec<String>,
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
    /// The thinking level the worker runs at; the model must list it
    #[arg(long, value_parser = parse_effort)]
    effort: Option<Effort>,
    /// The thinking level the worker runs at without `--effort` when the model lists it; a model that does not list it runs at omp's own default
    #[arg(long, value_parser = parse_effort, conflicts_with = "effort")]
    default_effort: Option<Effort>,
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
    Turn {
        text: String,
        /// The reviewer's version, which only a reviewer's turn carries.
        #[serde(default)]
        version: Option<u32>,
    },
    Abort,
    Close,
}

fn invalid() -> io::Error {
    io::Error::other("invalid omp worker transport")
}

/// A dedicated thread can stop with the process while stdin remains open; a blocked Tokio stdin read would keep runtime shutdown waiting for the daemon. A full queue is fatal, never a reason to block an abort behind a turn. A reviewer's turn must carry its version, and the turn of every other seat none.
fn read_input(
    mut reader: impl BufRead,
    tx: &mpsc::Sender<Input>,
    seat: SeatKind,
) -> io::Result<()> {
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
            Input::Turn { version, .. } if version.is_some() != (seat == SeatKind::Reviewer) => {
                return Err(invalid());
            }
            command => tx.try_send(command).map_err(|_| invalid())?,
        }
    }
}

impl Args {
    /// The worker's own folder below the project folder, which is the adapter's working directory.
    fn worker_dir(&self) -> Result<PathBuf> {
        let agent = fold_core::AgentName::parse(&self.agent).map_err(|_| Failure::Protocol)?;
        let root = std::env::current_dir()?;
        Ok(fold_core::ProjectPaths::new(&root).worker_dir(&agent))
    }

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
pub(crate) fn parse_version(bytes: &[u8]) -> Option<(u32, u32, u32)> {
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
    /// The model's context window that omp's catalog lists, which each turn reports for the hand-off point.
    window: Option<u64>,
}

/// The effort a launch runs at: the one fold set, else `default` when the model lists it, else none, so omp's own default applies.
fn effective_effort<S: AsRef<str>>(
    set: Option<Effort>,
    default: Option<Effort>,
    levels: &[S],
) -> Option<Effort> {
    set.or_else(|| default.filter(|effort| effort.listed(levels)))
}

/// Whether the login's own catalog lists the model, whether omp knows its price, the model's context window there and the thinking levels it lists. A model omp does not list never starts, and neither does one that does not list the effort: omp would run it at another level.
async fn listed(
    binding: &Binding,
    model: &str,
    effort: Option<Effort>,
) -> Result<(bool, Option<u64>, Vec<String>)> {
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
    Ok((
        found.priced(),
        found.context_window.filter(|window| *window > 0),
        found.thinking.clone(),
    ))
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
        let (priced, window, levels) = listed(&binding, &model, route.effort()).await?;
        let route = route.clone().with_effort(effective_effort(
            route.effort(),
            args.default_effort,
            &levels,
        ));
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
            ])
            .args(seat.prompt())
            .arg("--config")
            .arg(cwd.join("review.yml"))
            .arg("--session-dir")
            .arg(&sessions)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        if let Some(stderr) = child.stderr.take() {
            stderr_log::keep(stderr, args.worker_dir()?);
        }
        let reader = BufReader::new(child.stdout.take().ok_or(Failure::Protocol)?);
        let mut rpc = Rpc::new(
            reader,
            child.stdin.take().ok_or(Failure::Protocol)?,
            binding.rpc_identity,
            route.clone(),
            seat.calls(),
        );
        let usage = rpc
            .register(&sessions, &args.session_id, resume, definitions)
            .await?;
        Ok(Self {
            rpc,
            child,
            usage,
            priced,
            window,
        })
    }

    /// `event` with the model's context window, and without a cost when omp knows no price for the model.
    fn priced(&self, mut event: Event) -> Event {
        if let Event::Finished {
            context_window,
            total_usd,
            baseline_usd,
            ..
        } = &mut event
        {
            *context_window = self.window;
            if !self.priced {
                *total_usd = None;
                *baseline_usd = None;
            }
        }
        event
    }

    /// The turn as its responses reported it, on top of the session's total as the turn began, for a turn that ends without settled counters.
    fn partial(&self, turn: &Turn, error: &str) -> Event {
        self.priced(turn.partial(Some(&self.usage), error))
    }

    async fn dispatch(
        &mut self,
        args: &Args,
        seat: &mut Seat,
        turn: &mut Turn,
        clock: &TurnClock,
    ) -> Result<()> {
        loop {
            let Some(request) = turn.request() else {
                if self.rpc.receive(turn).await? {
                    return Ok(());
                }
                continue;
            };
            // Serialize tool authority even for a parallel batch. Keep draining events during MCP, so a cancellation drops the pending call and never dispatches a queued verdict.
            let writing = seat.writes(&request.name, &request.arguments);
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
            clock.call_started(Instant::now());
            let result = loop {
                tokio::select! {
                    biased;
                    frame = self.rpc.receive(turn) => if frame? || turn.error.is_some() {
                        return Err(Failure::Rejected("interrupted"));
                    },
                    result = &mut call => break result,
                }
            };
            clock.call_ended(Instant::now());
            let result = result?;
            self.rpc.reply(turn, request.id, result).await?;
            turn.replied(&request.call)?;
        }
    }

    async fn run_turn(
        &mut self,
        args: &Args,
        seat: &mut Seat,
        version: Option<u32>,
        text: String,
        turn: &mut Turn,
        clock: &TurnClock,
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
        self.dispatch(args, seat, turn, clock).await?;
        // Messages that came during the turn keep it going once, as Claude Code's Stop hook keeps a turn going at most once; the daemon sees one turn.
        if turn.error.is_none()
            && let Some((reason, carried)) = seat.unread().await
        {
            let mut next = self
                .rpc
                .prompt(seat.message(args, version, &reason))
                .await?;
            next.continues(turn);
            *turn = next;
            if let Some(body) = carried {
                seat.delivered(body).await;
            }
            self.dispatch(args, seat, turn, clock).await?;
        }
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
            _ => self.partial(turn, reason),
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
                    emit(Turn::default().partial(None, "login"))?;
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
        let clock = seat.turn_clock();
        let outcome = match clock
            .within(child.run_turn(args, &mut seat, version, text, turn, &clock))
            .await
            .ok_or(Failure::Rejected("interrupted"))?
        {
            Err(Failure::Login | Failure::Rejected("login")) if turn.prompted() => {
                child.interrupt(&args.session_id, turn, "login").await
            }
            Err(Failure::Login | Failure::Rejected("login")) => child.partial(turn, "login"),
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

/// The time limits of one turn: the model's own time, which a tool call does not use, and the whole turn.
struct TurnClock {
    start: Instant,
    model: Duration,
    most: Duration,
    calls: std::sync::Mutex<Calls>,
}

#[derive(Default)]
struct Calls {
    /// The time of the tool calls that ended.
    ended: Duration,
    /// When the tool call that runs now started.
    running: Option<Instant>,
}

impl TurnClock {
    fn new(start: Instant, model: Duration, most: Duration) -> Self {
        Self {
            start,
            model,
            most,
            calls: std::sync::Mutex::default(),
        }
    }

    fn call_started(&self, now: Instant) {
        if let Ok(mut calls) = self.calls.lock() {
            calls.running = Some(now);
        }
    }

    fn call_ended(&self, now: Instant) {
        if let Ok(mut calls) = self.calls.lock()
            && let Some(started) = calls.running.take()
        {
            calls.ended += now.saturating_duration_since(started);
        }
    }

    /// When the turn ends at the latest, seen at `now`: once the model used its own time, or once the whole turn took the most it may; `None` without a limit. A tool call that runs moves the model's end on with the time it takes.
    fn deadline(&self, now: Instant) -> Option<Instant> {
        let calls = self.calls.lock().ok()?;
        let running = calls.running.map_or(Duration::ZERO, |started| {
            now.saturating_duration_since(started)
        });
        let model = self
            .model
            .checked_add(calls.ended)
            .and_then(|limit| limit.checked_add(running))
            .unwrap_or(Duration::MAX);
        self.start.checked_add(model.min(self.most))
    }

    /// The output of `turn`, or `None` when the turn passed its deadline first. While a tool call runs, the deadline moves on with it, so the clock looks again at most once a second.
    async fn within<T>(&self, turn: impl Future<Output = T>) -> Option<T> {
        tokio::pin!(turn);
        loop {
            let Some(deadline) = self.deadline(Instant::now()) else {
                return Some(turn.await);
            };
            let wake = deadline.max(Instant::now() + Duration::from_secs(1));
            tokio::select! {
                output = &mut turn => return Some(output),
                () = tokio::time::sleep_until(wake) => {
                    if self.deadline(Instant::now()).is_some_and(|end| end <= Instant::now()) {
                        return None;
                    }
                }
            }
        }
    }
}

pub(crate) async fn run(args: Args) -> io::Result<()> {
    // Before any child starts, so no shell command inherits a descriptor of the process that started the adapter.
    fold_cli::shell_run::close_inherited_on_exec();
    omp::pin_program();
    let result = supervise(&args).await;
    // Nothing that the worker's commands started outlives it, also what cleared its environment and came back to this process.
    let tag = args.run_tag.clone();
    let _ = tokio::task::spawn_blocking(move || fold_cli::shell_run::end_run(&tag)).await;
    result
}

async fn supervise(args: &Args) -> io::Result<()> {
    // The turn of a task worker, a lead or the supervised main can run long, and each notice that comes meanwhile waits as a turn of its own.
    let queue = if args.seat == SeatKind::Reviewer {
        16
    } else {
        1024
    };
    let (tx, mut rx) = mpsc::channel(queue);
    let (close, stop) = oneshot::channel();
    let seat = args.seat;
    std::thread::Builder::new().spawn(move || {
        let result = read_input(io::stdin().lock(), &tx, seat);
        let _ = close.send(result);
    })?;
    let mut native = None;
    let mut active = None;
    let result = tokio::select! {
        biased;
        stopped = stop => stopped.map_or(Err(Failure::Protocol), |r| r.map_err(Failure::from)),
        result = serve(args, &mut rx, &mut native, &mut active) => result,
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
        // An interrupt can land after the last paid tool call. Use the settled native counters if available, otherwise report the responses the turn saw, a refused one included: their tokens, and their cost when each of them gave one.
        let event = if result.is_ok()
            && let Some(child) = &mut native
        {
            aborted = true;
            child.interrupt(&args.session_id, turn, error).await
        } else if let Some(child) = &native {
            child.partial(turn, error)
        } else {
            turn.partial(None, error)
        };
        emit(event)?;
    }
    if matches!(result, Err(Failure::Protocol))
        && let Some(child) = &native
    {
        let (frame, tool) = child.rpc.last_frame();
        emit(Event::ProtocolFailed { frame, tool })?;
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
    fn a_worker_without_an_effort_runs_at_folds_default_only_when_its_model_lists_it() {
        let codex = ["low", "medium", "high", "xhigh", "max"];
        let none: [&str; 0] = [];
        assert_eq!(
            effective_effort(None, Some(Effort::OMP_DEFAULT), &codex),
            Some(Effort::Medium)
        );
        assert_eq!(
            effective_effort(Some(Effort::Low), Some(Effort::OMP_DEFAULT), &codex),
            Some(Effort::Low)
        );
        assert_eq!(
            effective_effort(None, Some(Effort::OMP_DEFAULT), &none),
            None,
            "a model without levels runs at omp's own default"
        );
        assert_eq!(effective_effort(None, None, &codex), None);
    }

    #[test]
    fn rejects_an_unpinned_or_truncated_supervisor_turn_and_stops_at_abort() {
        let (tx, mut rx) = mpsc::channel(2);
        for invalid in [
            &b"{\"type\":\"turn\",\"text\":\"missing version\"}\n"[..],
            b"{\"type\":\"turn\",\"version\":1,\"text\":\"private\"}",
            b"{\"type\":\"turn\",\"version\":1,\"text\":\"private\",\"model\":\"override\"}\n",
        ] {
            assert!(read_input(invalid, &tx, SeatKind::Reviewer).is_err());
            assert!(rx.try_recv().is_err());
        }
        let stream = b"{\"type\":\"init\"}\n{\"type\":\"abort\"}\n{\"type\":\"turn\",\"version\":1,\"text\":\"late\"}\n";
        read_input(&stream[..], &tx, SeatKind::Reviewer).unwrap();
        assert!(matches!(rx.try_recv(), Ok(Input::Init)));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn the_turn_of_a_task_worker_or_a_lead_carries_no_version() {
        for seat in [
            SeatKind::TaskWorker,
            SeatKind::AreaLead,
            SeatKind::ReviewLead,
            SeatKind::Main,
        ] {
            let (tx, mut rx) = mpsc::channel(2);
            let pinned = b"{\"type\":\"turn\",\"version\":1,\"text\":\"build\"}\n";
            assert!(read_input(&pinned[..], &tx, seat).is_err());
            assert!(rx.try_recv().is_err());
            let stream = b"{\"type\":\"init\"}\n{\"type\":\"turn\",\"text\":\"build\"}\n";
            read_input(&stream[..], &tx, seat).unwrap();
            assert!(matches!(rx.try_recv(), Ok(Input::Init)));
            assert!(matches!(
                rx.try_recv(),
                Ok(Input::Turn { version: None, .. })
            ));
        }
    }

    #[test]
    fn a_reviewers_tool_calls_do_not_use_the_models_time_but_the_whole_turn_has_its_limit() {
        let start = Instant::now();
        let minutes = |n: u64| Duration::from_secs(n * 60);
        let clock = TurnClock::new(start, minutes(15), minutes(120));
        assert_eq!(clock.deadline(start), Some(start + minutes(15)));
        // A checkout that waits ten minutes for its setup.
        clock.call_started(start + minutes(5));
        assert_eq!(
            clock.deadline(start + minutes(14)),
            Some(start + minutes(24))
        );
        clock.call_ended(start + minutes(15));
        assert_eq!(
            clock.deadline(start + minutes(16)),
            Some(start + minutes(25))
        );
        // A test run that ends after the model's own time would have ended.
        clock.call_started(start + minutes(20));
        clock.call_ended(start + minutes(30));
        assert_eq!(
            clock.deadline(start + minutes(30)),
            Some(start + minutes(35))
        );
        // Tool calls without end still end with the whole turn.
        clock.call_started(start + minutes(31));
        assert_eq!(
            clock.deadline(start + minutes(200)),
            Some(start + minutes(120))
        );
        let unlimited = TurnClock::new(start, Duration::MAX, Duration::MAX);
        assert_eq!(unlimited.deadline(start + minutes(5)), None);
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
