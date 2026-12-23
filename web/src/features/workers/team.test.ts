import { describe, expect, it } from "vitest";
import type { BoardCard, TaskStatus } from "@/api/board";
import type { RoleEntry } from "@/api/workers";
import { agent, worker, workspace } from "@/test/agents";
import { boardCard } from "@/test/payloads";
import {
  areaEntry,
  batch,
  member,
  permissionQuestion,
  providerAccount,
  workerList,
  workerProcess,
} from "@/test/workers";
import {
  accountCell,
  filterTeam,
  isFilteredTeam,
  teamAccounts,
  actorAgent,
  areaLabel,
  areaNote,
  instructionsSubject,
  areaProfile,
  askingRow,
  batchedProposals,
  contextText,
  costText,
  workerCost,
  errorHoverText,
  groupName,
  hasNoLeads,
  heldBatch,
  isPausedWorker,
  parkedStep,
  isEmptyTeam,
  isSupervisedMain,
  MAIN_STOP_NOTE,
  mainAgentName,
  mainNote,
  mainPill,
  noticeStep,
  opensToSession,
  ownedTasks,
  pillSpec,
  rowError,
  roleModel,
  showsSupervisedMain,
  roleName,
  handoffWords,
  sessionsFact,
  stepHoverText,
  stepOf,
  stopControl,
  teamGroups,
  workerPill,
  waitsForTaskWorkers,
  workerStep,
  workspaceOf,
  runsChecks,
  withChecks,
  type TeamInput,
} from "./team";

function card(
  task: string,
  label: string,
  status: TaskStatus = "todo",
): BoardCard {
  return boardCard(task, { status, labels: [{ name: label, color: "slate" }] });
}

function input(fields: Partial<TeamInput> = {}): TeamInput {
  return {
    workers: workerList(),
    stale: false,
    checkingSettings: false,
    checkingBatches: false,
    agents: [],
    questions: [],
    steps: {},
    batches: [],
    cards: [],
    labels: [],
    human: null,
    ...fields,
  };
}

describe("numbers", () => {
  it("words cost to the cent and context in thousands", () => {
    expect(costText(5_870_000)).toBe("$5.87");
    expect(costText(0)).toBe("$0.00");
    expect(workerCost({ turns: 0, cost_micro_usd: 0 })).toBe("$0.00");
    expect(workerCost({ turns: 3, cost_micro_usd: 0 })).toBe("Unavailable");
    expect(workerCost({ turns: 3, cost_micro_usd: 10_000 })).toBe("$0.01");
    expect(contextText(164_000)).toBe("164k");
    expect(contextText(640)).toBe("640");
    expect(contextText(0)).toBe("-");
  });
});

describe("pills", () => {
  it("gives each state its tone and the main agent its presence", () => {
    expect(workerPill("stopping")).toEqual({
      label: "stopping",
      tone: "stopping",
    });
    expect(mainPill("active")).toEqual({ label: "active", tone: "working" });
    expect(mainPill("idle")).toEqual({ label: "idle", tone: "idle" });
    expect(mainPill("offline")).toEqual({ label: "offline", tone: "stopped" });
    expect(pillSpec("failed").fill).toBe("bg-bad-soft");
    expect(pillSpec("ready").text).toBe("text-ok");
    // Gold is for a worker that waits for a person, never for one that stops.
    expect(pillSpec("stopping").fill).toBe("bg-fill");
    expect(pillSpec("stopped")).toEqual({
      fill: "bg-fill",
      dot: "bg-presence-offline",
      text: "text-text",
    });
  });

  it("names every role", () => {
    expect(roleName("area_lead")).toBe("Area lead");
    expect(roleName("review_lead")).toBe("Review lead");
    expect(roleName("task_worker")).toBe("Task worker");
    expect(roleName("reviewer")).toBe("Reviewer");
    expect(roleName("main")).toBe("Main agent");
  });

  it("takes the agent of a worker actor", () => {
    expect(actorAgent("web-lead")).toBe("web-lead");
    expect(actorAgent("web-lead/sub")).toBe("web-lead");
    expect(actorAgent("human:tanim")).toBe("human:tanim");
  });

  it("counts one owned task in the singular", () => {
    expect(
      areaNote({
        key: "area:web",
        kind: "area",
        label: { name: "web", color: "slate" },
        rows: [],
        owned: 1,
        area: "web",
        profile: { facts: [], instructions: null },
      }),
    ).toBe("area · lead owns 1 task");
  });

  it("shows only the profile fields an area sets", () => {
    expect(areaProfile(null)).toEqual({ facts: [], instructions: null });
    expect(areaProfile(areaEntry("web", "frontend"))).toEqual({
      facts: [],
      instructions: null,
    });
    expect(
      areaProfile(
        areaEntry("design", "design", {
          instructions: "Draw screens in Pencil.",
          model: "opus",
          mcp: ["fold", "pencil"],
        }),
      ),
    ).toEqual({
      facts: ["model opus", "MCP fold, pencil"],
      instructions: "Draw screens in Pencil.",
    });
    expect(
      areaProfile(areaEntry("api", "api", { mcp: ["fold"] })).facts,
    ).toEqual(["MCP fold"]);
  });

  it("colours an area by its label, in stone for a label the board does not know", () => {
    const areas = [areaEntry("web", "frontend"), areaEntry("api", "server")];
    const labels = [{ name: "frontend", color: "slate" as const }];
    expect(areaLabel(areas, labels, "web")).toEqual({
      name: "frontend",
      color: "slate",
    });
    expect(areaLabel(areas, labels, "api")).toEqual({
      name: "server",
      color: "stone",
    });
    expect(areaLabel(areas, labels, "docs")).toBeNull();
  });
});

describe("steps", () => {
  it("shows a tool call by its tool and other steps by their kind", () => {
    expect(stepOf({ step: "tool_use", tool: "Edit" })).toEqual({
      tool: "Edit",
      text: "",
    });
    expect(stepOf({ step: "tool_use", tool: null }).text).toBe("calls a tool");
    expect(stepOf({ step: "permission_request", tool: "Bash" })).toEqual({
      tool: "Bash",
      text: "waits for your answer",
    });
    expect(stepOf({ step: "thinking", tool: null }).text).toBe("thinking");
    expect(stepOf({ step: "future_kind", tool: null }).text).toBe(
      "future_kind",
    );
  });

  it("gives a cut step and an error in its place their whole text on hover", () => {
    expect(stepHoverText({ tool: "Edit", text: "" })).toBeNull();
    expect(
      stepHoverText({ tool: null, text: "waiting for its next turn" }),
    ).toBe("waiting for its next turn");
    expect(stepHoverText({ tool: "Bash", text: "waits for your answer" })).toBe(
      "Bash · waits for your answer",
    );
    expect(
      errorHoverText({
        title: "cannot reach the model",
        text: "There's an issue with the selected model",
        hint: null,
        waits: false,
      }),
    ).toBe("cannot reach the model: There's an issue with the selected model");
  });

  it("uses the live step only while the process works", () => {
    const steps = { w: { step: "text", tool: null } };
    expect(workerStep(workerProcess("w"), steps).text).toBe("writing");
    expect(workerStep(workerProcess("w"), {})).toEqual({
      tool: null,
      text: "in a turn",
    });
    const states = [
      ["starting", "starting the process"],
      ["stopping", "waiting for the process to exit"],
      ["idle", "waiting for its next turn"],
      ["stopped", "stopped"],
    ] as const;
    for (const [state, text] of states) {
      expect(workerStep(workerProcess("w", { state }), steps).text).toBe(text);
    }
    expect(
      workerStep(workerProcess("w", { state: "failed", exit_code: 101 }), {})
        .text,
    ).toBe("exit code 101");
  });

  it("says an idle lead waits for task workers only while its task workers start or work", () => {
    const lead = workerProcess("web-lead", { state: "idle" });
    const taskWorker = (state: "working" | "idle", by = "web-lead") =>
      workerProcess("c", { role: "task_worker", started_by: by, state });
    expect(workerStep(lead, {}, true).text).toBe("waiting for task workers");
    expect(workerStep(lead, {}).text).toBe("waiting for its next turn");
    expect(waitsForTaskWorkers(lead, [lead, taskWorker("working")])).toBe(true);
    expect(waitsForTaskWorkers(lead, [lead, taskWorker("idle")])).toBe(false);
    expect(
      waitsForTaskWorkers(lead, [lead, taskWorker("working", "other")]),
    ).toBe(false);
    const other = workerProcess("o", { started_by: "web-lead" });
    expect(waitsForTaskWorkers(lead, [lead, other])).toBe(false);
    const taskWorkerRow = taskWorker("working");
    expect(waitsForTaskWorkers(taskWorkerRow, [taskWorkerRow])).toBe(false);
  });

  it("reads a role's model from the project config", () => {
    const roles = [
      {
        role: "area_lead",
        runtime: "claude",
        runtime_choices: ["claude"],
        cache_ttl: "1h",
        effort: null,
        model: "opus",
      },
      {
        role: "task_worker",
        runtime: "claude",
        runtime_choices: ["claude"],
        cache_ttl: "5m",
        effort: null,
        model: null,
      },
    ] satisfies RoleEntry[];
    expect(roleModel(roles, "area_lead")).toBe("opus");
    expect(roleModel(roles, "task_worker")).toBeNull();
    expect(roleModel(roles, "review_lead")).toBeNull();
    const [group] = teamGroups(
      input({
        workers: workerList({
          roles: [...roles],
          workers: [workerProcess("web-lead", { model: null })],
        }),
      }),
    );
    // A configured role model is not a launch or a model report.
    expect(group?.rows[0]?.model).toBe("-");
    expect(group?.rows[0]?.launch).toContainEqual([
      "Launch",
      "No binding recorded",
    ]);
  });

  it("shows a paused worker as paused, with no Stop, until the resume", () => {
    expect(isPausedWorker("working", true)).toBe(true);
    expect(isPausedWorker("idle", true)).toBe(true);
    expect(isPausedWorker("starting", true)).toBe(true);
    expect(isPausedWorker("stopping", true)).toBe(false);
    expect(isPausedWorker("working", false)).toBe(false);
    const workers = [
      workerProcess("web-lead", { state: "working" }),
      workerProcess("web-worker", { state: "stopped", role: "task_worker" }),
    ];
    const [group] = teamGroups(
      input({
        workers: workerList({
          workers,
          pause: { paused_since: 1_760_000_000_000, paused_by: "human:ana" },
        }),
      }),
    );
    expect(group?.rows[0]).toMatchObject({
      pill: { label: "paused", tone: "paused" },
      step: { text: "waiting for the project to resume" },
      stop: null,
    });
    expect(pillSpec("paused").fill).toBe("bg-warn-soft");
    const [running] = teamGroups(input({ workers: workerList({ workers }) }));
    expect(running?.rows[0]?.pill).toEqual(workerPill("working"));
  });

  it("shows an idle worker whose turn waits as waiting, with the wait in its step, never idle or its next turn", () => {
    const workers = [
      workerProcess("web-lead", { state: "working" }),
      workerProcess("web-worker", {
        state: "idle",
        role: "task_worker",
        last_error: "You've hit your weekly limit",
        waits_for: "usage_limit",
      }),
      workerProcess("api-worker", {
        state: "idle",
        role: "task_worker",
        last_error: "API Error: Can't reach the API server",
        waits_for: "network",
      }),
      workerProcess("auth-worker", {
        state: "idle",
        role: "task_worker",
        last_error:
          "Failed to authenticate. API Error: 401 OAuth access token is invalid.",
        waits_for: "login",
      }),
      workerProcess("db-worker", { state: "idle", role: "task_worker" }),
      workerProcess("ui-worker", {
        state: "idle",
        role: "task_worker",
        waits_for: "usage_limit",
      }),
    ];
    const [group] = teamGroups(input({ workers: workerList({ workers }) }));
    const row = (name: string) => group?.rows.find((r) => r.name === name);
    expect(row("web-worker")).toMatchObject({
      pill: { label: "waiting", tone: "idle" },
      errorInStep: true,
      error: { title: "waits for the usage limit reset", waits: true },
      step: { tool: null, text: "waits for the usage limit reset" },
    });
    expect(row("api-worker")).toMatchObject({
      pill: { label: "waiting", tone: "idle" },
      errorInStep: true,
      error: { title: "waiting for the network", waits: true },
    });
    expect(row("auth-worker")).toMatchObject({
      pill: { label: "waiting", tone: "idle" },
      errorInStep: true,
      error: {
        title: "waits for a working login",
        text: "Failed to authenticate. API Error: 401 OAuth access token is invalid.",
        hint: null,
        waits: true,
      },
      step: { tool: null, text: "waits for a working login" },
    });
    expect(row("db-worker")?.pill).toEqual(workerPill("idle"));
    expect(row("ui-worker")).toMatchObject({
      pill: { label: "waiting", tone: "idle" },
      errorInStep: false,
      step: { tool: null, text: "waits for the usage limit reset" },
    });
  });

  it("shows a parked worker as parked with what it waits for and no Restart, and a worker that runs again as running", () => {
    const parked = {
      by: "web-lead",
      wait_for: "my go after the T-2 migration",
      since: 1_760_000_000_000,
    };
    const workers = [
      workerProcess("web-lead", { state: "working" }),
      workerProcess("web-worker", {
        state: "stopped",
        role: "task_worker",
        parked,
      }),
      workerProcess("api-worker", {
        state: "working",
        role: "task_worker",
        parked,
      }),
    ];
    const [group] = teamGroups(input({ workers: workerList({ workers }) }));
    const row = (name: string) => group?.rows.find((r) => r.name === name);
    expect(row("web-worker")).toMatchObject({
      pill: { label: "parked", tone: "stopped" },
      restart: false,
      step: {
        tool: null,
        text: "waits for @web-lead's go: my go after the T-2 migration",
      },
    });
    expect(row("api-worker")?.pill).toEqual(workerPill("working"));
    expect(row("api-worker")?.restart).toBe(true);
    expect(parkedStep(parked)).toBe(
      "waits for @web-lead's go: my go after the T-2 migration",
    );
  });

  it("shows a failed worker whose work went on without it as ended, with no restart", () => {
    const workers = [
      workerProcess("web-lead", { state: "working" }),
      workerProcess("web-worker-2", {
        state: "failed",
        role: "task_worker",
        tasks: ["T-2"],
        failed_reason: "disk_full",
        work_moved_on: true,
      }),
      workerProcess("web-worker-3", {
        state: "failed",
        role: "task_worker",
        tasks: ["T-3"],
        failed_reason: "disk_full",
      }),
    ];
    const [group] = teamGroups(input({ workers: workerList({ workers }) }));
    const row = (name: string) => group?.rows.find((r) => r.name === name);
    expect(row("web-worker-2")).toMatchObject({
      pill: { label: "ended", tone: "stopped" },
      restart: false,
      error: null,
      step: { tool: null, text: "its work went on without it" },
    });
    expect(row("web-worker-3")?.pill).toEqual(workerPill("failed"));
    expect(row("web-worker-3")?.restart).toBe(true);
  });

  it("marks a worker whose session still holds an older fold's skill, and never the main agent", () => {
    const older = workerProcess("web-lead", { older_fold: true });
    const [group] = teamGroups(
      input({ workers: workerList({ workers: [older] }) }),
    );
    expect(group?.rows[0]?.olderFold).toBe(true);
    const [current] = teamGroups(
      input({ workers: workerList({ workers: [workerProcess("web-lead")] }) }),
    );
    expect(current?.rows[0]?.olderFold).toBe(false);
  });

  it("names a worker's last error in the place of its step, also while it runs, and what to check once it cannot reach the model", () => {
    expect(rowError(workerProcess("web-lead"))).toBeNull();
    expect(
      rowError(workerProcess("web-lead", { last_error: "Reached max turns" })),
    ).toEqual({
      title: "last error",
      text: "Reached max turns",
      hint: null,
      waits: false,
    });
    const failing = workerProcess("web-lead", {
      state: "idle",
      last_error: "Invalid key",
      failed_turns: 3,
      model_unreachable: true,
      hint: "check the sign-in, or run `fld doctor`",
    });
    expect(rowError(failing)).toEqual({
      title: "cannot reach the model",
      text: "Invalid key",
      hint: "check the sign-in, or run `fld doctor`",
      waits: false,
    });
    expect(
      rowError(
        workerProcess("web-lead", {
          state: "idle",
          last_error: "API Error: Can't reach the API server",
          waits_for: "network",
        }),
      ),
    ).toEqual({
      title: "waiting for the network",
      text: "API Error: Can't reach the API server",
      hint: null,
      waits: true,
    });
    expect(
      rowError(
        workerProcess("web-lead", {
          last_error: "You've hit your weekly limit",
          waits_for: "usage_limit",
        }),
      )?.title,
    ).toBe("waits for the usage limit reset");
    const [group] = teamGroups(
      input({ workers: workerList({ workers: [failing] }) }),
    );
    expect(group?.rows[0]?.error?.title).toBe("cannot reach the model");
    // An idle worker that cannot reach the model still shows it in its row.
    expect(group?.rows[0]?.errorInStep).toBe(true);
    const [ended] = teamGroups(
      input({
        workers: workerList({
          workers: [{ ...failing, state: "failed" }],
        }),
      }),
    );
    expect(ended?.rows[0]?.errorInStep).toBe(true);
    const [fine] = teamGroups(
      input({
        workers: workerList({
          workers: [{ ...failing, last_error: null, model_unreachable: false }],
        }),
      }),
    );
    expect(fine?.rows[0]?.errorInStep).toBe(false);
  });

  it("offers a reviewer handoff for a single free proposal, never for a batch or a stale binding", () => {
    const reviewer = workerProcess("review-3", {
      role: "reviewer",
      area: null,
      state: "idle",
      proposals: ["P-3"],
      planned_runtime: "claude",
      planned_model: "sonnet",
      route: {
        runtime: "claude",
        account: "default",
        running: true,
        native: false,
      },
    });
    const data = input({
      human: "ana",
      workers: workerList({
        workers: [reviewer],
        providers: [
          providerAccount("anthropic", "default", ["default"]),
          providerAccount("openai-codex", "gpt-1", ["gpt-1"]),
        ],
        roles: [
          {
            role: "reviewer",
            runtime: "omp",
            runtime_choices: ["claude", "omp"],
            model: "openai-codex/gpt-6.3-astra",
            cache_ttl: "1h",
            effort: null,
          },
        ],
      }),
    });
    const handoff = (state: TeamInput) =>
      teamGroups(state).find((group) => group.kind === "review")?.rows[0]
        ?.handoff;
    expect(handoff(data)?.blocked).toBeNull();
    expect(
      handoff({ ...data, batches: [batch({ members: [member("P-3")] })] })
        ?.blocked,
    ).toContain("outside a review batch");
    expect(handoff({ ...data, stale: true })?.blocked).toContain(
      "current worker",
    );
    expect(
      handoff({
        ...data,
        workers: { ...data.workers, workers: [{ ...reviewer, route: null }] },
      }),
    ).toBeNull();
  });

  it("offers a stopped or failed assignment the saved settings with its old and new route", () => {
    const route = {
      runtime: "omp" as const,
      account: "gpt-1",
      model: "openai-codex/gpt-6.3-astra",
      running: false,
      native: false,
    };
    const reviewer = workerProcess("review-3", {
      role: "reviewer",
      area: null,
      state: "stopped",
      proposals: ["P-3"],
      planned_runtime: "omp",
      planned_model: "openai-codex/gpt-6.3-astra",
      route,
    });
    const data = input({
      human: "ana",
      workers: workerList({
        workers: [reviewer],
        providers: [
          providerAccount("anthropic", "work-a", ["default", "work-a"]),
          providerAccount("openai-codex", "gpt-1", ["gpt-1"]),
        ],
        roles: [
          {
            role: "reviewer",
            runtime: "claude",
            runtime_choices: ["claude", "omp"],
            model: "opus",
            cache_ttl: "1h",
            effort: null,
          },
        ],
      }),
    });
    const handoff = (worker: typeof reviewer) =>
      teamGroups({
        ...data,
        workers: { ...data.workers, workers: [worker] },
      }).find((group) => group.kind === "review")?.rows[0]?.handoff;
    const stopped = handoff(reviewer);
    expect(stopped?.atRest).toBe(true);
    expect(stopped?.blocked).toBeNull();
    expect(stopped?.source).toBe(
      "omp · openai-codex/gpt-6.3-astra · OpenAI Codex · gpt-1 (omp)",
    );
    expect(stopped?.destination).toBe(
      "Claude Code · opus · Anthropic · work-a (Claude Code)",
    );
    expect(stopped?.body).toEqual({
      expected_session: reviewer.session_id,
      expected_runtime: "claude",
      expected_model: "opus",
      expected_account: "work-a",
    });
    const failed = handoff({ ...reviewer, state: "failed", route: null });
    expect(failed?.atRest).toBe(true);
    expect(failed?.source).toBe(
      "omp · openai-codex/gpt-6.3-astra · OpenAI Codex · gpt-1 (omp)",
    );
    // A running worker without its attached process keeps waiting for the daemon's facts.
    expect(
      handoff({
        ...reviewer,
        state: "idle",
        route: { ...route, running: false },
      }),
    ).toBeNull();
    const working = handoff({
      ...reviewer,
      state: "working",
      route: { ...route, running: true },
    });
    expect(working?.atRest).toBe(false);
    expect(working?.atBoundary).toBe(true);
    expect(working?.blocked).toBeNull();
    expect(
      handoff({
        ...reviewer,
        state: "working",
        route: { ...route, running: true },
        pending_move: { runtime: "claude", model: "opus" },
      })?.blocked,
    ).toBe("The move waits for the worker's next safe boundary.");
    // A move to other settings than the pending one is offered again.
    expect(
      handoff({
        ...reviewer,
        state: "working",
        route: { ...route, running: true },
        pending_move: { runtime: "claude", model: "sonnet" },
      })?.blocked,
    ).toBeNull();
    expect(
      handoff({
        ...reviewer,
        state: "starting",
        route: { ...route, running: true },
      })?.blocked,
    ).toBe("Wait until the worker has started.");
    const idle = handoff({
      ...reviewer,
      state: "idle",
      route: { ...route, running: true },
    });
    expect(idle?.atBoundary).toBe(false);
  });

  it("offers every role a move to omp, and holds only a reviewer to one free proposal", () => {
    const route = {
      runtime: "claude" as const,
      account: "default",
      running: true,
      native: false,
    };
    const builder = workerProcess("builder", {
      role: "task_worker",
      state: "idle",
      tasks: ["T-4"],
      proposals: [],
      planned_runtime: "claude",
      planned_model: "sonnet",
      route,
    });
    const lead = workerProcess("web-lead", {
      role: "area_lead",
      state: "idle",
      planned_runtime: "claude",
      planned_model: "sonnet",
      route,
    });
    const role = (name: RoleEntry["role"]): RoleEntry => ({
      role: name,
      runtime: "omp",
      runtime_choices: ["claude", "omp"],
      model: "openai-codex/gpt-6.3-astra",
      cache_ttl: "1h",
      effort: null,
    });
    const groups = teamGroups(
      input({
        human: "ana",
        workers: workerList({
          workers: [builder, lead],
          providers: [
            providerAccount("anthropic", "default", ["default"]),
            providerAccount("openai-codex", "gpt-1", ["gpt-1"]),
          ],
          roles: [role("task_worker"), role("area_lead")],
        }),
      }),
    );
    const rows = groups.flatMap((group) => group.rows);
    const of = (name: string) => rows.find((row) => row.name === name)?.handoff;
    expect(of("builder")?.blocked).toBeNull();
    expect(of("builder")?.atBoundary).toBe(false);
    expect(of("web-lead")?.blocked).toBeNull();
    expect(of("web-lead")?.atBoundary).toBe(true);
    // A lead's change of model on its own runtime resumes its session at once.
    const sameRuntime = teamGroups(
      input({
        human: "ana",
        workers: workerList({
          workers: [lead],
          providers: [providerAccount("anthropic", "default", ["default"])],
          roles: [
            {
              role: "area_lead",
              runtime: "claude",
              runtime_choices: ["claude", "omp"],
              model: "opus",
              cache_ttl: "1h",
              effort: null,
            },
          ],
        }),
      }),
    )
      .flatMap((group) => group.rows)
      .find((row) => row.name === "web-lead")?.handoff;
    expect(sameRuntime?.atBoundary).toBe(false);
  });

  it("says when a move happens", () => {
    const handoff = {
      body: {
        expected_session: "s",
        expected_runtime: "omp" as const,
        expected_model: null,
        expected_account: "gpt-1",
      },
      source: "a",
      destination: "b",
      blocked: null,
      atRest: false,
      atBoundary: false,
    };
    expect(handoffWords(handoff).accepted).toBe(
      "Handoff accepted. Check the next launch.",
    );
    expect(handoffWords({ ...handoff, atBoundary: true }).accepted).toBe(
      "Move accepted. It happens at the worker's next safe boundary.",
    );
    expect(
      handoffWords({ ...handoff, atBoundary: true }).description,
    ).toContain("hand-off note");
    expect(handoffWords({ ...handoff, atRest: true }).accepted).toBe(
      "Settings pinned. They apply when the assignment resumes.",
    );
  });

  it("shows where omp sends an assignment's requests once omp reported it", () => {
    const reviewer = (planned_destination?: {
      api: string;
      base_url: string;
    }) =>
      workerProcess("reviewer", {
        role: "reviewer",
        area: null,
        proposals: ["P-3"],
        planned_runtime: "omp",
        planned_model: "anthropic/claude-opus-5-5",
        ...(planned_destination ? { planned_destination } : {}),
      });
    const launch = (row: ReturnType<typeof reviewer>) =>
      teamGroups(input({ workers: workerList({ workers: [row] }) })).find(
        (group) => group.kind === "review",
      )?.rows[0]?.launch;
    expect(
      launch(
        reviewer({
          api: "anthropic-messages",
          base_url: "https://api.anthropic.com",
        }),
      ),
    ).toContainEqual([
      "Destination",
      "anthropic-messages · https://api.anthropic.com",
    ]);
    expect(launch(reviewer())?.some(([label]) => label === "Destination")).toBe(
      false,
    );
  });

  it("keeps the previous account with its session and leaves older unknown accounts unknown", () => {
    expect(sessionsFact([])).toBe("first session");
    expect(
      sessionsFact([
        { session_id: "2a8f6309-aaaa", ended_at: 1, reason: "lost" },
        {
          session_id: "d94cb4d2-bbbb",
          ended_at: 2,
          reason: "account_changed",
          account: "work-a",
        },
        {
          session_id: "77c1e0aa-cccc",
          ended_at: 3,
          reason: "runtime_changed",
          runtime: "claude",
          account: "work-a",
        },
      ]),
    ).toBe(
      "2a8f6309 · account unknown · session lost; d94cb4d2 · work-a · binding changed · new session, same assignment; 77c1e0aa · Claude Code · work-a · runtime changed · new session, same assignment",
    );
  });

  it("offers Stop to a live process and a pending stop while it stops", () => {
    expect(stopControl("working")).toBe("stop");
    expect(stopControl("idle")).toBe("stop");
    expect(stopControl("starting")).toBe("stop");
    expect(stopControl("stopping")).toBe("stopping");
    expect(stopControl("stopped")).toBeNull();
    expect(stopControl("failed")).toBeNull();
  });
});

describe("lookups", () => {
  it("finds a worker's workspace on a task", () => {
    const agents = [
      agent("web-worker", {
        workers: [worker("web-worker", { workspaces: [workspace()] })],
      }),
    ];
    expect(workspaceOf(agents, "web-worker", "T-12")).toBe("ws-7");
    expect(workspaceOf(agents, "web-worker", "T-99")).toBeNull();
    expect(workspaceOf(agents, "other", "T-12")).toBeNull();
  });

  it("adds running checks to the step of a live worker whose workspace runs them", () => {
    const run = {
      run: "cr-4",
      purpose: "check" as const,
      proposal: null,
      started_at: 0,
    };
    const agents = [
      agent("web-lead", {
        workers: [
          worker("web-lead", {
            workspaces: [workspace(), workspace({ check_run: run })],
          }),
        ],
      }),
    ];
    expect(runsChecks(agents, "web-lead")).toBe(true);
    expect(runsChecks(agents, "other")).toBe(false);
    const rows = (state: "idle" | "stopped") =>
      teamGroups(
        input({
          agents,
          workers: workerList({
            workers: [workerProcess("web-lead", { state })],
          }),
        }),
      ).flatMap((group) => group.rows);
    expect(rows("idle")[0]?.step).toEqual({
      tool: null,
      text: "waiting for its next turn · running checks",
    });
    expect(rows("stopped")[0]?.step.text).not.toContain("running checks");
    expect(withChecks({ tool: "Bash", text: "" }, true)).toEqual({
      tool: "Bash",
      text: "running checks",
    });
    const step = { tool: null, text: "in a turn" };
    expect(withChecks(step, false)).toBe(step);
  });

  it("picks the open batch of a holder, else its newest", () => {
    const old = batch({ id: "rb-1", state: "submitted" });
    const open = batch({ id: "rb-2" });
    expect(heldBatch([old, open], "review-b3")?.id).toBe("rb-2");
    expect(heldBatch([old], "review-b3")?.id).toBe("rb-1");
    expect(heldBatch([old], "nobody")).toBeNull();
  });

  it("counts the proposals of open batches once and the open tasks of a label", () => {
    const batches = [
      batch({ members: [member("P-3"), member("P-4", { in_batch: false })] }),
      batch({ id: "rb-4", members: [member("P-3")] }),
      batch({ id: "rb-1", state: "closed", members: [member("P-9")] }),
    ];
    expect(batchedProposals(batches)).toEqual(["P-3"]);
    const cards = [
      card("T-1", "frontend"),
      card("T-2", "frontend", "done"),
      card("T-3", "backend"),
    ];
    expect(ownedTasks(cards, "frontend")).toBe(1);
  });
});

describe("notices", () => {
  it("names a connected main agent that fold cannot reach", () => {
    expect(noticeStep(agent("main", { notices: "socket" }))).toBe(null);
    expect(noticeStep(agent("main", { notices: "stdin" }))).toBe(null);
    expect(noticeStep(agent("main", { notices: "unreachable" }))).toEqual({
      tool: null,
      text: "not reachable · reads new messages from its inbox",
    });
    expect(noticeStep(agent("main", { notices: "failing" }))?.text).toBe(
      "notices fail · reads new messages from its inbox",
    );
    expect(
      noticeStep(agent("main", { notices: "unreachable", sessions: 0 })),
    ).toBe(null);
  });
});

describe("teamGroups", () => {
  const areas = [
    areaEntry("web", "frontend", { lead: "web-lead" }),
    areaEntry("api", "api", { model: "sonnet" }),
  ];

  it("puts the main agent first, each area with its lead and task workers, then review", () => {
    const groups = teamGroups(
      input({
        human: "tanim",
        agents: [
          agent("main"),
          agent("web-worker", {
            workers: [worker("web-worker", { workspaces: [workspace()] })],
          }),
        ],
        labels: [{ name: "frontend", color: "slate" }],
        cards: [card("T-12", "frontend"), card("T-13", "frontend")],
        questions: [permissionQuestion({ worker: "web-worker" })],
        steps: { "web-worker": { step: "tool_use", tool: "Edit" } },
        batches: [
          batch({
            holder: "review-b3",
            members: [member("P-3"), member("P-4")],
          }),
        ],
        workers: workerList({
          areas,
          workers: [
            workerProcess("web-lead"),
            workerProcess("web-worker", {
              role: "task_worker",
              started_by: "web-lead",
              tasks: ["T-12", "T-13"],
              model: null,
            }),
            workerProcess("review", { role: "review_lead", area: null }),
            workerProcess("review-b3", {
              role: "reviewer",
              area: null,
              started_by: "review",
            }),
          ],
        }),
      }),
    );
    expect(groups.map((g) => g.key)).toEqual([
      "main",
      "area:web",
      "area:api",
      "review",
    ]);
    const [main, web, api, review] = groups;
    expect(main?.rows[0]).toMatchObject({
      name: "main",
      roleLine: "Main agent · your terminal session",
      bound: { kind: "person", name: "human:tanim" },
      olderFold: false,
      stop: null,
      model: "-",
      session: null,
    });
    expect(web?.label).toEqual({ name: "frontend", color: "slate" });
    expect(web?.owned).toBe(2);
    expect(web?.rows.map((r) => [r.name, r.child])).toEqual([
      ["web-lead", false],
      ["web-worker", true],
    ]);
    expect(web?.rows[0]?.bound).toEqual({ kind: "text", text: "2 tasks" });
    expect(web?.rows[1]).toMatchObject({
      role: "Task worker",
      roleLine: "Task worker",
      asks: true,
      model: "-",
      bound: { kind: "ids", text: "T-12 · ws-7, T-13", batch: null },
      step: { tool: "Edit", text: "" },
      session: { short: "0f8e2c1a" },
    });
    expect(api?.label).toEqual({ name: "api", color: "stone" });
    expect(api?.rows).toEqual([]);
    expect(api?.profile).toEqual({
      facts: ["model sonnet"],
      instructions: null,
    });
    expect(web?.profile).toEqual({ facts: [], instructions: null });
    expect(main?.profile.facts).toEqual([]);
    expect(review?.profile.facts).toEqual([]);
    expect(review?.rows[0]?.bound).toEqual({
      kind: "text",
      text: "2 proposals",
    });
    expect(review?.rows[1]?.bound).toEqual({
      kind: "ids",
      text: "rb-3 · P-3, P-4",
      batch: "rb-3",
    });
    expect(web && areaNote(web)).toBe("area web · lead owns 2 tasks");
    expect(web && instructionsSubject(web)).toBe("the web instructions");
    expect(hasNoLeads(groups)).toBe(false);
    expect(isEmptyTeam(groups)).toBe(false);
    expect(mainAgentName(groups)).toBe("main");
  });

  it("puts the supervised main in the main group with a lead's controls", () => {
    const groups = teamGroups(
      input({
        human: "tanim",
        agents: [agent("main"), agent("web-lead")],
        workers: workerList({
          areas,
          workers: [
            workerProcess("main", {
              role: "main",
              area: null,
              state: "idle",
              started_by: "fold",
              previous_sessions: [
                {
                  session_id: "11111111-2222-4333-8444-555555555555",
                  reason: "handoff",
                  ended_at: 1,
                },
              ],
            }),
            workerProcess("web-lead", { state: "idle" }),
          ],
        }),
      }),
    );
    expect(groups.map((g) => g.key)).toEqual(["main", "area:web", "area:api"]);
    const [main, web] = groups;
    expect(main?.rows).toHaveLength(1);
    expect(main?.rows[0]).toMatchObject({
      name: "main",
      role: "Main agent",
      roleLine: "Main agent · supervised by fold · 1 earlier session",
      pill: { label: "idle", tone: "idle" },
      bound: { kind: "text", text: "-" },
      stop: "stop",
      stopNote: MAIN_STOP_NOTE,
      restart: true,
      supervised: true,
      session: { short: "0f8e2c1a" },
    });
    expect(web?.rows.map((r) => r.name)).toEqual(["web-lead"]);
    expect(web?.rows[0]?.stopNote).toBeNull();
    expect(main && isSupervisedMain(main)).toBe(true);
    expect(main && mainNote(main)).toBe(
      "supervised by fold · answers in the web app",
    );
    expect(web && isSupervisedMain(web)).toBe(false);
    expect(hasNoLeads(groups)).toBe(false);
    expect(mainAgentName(groups)).toBe("main");

    const stoppedMain = workerProcess("main", {
      role: "main",
      area: null,
      state: "stopped",
    });
    const stopped = teamGroups(
      input({
        agents: [agent("main")],
        workers: workerList({ workers: [stoppedMain], main_supervised: true }),
      }),
    );
    expect(stopped[0]?.rows).toHaveLength(1);
    expect(stopped[0]?.rows[0]).toMatchObject({
      stop: null,
      restart: true,
      supervised: true,
    });
    const interactive = teamGroups(input({ agents: [agent("main")] }));
    expect(interactive[0] && isSupervisedMain(interactive[0])).toBe(false);
    expect(interactive[0] && mainNote(interactive[0])).toBe(
      "your terminal session",
    );
  });

  it("shows the terminal session once the setting no longer has fold run the main agent", () => {
    const stoppedMain = workerProcess("main", {
      role: "main",
      area: null,
      state: "stopped",
    });
    const off = teamGroups(
      input({
        agents: [agent("main")],
        workers: workerList({ workers: [stoppedMain] }),
      }),
    );
    expect(off.map((g) => g.key)).toEqual(["main"]);
    expect(off[0]?.rows).toHaveLength(1);
    expect(off[0]?.rows[0]).toMatchObject({
      name: "main",
      roleLine: "Main agent · your terminal session",
      supervised: false,
      stop: null,
      restart: false,
    });
    expect(off[0] && mainNote(off[0])).toBe("your terminal session");

    const running = workerProcess("main", {
      role: "main",
      area: null,
      state: "working",
    });
    expect(showsSupervisedMain(running, false)).toBe(true);
    expect(showsSupervisedMain(stoppedMain, false)).toBe(false);
    expect(
      showsSupervisedMain({ ...stoppedMain, state: "failed" }, false),
    ).toBe(false);
    expect(showsSupervisedMain(stoppedMain, true)).toBe(true);
    expect(showsSupervisedMain(workerProcess("web-lead"), true)).toBe(false);
  });

  it("words the bound column of workers with nothing bound", () => {
    const groups = teamGroups(
      input({
        workers: workerList({
          workers: [
            workerProcess("lost-lead", { area: "gone" }),
            workerProcess("lost-worker", { role: "task_worker", area: null }),
            workerProcess("review", { role: "review_lead", area: null }),
            workerProcess("review-b9", {
              role: "reviewer",
              area: null,
              proposals: ["P-7"],
            }),
            workerProcess("review-b8", { role: "reviewer", area: null }),
          ],
        }),
      }),
    );
    const rows = groups.flatMap((g) => g.rows);
    const bound = (name: string) => rows.find((r) => r.name === name)?.bound;
    expect(bound("lost-lead")).toEqual({ kind: "text", text: "-" });
    expect(bound("lost-worker")).toEqual({ kind: "text", text: "-" });
    expect(bound("review")).toEqual({ kind: "text", text: "-" });
    expect(bound("review-b9")).toEqual({
      kind: "ids",
      text: "P-7",
      batch: null,
    });
    expect(bound("review-b8")).toEqual({ kind: "text", text: "-" });
    const unnamed = groups.find((g) => g.key === "area:");
    expect(unnamed?.area).toBeNull();
    expect(unnamed?.label).toBeNull();
    expect(unnamed && areaNote(unnamed)).toBe("area");
    expect(unnamed && instructionsSubject(unnamed)).toBe(
      "the area instructions",
    );
    expect(unnamed?.rows.map((r) => r.child)).toEqual([true]);
  });

  it("puts a task worker another worker started under the last lead", () => {
    const groups = teamGroups(
      input({
        workers: workerList({
          areas: [areaEntry("web", "web", { lead: "b" })],
          workers: [
            workerProcess("a", { state: "stopped" }),
            workerProcess("b"),
            workerProcess("c", { role: "task_worker", started_by: "main" }),
            workerProcess("d", { role: "task_worker", started_by: "a" }),
            workerProcess("e", { role: "task_worker", started_by: "a/sub" }),
          ],
        }),
      }),
    );
    expect(groups[0]?.rows.map((r) => r.name)).toEqual([
      "a",
      "d",
      "e",
      "b",
      "c",
    ]);
    expect(groups[0] && areaNote(groups[0])).toBe("area · lead owns 0 tasks");
  });

  it("tells an empty team and a team without leads apart", () => {
    expect(isEmptyTeam(teamGroups(input()))).toBe(true);
    const onlyMain = teamGroups(
      input({
        agents: [agent("main", { presence: "offline" })],
        workers: workerList({
          areas: [areaEntry("web", "web")],
        }),
      }),
    );
    expect(isEmptyTeam(onlyMain)).toBe(false);
    expect(hasNoLeads(onlyMain)).toBe(true);
    expect(onlyMain[0]?.rows[0]?.bound).toEqual({ kind: "text", text: "-" });
    expect(onlyMain[0]?.rows[0]?.pill.label).toBe("offline");
    expect(mainAgentName([])).toBe("main");
    const mainRow = onlyMain[0]?.rows[0];
    expect(mainRow && opensToSession(mainRow)).toBe(false);
    const groups = teamGroups(
      input({
        agents: [agent("main")],
        labels: [{ name: "frontend", color: "sage" }],
        workers: workerList({
          areas: [areaEntry("web", "frontend"), areaEntry("ops", "infra")],
          workers: [
            workerProcess("web-lead", { role: "area_lead", area: "web" }),
            workerProcess("review-lead", { role: "review_lead" }),
            workerProcess("loose", { role: "task_worker", area: null }),
          ],
        }),
      }),
    );
    expect(groups.map(groupName)).toEqual([
      "Main agent",
      "frontend",
      "infra",
      "No area",
      "Review",
    ]);
    const leadRow = groups[1]?.rows[0];
    expect(leadRow && opensToSession(leadRow)).toBe(true);
  });

  it("finds the row of the worker that asks a question", () => {
    const questions = [permissionQuestion({ id: "pq-3", worker: "web-lead" })];
    const groups = teamGroups(
      input({
        questions,
        workers: workerList({ workers: [workerProcess("web-lead")] }),
      }),
    );
    expect(askingRow(groups, questions, "pq-3")?.name).toBe("web-lead");
    expect(askingRow(groups, questions, "pq-9")).toBeNull();
  });
});

describe("team account column and filters", () => {
  const route = (account: string, running = true) => ({
    account,
    native: false,
    running,
    runtime: "claude" as const,
  });
  const workers = [
    workerProcess("web-lead", { route: route("work-b") }),
    workerProcess("web-1", {
      role: "task_worker",
      route: route("work-a", false),
      waits_for: "usage_limit",
      state: "idle",
    }),
    workerProcess("web-2", { role: "task_worker", route: route("work-a") }),
    workerProcess("web-3", {
      role: "task_worker",
      parked: { by: "web-lead", since: 1, wait_for: "my go" },
      state: "stopped",
    }),
  ];
  const groups = () =>
    teamGroups(
      input({
        workers: workerList({
          workers,
          providers: [
            providerAccount("anthropic", "work-b", ["work-a", "work-b"]),
          ],
        }),
        questions: [permissionQuestion({ worker: "web-2" })],
      }),
    );

  it("names the account of the latest launch beside a different selection", () => {
    const rows = groups()[0]?.rows ?? [];
    expect(rows.map((row) => row.account)).toEqual([
      { name: "work-b", running: true, selected: null },
      { name: "work-a", running: false, selected: "work-b" },
      { name: "work-a", running: true, selected: "work-b" },
      null,
    ]);
    expect(rows.map((row) => row.waiting)).toEqual([false, true, true, true]);
    expect(accountCell(rows[0]?.account ?? null)).toEqual({
      name: "work-b",
      note: null,
    });
    expect(accountCell(rows[1]?.account ?? null)).toEqual({
      name: "work-a",
      note: "last launch · selected work-b",
    });
    expect(accountCell(null)).toEqual({ name: "-", note: null });
    expect(teamAccounts(groups())).toEqual(["work-a", "work-b"]);
  });

  it("keeps only the rows a filter matches, and leaves out a group without one", () => {
    const all = groups();
    expect(isFilteredTeam({})).toBe(false);
    expect(filterTeam(all, {})).toEqual(all);
    const names = (filter: Parameters<typeof filterTeam>[1]) =>
      filterTeam(all, filter).flatMap((group) =>
        group.rows.map((row) => row.name),
      );
    expect(names({ account: "work-a" })).toEqual(["web-1", "web-2"]);
    expect(names({ waiting: true })).toEqual(["web-1", "web-2", "web-3"]);
    expect(names({ waiting: true, account: "work-a" })).toEqual([
      "web-1",
      "web-2",
    ]);
    expect(names({ agent: "web-3" })).toEqual(["web-3"]);
    expect(isFilteredTeam({ agent: "web-3" })).toBe(true);
    expect(filterTeam(all, { account: "nobody" })).toEqual([]);
  });
});
