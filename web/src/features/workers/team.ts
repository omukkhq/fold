import type { AgentView } from "@/api/agents";
import type { BoardCard, BoardLabel } from "@/api/board";
import type { ReviewBatch } from "@/api/reviews";
import type {
  ApplyRoleSettingsBody,
  AreaEntry,
  PreviousSession,
  RoleEntry,
  WorkerList,
  WorkerProcess,
  WorkerQuestion,
  WorkerRole,
  WorkerState,
} from "@/api/workers";
import {
  loginUsed,
  roleAccount,
  runtimeNames,
} from "@/features/settings/accountModel";
import { blockedRole, destination } from "@/features/settings/agentModel";
import type { WorkerSteps } from "@/live/apply";
import type { TeamFilter } from "./search";
import { type SessionView, sessionView } from "./session";
import { waitWords } from "@/live/turnWaits";

/** The look of a state pill; each tone has its soft fill, dot and text colour. */
export type PillTone =
  | "working"
  | "stopping"
  | "idle"
  | "failed"
  | "starting"
  | "stopped"
  | "ready"
  | "paused";

export interface PillSpec {
  fill: string;
  dot: string;
  text: string;
}

const PILLS: Record<PillTone, PillSpec> = {
  working: {
    fill: "bg-accent-soft",
    dot: "bg-accent",
    text: "text-accent",
  },
  stopping: {
    fill: "bg-fill",
    dot: "bg-text-2",
    text: "text-text",
  },
  idle: { fill: "bg-fill", dot: "bg-presence-idle", text: "text-text" },
  failed: { fill: "bg-bad-soft", dot: "bg-bad", text: "text-bad" },
  starting: {
    fill: "bg-fill",
    dot: "bg-text-2",
    text: "text-text",
  },
  stopped: {
    fill: "bg-fill",
    dot: "bg-presence-offline",
    text: "text-text",
  },
  ready: { fill: "bg-ok-soft", dot: "bg-ok", text: "text-ok" },
  paused: { fill: "bg-warn-soft", dot: "bg-warn", text: "text-text" },
};

export function pillSpec(tone: PillTone): PillSpec {
  return PILLS[tone];
}

export interface StatePill {
  label: string;
  tone: PillTone;
}

/** A worker's process state is its pill: the word is the state's own, the tone its colour. */
export function workerPill(state: WorkerState): StatePill {
  return { label: state, tone: state };
}

/** The project pause holds even if the account for the next start changes. */
export function isPausedWorker(state: WorkerState, paused: boolean): boolean {
  return (
    paused && (state === "working" || state === "idle" || state === "starting")
  );
}

const PAUSED_PILL: StatePill = { label: "paused", tone: "paused" };

/** An idle worker whose turn waits for the network, a usage limit or a working login, which fold runs again itself: neutral, as idle. */
const WAITING_PILL: StatePill = { label: "waiting", tone: "idle" };

/** A parked worker waits for its lead's go in the neutral tone of a stop: nobody else needs to act. */
const PARKED_PILL: StatePill = { label: "parked", tone: "stopped" };

/** A failed worker whose work went on without it reads as ended, in the neutral tone of a stop: nobody needs to act. */
const ENDED_PILL: StatePill = { label: "ended", tone: "stopped" };

/** `waits for @web-lead's go: my go after the T-288 migration`, the step of a parked worker. */
export function parkedStep(
  parked: NonNullable<WorkerProcess["parked"]>,
): string {
  return `waits for @${parked.by}'s go: ${parked.wait_for}`;
}

/** The interactive main agent has no process fold runs; its pill is the agent's presence. */
export function mainPill(presence: AgentView["presence"]): StatePill {
  switch (presence) {
    case "active":
      return { label: "active", tone: "working" };
    case "idle":
      return { label: "idle", tone: "idle" };
    default:
      return { label: "offline", tone: "stopped" };
  }
}

const ROLE_NAMES: Record<WorkerRole, string> = {
  area_lead: "Area lead",
  review_lead: "Review lead",
  task_worker: "Task worker",
  reviewer: "Reviewer",
  main: "Main agent",
};

export function roleName(role: WorkerRole): string {
  return ROLE_NAMES[role];
}

/** The agent of an actor such as `web-lead/sub`: its first segment. */
export function actorAgent(actor: string): string {
  const slash = actor.indexOf("/");
  return slash === -1 ? actor : actor.slice(0, slash);
}

/** An area's task label with its colour; a label the board does not know yet is drawn in stone. */
export function areaLabel(
  areas: readonly AreaEntry[],
  labels: readonly BoardLabel[],
  name: string,
): BoardLabel | null {
  const area = areas.find((a) => a.name === name);
  if (!area) return null;
  return (
    labels.find((l) => l.name === area.label) ?? {
      name: area.label,
      color: "stone",
    }
  );
}

function plural(count: number, noun: string): string {
  return `${String(count)} ${noun}${count === 1 ? "" : "s"}`;
}

/** What a row is bound to: a person, a count, or ids that link to a batch. */
export type Bound =
  | { kind: "person"; name: string }
  | { kind: "text"; text: string }
  | { kind: "ids"; text: string; batch: string | null };

/** What the row's process is doing: `tool` is the tool of a step, shown first and stronger. */
export interface Step {
  tool: string | null;
  text: string;
}

export type StopControl = "stop" | "stopping" | null;

/** The last error of a worker as its row shows it under the step: Claude Code's text, and what to check when the daemon says the worker cannot reach the model. */
export interface RowError {
  title: string;
  /** Claude Code's text, shown as data. */
  text: string;
  /** The daemon's hint, with its commands between backticks; null when the worker still reaches the model. */
  hint: string | null;
  /** The turn waits for the network, a usage limit or a working login, which fold runs again itself: no failure, so the row draws it in the neutral tone. */
  waits: boolean;
}

/** The hover text of a step the row may cut: its tool and its sentence; null for a step with no sentence, which the row never cuts. */
export function stepHoverText(step: Step): string | null {
  if (step.text === "") return null;
  return step.tool === null ? step.text : `${step.tool} · ${step.text}`;
}

/** The hover text of an error in the place of a step: what it means, then Claude Code's text. */
export function errorHoverText(error: RowError): string {
  return `${error.title}: ${error.text}`;
}

/** The row's error line; null for a worker whose last turn ended without an error. A turn that waits for the network, a usage limit or a working login names the wait, which fold ends itself. */
export function rowError(worker: WorkerProcess): RowError | null {
  if (
    worker.state === "failed" &&
    worker.failed_reason === "account_not_found"
  ) {
    return {
      title: "account not found",
      text: worker.last_error ?? "The account was not available at launch.",
      hint: "Check the selected account in Settings.",
      waits: false,
    };
  }
  if (worker.last_error === null) return null;
  if (worker.waits_for !== null) {
    return {
      title: waitWords(worker.waits_for),
      text: worker.last_error,
      hint: null,
      waits: true,
    };
  }
  return {
    title: worker.model_unreachable ? "cannot reach the model" : "last error",
    text: worker.last_error,
    hint: worker.hint,
    waits: false,
  };
}

export interface TeamRow {
  name: string;
  /** A child row is a short-lived worker, drawn under its lead. */
  child: boolean;
  role: string;
  /** The line under the worker's name, as the row draws it. */
  roleLine: string;
  pill: StatePill;
  /** The worker waits for a human to answer a permission question. */
  asks: boolean;
  /** The worker's session last read the skill text of an older fold; its next turn tells it to load its role skill again. */
  olderFold: boolean;
  bound: Bound;
  /** There is no supervised launch for a personal terminal session. */
  launch: readonly [string, string][];
  model: string;
  turns: string;
  cost: string;
  context: string;
  step: Step;
  error: RowError | null;
  /** The row names the error in the place of the step: the worker's latest turn failed or its process ended with an error, and a turn that ends well clears it. */
  errorInStep: boolean;
  stop: StopControl;
  /** What the stop control says of what follows a stop; null when the worker is stopped like any other. */
  stopNote: string | null;
  /** A named human may start the worker again in a new session. */
  restart: boolean;
  previousSessions: readonly PreviousSession[];
  /** Null for the interactive main agent, whose session fold does not run. */
  session: SessionView | null;
  handoff: {
    body: ApplyRoleSettingsBody;
    /** The route the assignment keeps until the move: its planned runtime and model with the login it runs on, or the login its provider's selection names. */
    source: string;
    destination: string;
    blocked: string | null;
    /** The assignment has no process: the move pins the settings for its next start. */
    atRest: boolean;
    /** The move waits for the worker's next safe boundary: the end of its turn, and for a lead or the supervised main that changes runtime the turn after fold asks it for its hand-off note. */
    atBoundary: boolean;
  } | null;
  /** The main agent that fold runs as a supervised worker, with no terminal. */
  supervised: boolean;
  /** The login of the latest launch; null for a row without a supervised launch. */
  account: TeamAccount | null;
  /** The worker waits: for a usage limit, a login or the network, for its lead's go, or for a person's answer. */
  waiting: boolean;
}

export interface TeamAccount {
  /** The account the latest launch ran on, `default` for the harness's own login. */
  name: string;
  /** The process still runs on it. */
  running: boolean;
  /** The project's selection for the launch's provider when it names another account; null when they agree or the selection is unknown. */
  selected: string | null;
}

export interface TeamGroup {
  key: string;
  kind: "main" | "area" | "review";
  /** The area's task label with its colour. */
  label: BoardLabel | null;
  rows: TeamRow[];
  /** The area lead's open task count, for an area group. */
  owned: number;
  area: string | null;
  /** The area's profile, for an area group; empty for every other group. */
  profile: AreaProfileView;
}

/** What an area's profile sets, as its group head shows it: short facts on the head line, the instructions after them. */
export interface AreaProfileView {
  facts: string[];
  instructions: string | null;
}

const NO_PROFILE: AreaProfileView = { facts: [], instructions: null };

/** `model opus` and `MCP fold, pencil` for the fields the profile sets; a field it leaves to the role is not shown. */
export function areaProfile(area: AreaEntry | null): AreaProfileView {
  if (area === null) return NO_PROFILE;
  const facts = [
    ...(area.model === null ? [] : [`model ${area.model}`]),
    ...(area.mcp === null ? [] : [`MCP ${area.mcp.join(", ")}`]),
  ];
  return { facts, instructions: area.instructions };
}

export interface TeamInput {
  workers: WorkerList;
  stale: boolean;
  checkingSettings: boolean;
  checkingBatches: boolean;
  agents: readonly AgentView[];
  questions: readonly WorkerQuestion[];
  steps: WorkerSteps;
  batches: readonly ReviewBatch[];
  cards: readonly BoardCard[];
  labels: readonly BoardLabel[];
  /** The signed-in human, who runs the main agent in a terminal. */
  human: string | null;
}

const NONE = "-";

/** `$5.87`; the daemon counts millionths of a US dollar. */
export function costText(micro: number): string {
  return `$${(micro / 1_000_000).toFixed(2)}`;
}

/** A worker whose turns reported no cost shows that, never a measured zero. */
export function workerCost(
  worker: Pick<WorkerProcess, "turns" | "cost_micro_usd">,
): string {
  return worker.turns > 0 && worker.cost_micro_usd === 0
    ? "Unavailable"
    : costText(worker.cost_micro_usd);
}

/** `164k`; a worker without a request yet has no context. */
export function contextText(tokens: number): string {
  if (tokens === 0) return NONE;
  if (tokens < 1000) return String(tokens);
  return `${String(Math.round(tokens / 1000))}k`;
}

const STEP_TEXTS: Record<string, string> = {
  init: "session started",
  thinking: "thinking",
  text: "writing",
  tool_result: "reading a tool result",
  permission_request: "waits for your answer",
  permission_denied: "was denied",
  result: "turn finished",
  result_error: "turn failed",
};

/** A step of a working process as the live frames report it: the tool and its kind, never its input. */
export function stepOf(step: WorkerSteps[string]): Step {
  if (step.step === "tool_use") {
    return {
      tool: step.tool,
      text: step.tool === null ? "calls a tool" : "",
    };
  }
  return {
    tool: step.step.startsWith("permission_") ? step.tool : null,
    text: STEP_TEXTS[step.step] ?? step.step,
  };
}

/** A sentence about the process rather than a step it reported. */
function sentence(text: string): Step {
  return { tool: null, text };
}

/** The live step while the process works; otherwise a sentence about the process. */
export function workerStep(
  worker: WorkerProcess,
  steps: WorkerSteps,
  waitsForTaskWorkers = false,
): Step {
  const live = steps[worker.name];
  switch (worker.state) {
    case "working":
      return live ? stepOf(live) : sentence("in a turn");
    case "starting":
      return sentence("starting the process");
    case "stopping":
      return sentence("waiting for the process to exit");
    case "idle":
      return sentence(
        waitsForTaskWorkers
          ? "waiting for task workers"
          : "waiting for its next turn",
      );
    default:
      return sentence(
        worker.exit_code === null
          ? worker.state
          : `exit code ${String(worker.exit_code)}`,
      );
  }
}

const SESSION_END: Record<PreviousSession["reason"], string> = {
  account_changed: "binding changed · new session, same assignment",
  handoff: "handoff",
  lost: "session lost",
  requested: "restart requested",
  runtime_changed: "runtime changed · new session, same assignment",
};

export function sessionsFact(previous: readonly PreviousSession[]): string {
  if (previous.length === 0) return "first session";
  return previous
    .map(
      (session) =>
        `${session.session_id.slice(0, 8)} · ${session.runtime ? `${runtimeNames[session.runtime]} · ` : ""}${session.account ?? "account unknown"} · ${SESSION_END[session.reason]}`,
    )
    .join("; ");
}

/** What the confirmation of a move says happens, and what the page says once the daemon accepted it. */
export function handoffWords(handoff: NonNullable<TeamRow["handoff"]>): {
  description: string;
  accepted: string;
} {
  if (handoff.atRest)
    return {
      description:
        "The assignment has no process. Fold keeps it stopped and uses these settings when a person resumes it, in a fresh session when the runtime or login changes. Fold keeps its work and messages.",
      accepted: "Settings pinned. They apply when the assignment resumes.",
    };
  if (handoff.atBoundary)
    return {
      description:
        "Fold moves the assignment at its next safe boundary: when its current turn ends, and for a lead or the main agent after it writes a hand-off note for its next session. Then a fresh session starts for the same assignment. Fold keeps its work and messages. Private provider conversations are not transferred.",
      accepted: "Move accepted. It happens at the worker's next safe boundary.",
    };
  return {
    description:
      "This starts a fresh session for the same assignment. Fold keeps its work and messages. Private provider conversations are not transferred.",
    accepted: "Handoff accepted. Check the next launch.",
  };
}

/** Compare assignment inputs, not the most recent model reported by the provider. */
function roleHandoff(
  worker: WorkerProcess,
  input: TeamInput,
  asks: boolean,
): TeamRow["handoff"] {
  const list = input.workers;
  const entry = list.roles.find((row) => row.role === worker.role);
  const atRest = worker.state === "stopped" || worker.state === "failed";
  if (
    !entry ||
    !list.limits ||
    !(atRest || (isRunning(worker.state) && worker.route?.running))
  )
    return null;
  const runtime = entry.runtime;
  if (
    worker.planned_runtime === runtime &&
    (worker.planned_model ?? null) === entry.model
  )
    return null;
  const account = roleAccount(list, runtime, entry.model)?.account ?? "default";
  let blocked = blockedRole(list, entry, runtime, entry.model);
  if (input.stale || input.checkingSettings)
    blocked = "Wait for current worker and account details.";
  else if (list.pause.paused_since !== null) blocked = "The project is paused.";
  else if (
    worker.requested_model ||
    list.areas.some((area) => area.name === worker.area && area.model)
  )
    blocked = "A model override takes precedence.";
  else if (runtime === "omp" && input.checkingBatches)
    blocked = "Wait for current review batch details.";
  else if (
    runtime === "omp" &&
    worker.role === "reviewer" &&
    (worker.proposals.length !== 1 ||
      input.batches.some(
        (batch) =>
          batch.state === "open" &&
          (batch.holder === worker.name ||
            batch.members.some(
              (member) =>
                member.in_batch && member.proposal === worker.proposals[0],
            )),
      ))
  ) {
    blocked = "omp requires one proposal outside a review batch.";
  } else if (asks) blocked = "Answer the permission request first.";
  else if (!atRest && worker.state !== "idle" && worker.state !== "working")
    blocked = "Wait until the worker has started.";
  else if (
    worker.pending_move?.runtime === runtime &&
    (worker.pending_move.model ?? null) === entry.model
  )
    blocked = "The move waits for the worker's next safe boundary.";
  const planned = worker.planned_model ?? null;
  const from =
    worker.route?.runtime === worker.planned_runtime
      ? worker.route.account
      : (roleAccount(list, worker.planned_runtime, planned)?.account ??
        "default");
  return {
    source: destination(list, worker.planned_runtime, planned, from),
    destination: destination(list, runtime, entry.model, account),
    blocked,
    atRest,
    atBoundary:
      !atRest &&
      (worker.state === "working" ||
        (runtime !== worker.planned_runtime &&
          (worker.role === "area_lead" ||
            worker.role === "review_lead" ||
            worker.role === "main"))),
    body: {
      expected_session: worker.session_id,
      expected_runtime: runtime,
      expected_model: entry.model,
      expected_account: account,
    },
  };
}

/** Only the daemon can match the recorded launch to the attached process. Neither a worker state nor a project default establishes that match. */
function launchFacts(
  worker: WorkerProcess,
  input: TeamInput,
): [string, string][] {
  const { route, requested_model: override } = worker;
  const selection = route
    ? roleAccount(input.workers, route.runtime, route.model)
    : roleAccount(input.workers, worker.planned_runtime, worker.planned_model);
  const facts: [string, string][] = [
    selection === null
      ? ["Selection", "Unknown"]
      : [input.stale ? "Last selection" : "Selected", selection.account],
  ];
  if (route) {
    const label = !route.running
      ? "Last launch"
      : input.stale
        ? "Last seen on"
        : "Running on";
    facts.push(
      [label, loginUsed(route.runtime, route.account)],
      ["Runtime", runtimeNames[route.runtime]],
    );
    if (!route.running) facts.push(["Binding", "Inactive"]);
    if (route.native && route.runtime === "claude")
      facts.push(["Sign-in", "Separate profile"]);
    if (route.model) facts.push(["Launch model", route.model]);
    // No runtime reports the level it runs at, so only an effort fold passed is shown.
    if (route.effort) facts.push(["Effort", `${route.effort} (set by fold)`]);
  } else {
    facts.push(["Launch", "No binding recorded"]);
  }
  const destination = worker.planned_destination;
  if (destination)
    facts.push(["Destination", `${destination.api} · ${destination.base_url}`]);
  if (override) facts.push(["Model override", override]);
  return facts;
}

/** A worker that fold is not stopping can start again in a new session; a running one is stopped first. */
export function canRestart(state: WorkerState): boolean {
  return state !== "stopping";
}

/** The role, then how many sessions the worker had before its current one. */
export function roleLine(worker: WorkerProcess): string {
  const role =
    worker.role === "main"
      ? `${roleName(worker.role)} · supervised by fold`
      : roleName(worker.role);
  const earlier = worker.previous_sessions.length;
  if (earlier === 0) return role;
  const sessions =
    earlier === 1 ? "1 earlier session" : `${String(earlier)} earlier sessions`;
  return `${role} · ${sessions}`;
}

export function stopControl(state: WorkerState): StopControl {
  if (state === "stopping") return "stopping";
  return state === "stopped" || state === "failed" ? null : "stop";
}

/** The workspace an agent's worker holds on a task, from the agents answer. */
export function workspaceOf(
  agents: readonly AgentView[],
  name: string,
  task: string,
): string | null {
  for (const agent of agents) {
    for (const worker of agent.workers) {
      if (worker.name !== name) continue;
      const found = worker.workspaces.find((ws) => ws.task === task);
      if (found) return found.ws;
    }
  }
  return null;
}

/** Whether a check run goes in a workspace of the worker `name`: it waits for the result, which is no stall. */
export function runsChecks(
  agents: readonly AgentView[],
  name: string,
): boolean {
  return agents.some((agent) =>
    agent.workers.some(
      (worker) =>
        worker.name === name &&
        worker.workspaces.some((ws) => ws.check_run !== null),
    ),
  );
}

/** The step with `running checks` after its text while a check run goes in the worker's workspace. */
export function withChecks(step: Step, running: boolean): Step {
  if (!running) return step;
  return {
    tool: step.tool,
    text: step.text ? `${step.text} · running checks` : "running checks",
  };
}

/** The batch a reviewer holds: its open one, else the newest it held. */
export function heldBatch(
  batches: readonly ReviewBatch[],
  holder: string,
): ReviewBatch | null {
  const held = batches.filter((b) => b.holder === holder);
  return held.find((b) => b.state === "open") ?? held.at(-1) ?? null;
}

/** The proposals of the open batches, each once. */
export function batchedProposals(batches: readonly ReviewBatch[]): string[] {
  const ids = batches
    .filter((b) => b.state === "open")
    .flatMap((b) => b.members.filter((m) => m.in_batch).map((m) => m.proposal));
  return [...new Set(ids)];
}

/** Open tasks of an area's label: what its lead owns. */
export function ownedTasks(cards: readonly BoardCard[], label: string): number {
  return cards.filter(
    (card) =>
      card.status !== "done" && card.labels.some((l) => l.name === label),
  ).length;
}

function boundOf(
  worker: WorkerProcess,
  input: TeamInput,
  areas: readonly AreaEntry[],
): Bound {
  switch (worker.role) {
    case "area_lead": {
      const area = areas.find((a) => a.name === worker.area);
      return area
        ? {
            kind: "text",
            text: plural(ownedTasks(input.cards, area.label), "task"),
          }
        : { kind: "text", text: NONE };
    }
    case "review_lead": {
      const count = batchedProposals(input.batches).length;
      return {
        kind: "text",
        text: count === 0 ? NONE : plural(count, "proposal"),
      };
    }
    case "main":
      return { kind: "text", text: NONE };
    case "task_worker": {
      if (worker.tasks.length === 0) return { kind: "text", text: NONE };
      const text = worker.tasks
        .map((task) => {
          const ws = workspaceOf(input.agents, worker.name, task);
          return ws === null ? task : `${task} · ${ws}`;
        })
        .join(", ");
      return { kind: "ids", text, batch: null };
    }
    default: {
      const batch = heldBatch(input.batches, worker.name);
      const proposals =
        worker.proposals.length > 0
          ? worker.proposals
          : (batch?.members.filter((m) => m.in_batch).map((m) => m.proposal) ??
            []);
      const parts = [
        ...(batch ? [batch.id] : []),
        ...(proposals.length > 0 ? [proposals.join(", ")] : []),
      ];
      return parts.length === 0
        ? { kind: "text", text: NONE }
        : { kind: "ids", text: parts.join(" · "), batch: batch?.id ?? null };
    }
  }
}

function workerRow(
  worker: WorkerProcess,
  input: TeamInput,
  child: boolean,
): TeamRow {
  if (isPausedWorker(worker.state, input.workers.pause.paused_since !== null)) {
    return {
      ...runningRow(worker, input, child),
      pill: PAUSED_PILL,
      step: sentence("waiting for the project to resume"),
      stop: null,
      restart: false,
    };
  }
  if (worker.state === "failed" && worker.work_moved_on) {
    return {
      ...runningRow(worker, input, child),
      pill: ENDED_PILL,
      step: sentence("its work went on without it"),
      error: null,
      errorInStep: false,
      // A restart would start work that another worker did or does.
      restart: false,
    };
  }
  if (worker.parked !== null && !isRunning(worker.state)) {
    return {
      ...runningRow(worker, input, child),
      pill: PARKED_PILL,
      step: sentence(parkedStep(worker.parked)),
      // A new session would lose what the worker keeps for its go; the go resumes it in its own session.
      restart: false,
    };
  }
  if (worker.waits_for !== null && worker.state === "idle") {
    // One word, as every state pill, keeps the name whole on a phone; the step under it says what the turn waits for, from the error line when Claude Code's message is there.
    return {
      ...runningRow(worker, input, child),
      pill: WAITING_PILL,
      step: sentence(waitWords(worker.waits_for)),
    };
  }
  return runningRow(worker, input, child);
}

function isRunning(state: WorkerState): boolean {
  return state !== "stopped" && state !== "failed" && state !== "stopping";
}

function runningRow(
  worker: WorkerProcess,
  input: TeamInput,
  child: boolean,
): TeamRow {
  const error = rowError(worker);
  const asks = input.questions.some(
    (q) => q.worker === worker.name && q.answer === null,
  );
  return {
    name: worker.name,
    child,
    role: roleName(worker.role),
    roleLine: roleLine(worker),
    pill: workerPill(worker.state),
    asks,
    handoff: roleHandoff(worker, input, asks),
    olderFold: worker.older_fold,
    bound: boundOf(worker, input, input.workers.areas),
    launch: launchFacts(worker, input),
    model: worker.model ?? NONE,
    turns: String(worker.turns),
    cost: workerCost(worker),
    context: contextText(worker.context_tokens),
    step: withChecks(
      workerStep(
        worker,
        input.steps,
        waitsForTaskWorkers(worker, input.workers.workers),
      ),
      worker.state !== "stopped" &&
        worker.state !== "failed" &&
        runsChecks(input.agents, worker.name),
    ),
    error,
    errorInStep: error !== null,
    stop: stopControl(worker.state),
    stopNote: worker.role === "main" ? MAIN_STOP_NOTE : null,
    restart: canRestart(worker.state),
    previousSessions: worker.previous_sessions,
    session: sessionView(worker),
    supervised: worker.role === "main",
    account: teamAccount(worker, input),
    waiting: worker.waits_for !== null || worker.parked !== null || asks,
  };
}

/** The account column of a worker: the login its latest launch ran on, beside the selection when the two differ. */
function teamAccount(
  worker: WorkerProcess,
  input: TeamInput,
): TeamAccount | null {
  const route = worker.route;
  if (!route) return null;
  const selection = roleAccount(input.workers, route.runtime, route.model);
  return {
    name: route.account,
    running: route.running,
    selected:
      selection !== null && selection.account !== route.account
        ? selection.account
        : null,
  };
}

/** The words of the account column: the account, with the selection under it when they differ. */
export function accountCell(account: TeamAccount | null): {
  name: string;
  note: string | null;
} {
  if (account === null) return { name: NONE, note: null };
  const notes = [
    ...(account.running ? [] : ["last launch"]),
    ...(account.selected === null ? [] : [`selected ${account.selected}`]),
  ];
  return {
    name: account.name,
    note: notes.length === 0 ? null : notes.join(" · "),
  };
}

/** The accounts the rows' latest launches ran on, by name. */
export function teamAccounts(groups: readonly TeamGroup[]): string[] {
  const names = new Set<string>();
  for (const group of groups)
    for (const row of group.rows) if (row.account) names.add(row.account.name);
  return Array.from(names).sort((a, b) => a.localeCompare(b));
}

/** Whether a filter of the Team tab is set. */
export function isFilteredTeam(filter: TeamFilter): boolean {
  return (
    filter.agent !== undefined ||
    filter.account !== undefined ||
    filter.waiting !== undefined
  );
}

/** The groups with only the rows the filter keeps; a group without a kept row is left out. Without a filter, the groups as they are. */
export function filterTeam(
  groups: readonly TeamGroup[],
  filter: TeamFilter,
): TeamGroup[] {
  if (!isFilteredTeam(filter)) return [...groups];
  return groups.flatMap((group) => {
    const rows = group.rows.filter(
      (row) =>
        (filter.agent === undefined || row.name === filter.agent) &&
        (filter.account === undefined ||
          row.account?.name === filter.account) &&
        (filter.waiting === undefined || row.waiting),
    );
    return rows.length === 0 ? [] : [{ ...group, rows }];
  });
}

/** The main agent's step when a connected session cannot get fold's notices, so it learns of a message only when it reads its inbox; null otherwise. */
export function noticeStep(agent: AgentView): Step | null {
  if (agent.sessions === 0) return null;
  switch (agent.notices) {
    case "unreachable":
      return sentence("not reachable · reads new messages from its inbox");
    case "failing":
      return sentence("notices fail · reads new messages from its inbox");
    default:
      return null;
  }
}

function mainRow(agent: AgentView, human: string | null): TeamRow {
  return {
    name: agent.name,
    child: false,
    role: "Main agent",
    roleLine: "Main agent · your terminal session",
    pill: mainPill(agent.presence),
    asks: false,
    olderFold: false,
    bound:
      human === null
        ? { kind: "text", text: NONE }
        : { kind: "person", name: `human:${human}` },
    launch: [],
    model: NONE,
    turns: NONE,
    cost: NONE,
    context: NONE,
    step: noticeStep(agent) ?? sentence(NONE),
    error: null,
    errorInStep: false,
    stop: null,
    stopNote: null,
    restart: false,
    previousSessions: [],
    session: null,
    handoff: null,
    supervised: false,
    account: null,
    waiting: false,
  };
}

/** A human's stop of the supervised main holds: fold starts it for no work until a human starts it in a new session. */
export const MAIN_STOP_NOTE = "Stays stopped until you start a new session";

/** The model `[roles.<role>] model` sets; null when the role sets none or the daemon could not read the config. */
export function roleModel(
  roles: readonly RoleEntry[],
  role: WorkerRole,
): string | null {
  return roles.find((entry) => entry.role === role)?.model ?? null;
}

const LEADS: readonly WorkerRole[] = ["area_lead", "review_lead"];

/** A lead between turns waits for the task workers or reviewers it started while one of them starts or works. */
export function waitsForTaskWorkers(
  lead: WorkerProcess,
  workers: readonly WorkerProcess[],
): boolean {
  return (
    LEADS.includes(lead.role) &&
    workers.some(
      (w) =>
        !LEADS.includes(w.role) &&
        actorAgent(w.started_by) === lead.name &&
        (w.state === "working" || w.state === "starting"),
    )
  );
}

/**
 * The team: the main agents first, then one group per area with its lead and the task workers under it, then the review lead with its reviewers.
 * A main agent is an agent fold does not supervise, the user's own Claude Code session, or the worker of role `main` that fold runs in its place.
 */
export function teamGroups(input: TeamInput): TeamGroup[] {
  const { workers, areas } = input.workers;
  const shownMains = workers.filter((w) =>
    showsSupervisedMain(w, input.workers.main_supervised),
  );
  const supervised = new Set(
    workers
      .filter((w) => w.role !== "main" || shownMains.includes(w))
      .map((w) => w.name),
  );
  const groups: TeamGroup[] = [];
  const mains = [
    ...shownMains.map((w) => workerRow(w, input, false)),
    ...input.agents
      .filter((agent) => !supervised.has(agent.name))
      .map((agent) => mainRow(agent, input.human)),
  ];
  if (mains.length > 0) {
    groups.push({
      key: "main",
      kind: "main",
      label: null,
      area: null,
      owned: 0,
      profile: NO_PROFILE,
      rows: mains,
    });
  }
  const areaNames = [
    ...new Set([
      ...areas.map((a) => a.name),
      ...workers
        .filter((w) => w.role === "area_lead" || w.role === "task_worker")
        .map((w) => w.area ?? ""),
    ]),
  ];
  for (const name of areaNames) {
    const area = areas.find((a) => a.name === name) ?? null;
    const members = workers.filter(
      (w) =>
        (w.role === "area_lead" || w.role === "task_worker") &&
        (w.area ?? "") === name,
    );
    groups.push({
      key: `area:${name}`,
      kind: "area",
      label: areaLabel(areas, input.labels, name),
      area: name === "" ? null : name,
      owned: area ? ownedTasks(input.cards, area.label) : 0,
      profile: areaProfile(area),
      rows: orderRows(members, input),
    });
  }
  const review = workers.filter(
    (w) => w.role === "review_lead" || w.role === "reviewer",
  );
  if (review.length > 0) {
    groups.push({
      key: "review",
      kind: "review",
      label: null,
      area: null,
      owned: 0,
      profile: NO_PROFILE,
      rows: orderRows(review, input),
    });
  }
  return groups;
}

/** Leads first in start order; each short-lived worker follows the lead that started it, and the rest follow the last lead. */
function orderRows(
  members: readonly WorkerProcess[],
  input: TeamInput,
): TeamRow[] {
  const leads = members.filter((w) => LEADS.includes(w.role));
  const children = members.filter((w) => !LEADS.includes(w.role));
  const placed = new Set<string>();
  const rows: TeamRow[] = [];
  leads.forEach((lead, index) => {
    rows.push(workerRow(lead, input, false));
    const last = index === leads.length - 1;
    for (const child of children) {
      if (placed.has(child.name)) continue;
      if (actorAgent(child.started_by) === lead.name || last) {
        placed.add(child.name);
        rows.push(workerRow(child, input, true));
      }
    }
  });
  if (leads.length === 0) {
    rows.push(...children.map((child) => workerRow(child, input, true)));
  }
  return rows;
}

/** A worker of role `main` is the main agent while the project's setting has fold run it, or while its process still runs; after the setting goes off, its ended row is left from that time and the agent is the user's terminal session again. */
export function showsSupervisedMain(
  worker: WorkerProcess,
  mainSupervised: boolean,
): boolean {
  if (worker.role !== "main") return false;
  return (
    mainSupervised || (worker.state !== "stopped" && worker.state !== "failed")
  );
}

/** Fold runs the main agent of the group, so it has no terminal and no person runs it. */
export function isSupervisedMain(group: TeamGroup): boolean {
  return group.kind === "main" && group.rows.some((row) => row.supervised);
}

/** What the main agent's group head says of the session it runs in. */
export function mainNote(group: TeamGroup): string {
  return isSupervisedMain(group)
    ? "supervised by fold · answers in the web app"
    : "your terminal session";
}

/** `area · lead owns 4 tasks`; an area named apart from its label says its name. */
/** The area's instructions as the group head's More and Less buttons name them. */
export function instructionsSubject(group: TeamGroup): string {
  return group.area === null
    ? "the area instructions"
    : `the ${group.area} instructions`;
}

export function areaNote(group: TeamGroup): string {
  const name =
    group.area === null || group.area === group.label?.name
      ? "area"
      : `area ${group.area}`;
  return group.label === null
    ? name
    : `${name} · lead owns ${plural(group.owned, "task")}`;
}

/** The team has no row at all: no agent connected and fold runs no worker. */
export function isEmptyTeam(groups: readonly TeamGroup[]): boolean {
  return groups.every((group) => group.rows.length === 0);
}

/** Only main agents so far: no worker runs or ran, so the leads are still to start. */
export function hasNoLeads(groups: readonly TeamGroup[]): boolean {
  return groups.every(
    (group) => group.kind === "main" || group.rows.length === 0,
  );
}

/** The main agent's name for the no-leads hint; `main` before the session connects. */
export function mainAgentName(groups: readonly TeamGroup[]): string {
  return groups.find((g) => g.kind === "main")?.rows[0]?.name ?? "main";
}

/** The row of the worker that asks the open question `id`. */
export function askingRow(
  groups: readonly TeamGroup[],
  questions: readonly WorkerQuestion[],
  id: string,
): TeamRow | null {
  const worker = questions.find((q) => q.id === id)?.worker;
  return (
    groups.flatMap((g) => g.rows).find((row) => row.name === worker) ?? null
  );
}

/** The group's heading: the main agent, the area's label (its name when it has none), or review. */
export function groupName(group: TeamGroup): string {
  if (group.kind === "main") return "Main agent";
  if (group.kind === "review") return "Review";
  return group.label?.name ?? group.area ?? "No area";
}

/** A row opens to its session when fold runs the worker; the interactive main agent has no session fold knows. */
export function opensToSession(row: TeamRow): boolean {
  return row.session !== null;
}
