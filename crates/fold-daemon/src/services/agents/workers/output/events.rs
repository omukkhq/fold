use fold_core::recovery::TurnStop;
use fold_core::stall::CallKind;
use fold_core::turn_waits::TurnWait;
use fold_store::agents::TurnTotals;
use serde_json::{Value, json};

/// The public part of a worker's output never includes a tool's input, its result or the worker's text.
#[derive(Debug, PartialEq, Eq)]
pub struct Step {
    pub kind: &'static str,
    pub tool: Option<String>,
    pub text_length: Option<usize>,
}

impl Step {
    pub(super) fn kind(kind: &'static str) -> Self {
        Self {
            kind,
            tool: None,
            text_length: None,
        }
    }

    pub fn data(&self, agent: &str) -> Value {
        let mut data = json!({"agent": agent, "step": self.kind});
        if let Some(tool) = &self.tool {
            data["tool"] = json!(tool);
        }
        if let Some(length) = self.text_length {
            data["text_length"] = json!(length);
        }
        data
    }
}

/// Nested calls can write files, but only the worker's own calls can hold its turn open for the stall rule.
#[derive(Debug, PartialEq, Eq)]
pub enum Activity {
    Output,
    Tools { nested: bool, calls: Vec<ToolEvent> },
    Settled,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ToolEvent {
    Opened {
        id: String,
        kind: CallKind,
        may_write: bool,
    },
    Closed {
        id: String,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum RowChange {
    None,
    RegistrationFailed,
    /// Claude Code reported another permission mode than the one fold starts it with, so its edits would wait for a person instead of running.
    PermissionMode,
    /// The omp on the host is older than the oldest supported release.
    Unsupported,
    /// omp lists no such model for the bound login.
    ModelNotListed,
    /// The model of an omp process does not run at the launch's effort.
    EffortNotListed,
    /// An omp process found its model's destination changed since the assignment's first launch.
    RouteChanged,
    /// The adapter of an omp process refused what omp sent, with the row's text that names the last frame and its tool.
    ProtocolFailed(String),
    /// An omp process registered and reported where its model's requests go.
    Destination {
        api: String,
        base_url: String,
    },
    TurnStarted {
        model: Option<String>,
    },
    /// A model answered a request with this many tokens in its context.
    Context {
        tokens: u64,
        model: Option<String>,
    },
    TurnEnded {
        /// The cost is cumulative for the session, the tokens are this turn's alone.
        totals: Box<TurnTotals>,
        /// The context window of each model the process used, by model name.
        windows: Vec<(String, u64)>,
        error: Option<Box<TurnError>>,
        /// The context of the turn's latest request, for a runtime that reports it only at the turn's end.
        context: Option<u64>,
        /// The context of the turn's first request, which such a runtime reports with it: what the session held as the turn began.
        opening: Option<u64>,
    },
}

/// The bounded error text belongs only on the worker's row, never in an event or log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnError {
    pub text: String,
    pub reached_model: bool,
    pub wait: Option<TurnWait>,
    /// A cause that no timed retry passes, which only a person ends. A turn with a wait has none.
    pub stop: Option<TurnStop>,
}
