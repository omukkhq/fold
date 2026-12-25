use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use fold_daemon::services::agents::Launcher;
use tempfile::TempDir;

/// A stand-in for `claude -p` in stream-json mode, so no test needs Claude Code. It records its arguments, environment, `nice` value, working directory and every stdin line under `FOLD_FAKE_CLAUDE_DIR`, answers `initialize` and `interrupt` as Claude Code does, replays the fixture `FOLD_FAKE_CLAUDE_TURN` for each user turn, waits after a `can_use_tool` request until fold answers it, and exits when stdin closes. With `FOLD_FAKE_CLAUDE_STUBBORN` set it ignores SIGINT and a closed stdin, so only SIGTERM or SIGKILL ends it. With `FOLD_FAKE_CLAUDE_RESUME_TURN` naming a fixture, a run with `--resume` replays that one for each user turn instead, so a resumed session can go on with the running total of the session. With `FOLD_FAKE_CLAUDE_HOLD` naming a folder, user turn n of a run with `--resume` waits until the file `n` is in that folder and replays the fixture that the file names, or the run's own when the file is empty, so a test can write a line to stdin while a turn is under way. With `FOLD_FAKE_CLAUDE_LOST` naming a fixture, a run with `--resume` answers its first user turn with that fixture and exits with code 1, as Claude Code does for a session it cannot find. With `FOLD_FAKE_CLAUDE_STDERR` set it answers its first user turn by writing a line and that text in red to stderr and exits with code 1, as a process that cannot run does. With `FOLD_FAKE_CLAUDE_WARN` set it writes that text to stderr when it starts and runs on. With `FOLD_FAKE_CLAUDE_REJECT` naming a file that holds the run's account token, the run exits with code 1 once it reads its first line, as Claude Code does on a login the provider refuses. With `FOLD_FAKE_CLAUDE_TOUCH` naming a relative path it creates that empty file in its working directory when it starts, as a tool's shell command with a relative redirect target does. With `FOLD_FAKE_CLAUDE_TOOL_RUN` naming a script that exists, it runs the script after each `tool_use` line it writes and before the next line, as the tool itself would. The result of an interrupted turn reports the session total `FOLD_FAKE_CLAUDE_INTERRUPT_COST` in dollars and `FOLD_FAKE_CLAUDE_INTERRUPT_TOKENS` input tokens, 0 of each by default. With `FOLD_FAKE_CLAUDE_LATE` naming a fixture, it writes that fixture once its stdin closes, as a process that fold let go of can still write. With `FOLD_FAKE_CLAUDE_CHILD` set it starts a background `sleep` first, as a tool's command would, and records its pid; with `FOLD_FAKE_CLAUDE_NOISE` set it writes a line that is not UTF-8 and a line over the supervisor's length cap before each turn. Once its stdin closes it records that. As Claude Code does, it runs one turn at a time and ends each with one result: a user line that it reads while a turn runs, one that has written no result yet, joins that turn and starts none, and an interrupt writes a result only while a turn runs. With `FOLD_FAKE_CLAUDE_GATE` naming a folder, the k-th line `{"type":"fake_wait"}` of a turn's fixture waits until the file `k` is in that folder and then joins the number of user lines that the file names to the turn before it plays on, so the user frame that follows shows them to the model, as Claude Code adds queued lines to the next request of a running turn; with 0 the turn plays on alone, and the lines written meanwhile start the next turn after its result, as lines that come as a turn ends do.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
dir="$FOLD_FAKE_CLAUDE_DIR"
for arg in "$@"; do printf '%s\n' "$arg"; done > "$dir/$$.args"
env > "$dir/$$.env"
nice > "$dir/$$.nice"
pwd > "$dir/$$.cwd"
printf '%s\n' "$$" >> "$dir/started"
if [ -n "$FOLD_FAKE_CLAUDE_TOUCH" ]; then : > "$FOLD_FAKE_CLAUDE_TOUCH"; fi
if [ -n "$FOLD_FAKE_CLAUDE_STUBBORN" ]; then trap '' INT; fi
if [ -n "$FOLD_FAKE_CLAUDE_WARN" ]; then printf '%s\n' "$FOLD_FAKE_CLAUDE_WARN" >&2; fi
if [ -n "$FOLD_FAKE_CLAUDE_CHILD" ]; then
  sleep 300 &
  printf '%s\n' "$!" > "$dir/$$.child"
fi
lost=""
resumed=""
turns=0
open=""
waits=0
turn="$FOLD_FAKE_CLAUDE_TURN"
for arg in "$@"; do
  if [ "$arg" = "--resume" ]; then
    resumed=1
    [ -n "$FOLD_FAKE_CLAUDE_LOST" ] && lost=1
    [ -n "$FOLD_FAKE_CLAUDE_RESUME_TURN" ] && turn="$FOLD_FAKE_CLAUDE_RESUME_TURN"
  fi
done
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$dir/$$.stdin"
  if [ -n "$FOLD_FAKE_CLAUDE_REJECT" ] && [ -s "$FOLD_FAKE_CLAUDE_REJECT" ] && [ "$(cat "$FOLD_FAKE_CLAUDE_REJECT")" = "$CLAUDE_CODE_OAUTH_TOKEN" ]; then
    printf 'Invalid API key\n' >&2
    exit 1
  fi
  id=$(printf '%s' "$line" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
  case "$line" in
    *'"subtype":"initialize"'*)
      printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{}}}\n' "$id" ;;
    *'"subtype":"interrupt"'*)
      printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"still_queued":[]}}}\n' "$id"
      if [ -n "$open" ]; then
        printf '{"type":"result","subtype":"error_during_execution","is_error":true,"num_turns":1,"session_id":"fake","total_cost_usd":%s,"usage":{"input_tokens":%s,"output_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}\n' "${FOLD_FAKE_CLAUDE_INTERRUPT_COST:-0}" "${FOLD_FAKE_CLAUDE_INTERRUPT_TOKENS:-0}"
        open=""
      fi ;;
    *'"type":"user"'*)
      if [ -n "$open" ]; then continue; fi
      if [ -n "$lost" ]; then cat "$FOLD_FAKE_CLAUDE_LOST"; exit 1; fi
      if [ -n "$FOLD_FAKE_CLAUDE_STDERR" ]; then
        printf 'starting\n\033[31m%s\033[0m\n' "$FOLD_FAKE_CLAUDE_STDERR" >&2
        exit 1
      fi
      if [ -n "$FOLD_FAKE_CLAUDE_NOISE" ]; then
        printf '\377\376\n'
        head -c 17000000 /dev/zero | tr '\0' a
        printf '\n'
      fi
      turns=$((turns + 1))
      play="$turn"
      if [ -n "$FOLD_FAKE_CLAUDE_HOLD" ] && [ -n "$resumed" ]; then
        while [ ! -e "$FOLD_FAKE_CLAUDE_HOLD/$turns" ]; do sleep 0.05; done
        if [ -s "$FOLD_FAKE_CLAUDE_HOLD/$turns" ]; then play=$(cat "$FOLD_FAKE_CLAUDE_HOLD/$turns"); fi
      fi
      open=1
      while IFS= read -r out <&3; do
        case "$out" in
          *'"type":"fake_wait"'*)
            waits=$((waits + 1))
            while [ ! -e "$FOLD_FAKE_CLAUDE_GATE/$waits" ]; do sleep 0.05; done
            joins=$(cat "$FOLD_FAKE_CLAUDE_GATE/$waits")
            while [ "${joins:-0}" -gt 0 ]; do
              IFS= read -r joined || exit 0
              printf '%s\n' "$joined" >> "$dir/$$.stdin"
              case "$joined" in *'"type":"user"'*) joins=$((joins - 1)) ;; esac
            done
            continue ;;
          *'"type":"result"'*) open="" ;;
        esac
        printf '%s\n' "$out"
        case "$out" in
          *'"type":"tool_use"'*)
            if [ -n "$FOLD_FAKE_CLAUDE_TOOL_RUN" ] && [ -f "$FOLD_FAKE_CLAUDE_TOOL_RUN" ]; then sh "$FOLD_FAKE_CLAUDE_TOOL_RUN"; fi ;;
        esac
        case "$out" in
          *'"subtype":"can_use_tool"'*)
            while :; do
              IFS= read -r reply || exit 0
              printf '%s\n' "$reply" >> "$dir/$$.stdin"
              case "$reply" in *'"type":"control_response"'*) break ;; esac
            done ;;
        esac
      done 3< "$play" ;;
  esac
done
if [ -n "$FOLD_FAKE_CLAUDE_LATE" ]; then cat "$FOLD_FAKE_CLAUDE_LATE"; fi
: > "$dir/$$.eof"
if [ -n "$FOLD_FAKE_CLAUDE_STUBBORN" ]; then
  while :; do sleep 1; done
fi
exit "${FOLD_FAKE_CLAUDE_EOF_EXIT:-0}"
"#;

/// The recorded fixture a user turn replays.
pub fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/claude")
        .join(format!("{name}.jsonl"))
}

pub struct FakeClaude {
    dir: TempDir,
    pub launcher: Launcher,
}

/// One run of the fake: one worker process.
#[derive(Debug, Clone)]
pub struct Run {
    pub pid: u32,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: String,
    pub stdin: Vec<String>,
}

impl Run {
    /// The value after `flag`.
    pub fn flag(&self, flag: &str) -> Option<&str> {
        let at = self.args.iter().position(|arg| arg == flag)?;
        self.args.get(at + 1).map(String::as_str)
    }

    pub fn has(&self, flag: &str) -> bool {
        self.args.iter().any(|arg| arg == flag)
    }

    pub fn agent(&self) -> &str {
        self.env.get("FOLD_AGENT").map_or("", String::as_str)
    }
}

impl FakeClaude {
    /// Each user turn replays the fixture `turn`, such as `result` (a whole turn, so the worker ends idle) or `init` (a turn that never ends, so it stays working).
    pub fn new(turn: &str) -> Self {
        let dir = TempDir::new().unwrap();
        let program = dir.path().join("claude");
        std::fs::write(&program, FAKE_CLAUDE).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let runs = dir.path().join("runs");
        std::fs::create_dir(&runs).unwrap();
        // The fake never starts the fold server of its MCP configuration, but fold refuses a launch whose fld binary is not there.
        let fold = dir.path().join("fld");
        std::fs::write(&fold, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&fold, std::fs::Permissions::from_mode(0o755)).unwrap();
        let launcher = Launcher {
            claude: program,
            fold: Some(fold),
            env: vec![
                (
                    "FOLD_FAKE_CLAUDE_DIR".to_owned(),
                    runs.to_string_lossy().into_owned(),
                ),
                (
                    "FOLD_FAKE_CLAUDE_TURN".to_owned(),
                    fixture(turn).to_string_lossy().into_owned(),
                ),
            ],
            ..Launcher::default()
        };
        Self { dir, launcher }
    }

    /// Every role's sessions read the role text of `fingerprint` and the tool schemas of this binary, as the launcher of an installed fld gives them.
    #[must_use]
    pub fn with_fingerprint(mut self, fingerprint: &str) -> Self {
        self.launcher.fingerprints = fold_core::roles::Role::ALL
            .into_iter()
            .map(|role| (role, fingerprint.to_owned()))
            .collect();
        self.launcher.tools = fold_daemon::mcp::tool_schema_hashes();
        self
    }

    #[must_use]
    pub fn stubborn(mut self) -> Self {
        self.launcher
            .env
            .push(("FOLD_FAKE_CLAUDE_STUBBORN".to_owned(), "1".to_owned()));
        self
    }

    /// Each user turn of a run with `--resume` replays the fixture `turn` instead, such as `resumed`, whose total goes on from the session's total, as Claude Code's does.
    #[must_use]
    pub fn resuming_with(mut self, turn: &str) -> Self {
        self.launcher.env.push((
            "FOLD_FAKE_CLAUDE_RESUME_TURN".to_owned(),
            fixture(turn).to_string_lossy().into_owned(),
        ));
        self
    }

    /// Every `--resume` finds no session, so fold must start the worker in a new one.
    #[must_use]
    pub fn lost_sessions(mut self) -> Self {
        self.launcher.env.push((
            "FOLD_FAKE_CLAUDE_LOST".to_owned(),
            fixture("error_result").to_string_lossy().into_owned(),
        ));
        self
    }

    /// The result of an interrupted turn reports the session total `dollars` and `tokens` input tokens, as Claude Code's does for a turn that reached the model.
    #[must_use]
    pub fn interrupted_at(mut self, dollars: &str, tokens: u64) -> Self {
        self.launcher.env.push((
            "FOLD_FAKE_CLAUDE_INTERRUPT_COST".to_owned(),
            dollars.to_owned(),
        ));
        self.launcher.env.push((
            "FOLD_FAKE_CLAUDE_INTERRUPT_TOKENS".to_owned(),
            tokens.to_string(),
        ));
        self
    }

    /// The first user turn of each run writes `text` to stderr and exits with code 1.
    #[must_use]
    pub fn failing_with_stderr(mut self, text: &str) -> Self {
        self.launcher
            .env
            .push(("FOLD_FAKE_CLAUDE_STDERR".to_owned(), text.to_owned()));
        self
    }

    /// Each run exits with `code` once its stdin closes, as Claude Code does when fold stops it.
    #[must_use]
    pub fn exiting_on_eof_with(mut self, code: u8) -> Self {
        self.launcher
            .env
            .push(("FOLD_FAKE_CLAUDE_EOF_EXIT".to_owned(), code.to_string()));
        self
    }

    /// Each run writes `text` to stderr when it starts and runs on.
    #[must_use]
    pub fn warning_on_stderr(mut self, text: &str) -> Self {
        self.launcher
            .env
            .push(("FOLD_FAKE_CLAUDE_WARN".to_owned(), text.to_owned()));
        self
    }

    /// A run on the account token that [`FakeClaude::reject_token`] names exits with code 1 once it reads its first line.
    #[must_use]
    pub fn rejecting_tokens(mut self) -> Self {
        let file = self.dir.path().join("reject");
        self.launcher.env.push((
            "FOLD_FAKE_CLAUDE_REJECT".to_owned(),
            file.to_string_lossy().into_owned(),
        ));
        self
    }

    /// Makes later runs on `token` fail as a refused login, or none with `None`.
    pub fn reject_token(&self, token: Option<&str>) {
        let file = self.dir.path().join("reject");
        match token {
            Some(token) => std::fs::write(file, token).unwrap(),
            None => std::fs::write(file, "").unwrap(),
        }
    }

    /// Each user turn of a run with `--resume` waits for [`FakeClaude::release`].
    #[must_use]
    pub fn holding_resumed_turns(mut self) -> Self {
        let hold = self.dir.path().join("hold");
        std::fs::create_dir(&hold).unwrap();
        self.launcher.env.push((
            "FOLD_FAKE_CLAUDE_HOLD".to_owned(),
            hold.to_string_lossy().into_owned(),
        ));
        self
    }

    /// Each run writes the fixture `turn` after its stdin closes, such as `late_frames`, a permission request and a result.
    #[must_use]
    pub fn late_with(mut self, turn: &str) -> Self {
        self.launcher.env.push((
            "FOLD_FAKE_CLAUDE_LATE".to_owned(),
            fixture(turn).to_string_lossy().into_owned(),
        ));
        self
    }

    /// Each `{"type":"fake_wait"}` line of a turn's fixture waits for [`FakeClaude::open_wait`].
    #[must_use]
    pub fn waiting_at_gates(mut self) -> Self {
        let gate = self.dir.path().join("gate");
        std::fs::create_dir(&gate).unwrap();
        self.launcher.env.push((
            "FOLD_FAKE_CLAUDE_GATE".to_owned(),
            gate.to_string_lossy().into_owned(),
        ));
        self
    }

    /// Lets the `k`-th wait of each gated run go on, after it has joined the next `joins` user lines to its turn.
    pub fn open_wait(&self, k: u32, joins: u32) {
        let gate = self.dir.path().join("gate");
        let partial = gate.join(format!(".{k}"));
        std::fs::write(&partial, joins.to_string()).unwrap();
        std::fs::rename(partial, gate.join(k.to_string())).unwrap();
    }

    /// Lets user turn `n` of each held run go on, replaying the fixture `turn`, or the run's own one when `turn` is `None`.
    pub fn release(&self, n: u32, turn: Option<&str>) {
        let hold = self.dir.path().join("hold");
        let content = turn
            .map(|name| fixture(name).to_string_lossy().into_owned())
            .unwrap_or_default();
        let partial = hold.join(format!(".{n}"));
        std::fs::write(&partial, content).unwrap();
        std::fs::rename(partial, hold.join(n.to_string())).unwrap();
    }

    /// Each run creates the empty file `name`, a relative path, in its working directory when it starts.
    #[must_use]
    pub fn writing_relative(mut self, name: &str) -> Self {
        self.launcher
            .env
            .push(("FOLD_FAKE_CLAUDE_TOUCH".to_owned(), name.to_owned()));
        self
    }

    /// Claude Code keeps its own files, the transcripts among them, in `dir`.
    #[must_use]
    pub fn with_config_dir(mut self, dir: &Path) -> Self {
        self.launcher.env.push((
            "CLAUDE_CONFIG_DIR".to_owned(),
            dir.to_string_lossy().into_owned(),
        ));
        self
    }

    /// Each tool call a turn replays runs the shell script that [`FakeClaude::set_tool_script`] writes, while the call runs.
    #[must_use]
    pub fn running_tool_scripts(mut self) -> Self {
        let script = self.dir.path().join("tool.sh");
        self.launcher.env.push((
            "FOLD_FAKE_CLAUDE_TOOL_RUN".to_owned(),
            script.to_string_lossy().into_owned(),
        ));
        self
    }

    /// The shell script each tool call runs from now on.
    pub fn set_tool_script(&self, script: &str) {
        let path = self.dir.path().join("tool.sh");
        let partial = self.dir.path().join(".tool.sh");
        std::fs::write(&partial, script).unwrap();
        std::fs::rename(partial, path).unwrap();
    }

    /// Each run starts a background child of its own.
    #[must_use]
    pub fn with_child(mut self) -> Self {
        self.launcher
            .env
            .push(("FOLD_FAKE_CLAUDE_CHILD".to_owned(), "1".to_owned()));
        self
    }

    /// Each turn starts with a line that is not UTF-8 and a line over the supervisor's length cap.
    #[must_use]
    pub fn noisy(mut self) -> Self {
        self.launcher
            .env
            .push(("FOLD_FAKE_CLAUDE_NOISE".to_owned(), "1".to_owned()));
        self
    }

    /// The pid of the background child `run` started, once it has recorded it.
    pub fn child_of(&self, run: &Run) -> Option<u32> {
        let path = self
            .dir
            .path()
            .join("runs")
            .join(format!("{}.child", run.pid));
        std::fs::read_to_string(path).ok()?.trim().parse().ok()
    }

    /// The `nice` value `run` started with.
    pub fn nice_of(&self, run: &Run) -> i32 {
        let path = self
            .dir
            .path()
            .join("runs")
            .join(format!("{}.nice", run.pid));
        std::fs::read_to_string(path)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    /// Whether `run` has seen its stdin close.
    pub fn saw_eof(&self, run: &Run) -> bool {
        self.dir
            .path()
            .join("runs")
            .join(format!("{}.eof", run.pid))
            .exists()
    }

    /// Every run so far, in the order they started, as far as each has written its files. Each run appends its process id to the file `started`, because the ids give no order: after the highest one the system starts again at a low one.
    pub fn runs(&self) -> Vec<Run> {
        let dir = self.dir.path().join("runs");
        let started = std::fs::read_to_string(dir.join("started")).unwrap_or_default();
        started
            .lines()
            .map(|line| {
                let pid: u32 = line.parse().unwrap();
                let read = |ext: &str| {
                    std::fs::read_to_string(dir.join(format!("{pid}.{ext}"))).unwrap_or_default()
                };
                Run {
                    pid,
                    args: read("args").lines().map(str::to_owned).collect(),
                    env: read("env")
                        .lines()
                        .filter_map(|line| line.split_once('='))
                        .map(|(key, value)| (key.to_owned(), value.to_owned()))
                        .collect(),
                    cwd: read("cwd").trim_end().to_owned(),
                    stdin: read("stdin").lines().map(str::to_owned).collect(),
                }
            })
            .collect()
    }

    /// The runs of one worker agent.
    pub fn runs_of(&self, agent: &str) -> Vec<Run> {
        self.runs()
            .into_iter()
            .filter(|run| run.agent() == agent)
            .collect()
    }
}
