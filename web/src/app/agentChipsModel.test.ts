import { describe, expect, it } from "vitest";
import type { ProjectAgent } from "../api/agentBar";
import { agent as baseAgent, claim, worker, workspace } from "../test/agents";
import { INITIAL_STATUS, type LiveStatus } from "../live/status";
import {
  agentStateText,
  checkingCount,
  panelAgents,
  chipPresence,
  chipStateText,
  failedText,
  chipErrorTitle,
  MODEL_UNREACHABLE_TEXT,
  isPaused,
} from "./agentChipsModel";

interface ChipOptions {
  name?: string;
  presence?: ProjectAgent["presence"];
  /** Implementation claims held. */
  working?: number;
  /** Of those, the tasks with a stalled item. */
  stalled?: number;
  /** Of those, the tasks whose workspace runs checks. */
  checking?: number;
}

/** An agent whose single worker holds `working` implementation claims, `stalled` of their tasks stalled. */
const agent = ({
  name = "frontend",
  presence = "active",
  working = 0,
  stalled = 0,
  checking = 0,
}: ChipOptions): ProjectAgent => ({
  ...baseAgent(name, { presence }),
  workers: [
    worker(name, {
      claims: Array.from({ length: working }, (_, i) =>
        claim({ task: `T-${String(i + 1)}` }),
      ),
      workspaces: Array.from({ length: working }, (_, i) =>
        workspace({
          ws: `ws-${String(i + 1)}`,
          task: `T-${String(i + 1)}`,
          check_run:
            i < checking
              ? {
                  run: `cr-${String(i + 1)}`,
                  purpose: "check",
                  proposal: null,
                  started_at: 0,
                }
              : null,
        }),
      ),
    }),
  ],
  attention: Array.from({ length: stalled }, (_, i) => ({
    kind: "stalled" as const,
    task: `T-${String(i + 1)}`,
  })),
});

const status = (patch: Partial<LiveStatus>): LiveStatus => ({
  ...INITIAL_STATUS,
  ...patch,
});

describe("agentStateText", () => {
  it("says not connected for an offline agent", () => {
    expect(agentStateText(agent({ presence: "offline", working: 2 }))).toBe(
      "not connected",
    );
  });

  it("says waiting for a connected agent with no claim", () => {
    expect(agentStateText(agent({ presence: "idle" }))).toBe("waiting");
  });

  it("counts working tasks and adds the stalled ones when there are any", () => {
    expect(agentStateText(agent({ working: 2 }))).toBe("2 working");
    expect(agentStateText(agent({ working: 2, stalled: 1 }))).toBe(
      "2 working · 1 stalled",
    );
  });
});

/** `agent` as fold supervises it, with its process in `state`. */
const supervised = (
  state: NonNullable<ProjectAgent["process"]>["state"],
  options: ChipOptions = {},
  failedReason: string | null = null,
  error: { last_error: string | null; model_unreachable: boolean } = {
    last_error: null,
    model_unreachable: false,
  },
): ProjectAgent => ({
  ...agent({ presence: "offline", ...options }),
  process: {
    state,
    failed_reason: failedReason,
    waits_for: null,
    parked_by: null,
    work_moved_on: false,
    ...error,
  },
});

describe("agentStateText of a supervised agent", () => {
  it("shows the process state instead of the presence it has between turns", () => {
    expect(agentStateText(supervised("idle"))).toBe("idle");
    expect(agentStateText(supervised("starting"))).toBe("starting");
    expect(agentStateText(supervised("stopping"))).toBe("stopping");
    expect(agentStateText(supervised("stopped"))).toBe("stopped");
  });

  it("names whose go a parked worker waits for instead of saying that it stopped", () => {
    const parked = (
      state: "stopped" | "working",
      by: string | null,
    ): ProjectAgent => {
      const base = supervised(state);
      return {
        ...base,
        process:
          base.process === null ? null : { ...base.process, parked_by: by },
      };
    };
    expect(agentStateText(parked("stopped", "web-lead"))).toBe(
      "waits for @web-lead's go",
    );
    expect(agentStateText(parked("stopped", null))).toBe("stopped");
    expect(agentStateText(parked("working", "web-lead"))).toBe("working");
  });

  it("counts the claims of a working one and the stalled tasks of a working or idle one", () => {
    expect(agentStateText(supervised("working"))).toBe("working");
    expect(agentStateText(supervised("working", { working: 2 }))).toBe(
      "2 working",
    );
    expect(
      agentStateText(supervised("working", { working: 2, stalled: 1 })),
    ).toBe("2 working · 1 stalled");
    expect(agentStateText(supervised("idle", { stalled: 1 }))).toBe(
      "idle · 1 stalled",
    );
  });

  it("says that the checks of its tasks run, which is no stall", () => {
    expect(
      agentStateText(supervised("working", { working: 1, checking: 1 })),
    ).toBe("1 working · running checks");
    expect(
      agentStateText(
        supervised("idle", { working: 3, stalled: 1, checking: 2 }),
      ),
    ).toBe("idle · 1 stalled · running checks in 2 tasks");
    expect(checkingCount(agent({ working: 3, checking: 2 }))).toBe(2);
    expect(checkingCount(agent({ working: 3 }))).toBe(0);
  });

  it("says that a process whose turns fail cannot reach the model unless it failed for a reason the chip names, with Claude Code's error as the tooltip", () => {
    const failing = { last_error: "Invalid key", model_unreachable: true };
    for (const state of ["idle", "working", "failed"] as const) {
      expect(agentStateText(supervised(state, {}, null, failing))).toBe(
        MODEL_UNREACHABLE_TEXT,
      );
    }
    expect(
      agentStateText(supervised("failed", {}, "fld_missing", failing)),
    ).toBe("failed: fld not found");
    expect(agentStateText(supervised("failed", {}, "exited", failing))).toBe(
      MODEL_UNREACHABLE_TEXT,
    );
    expect(chipErrorTitle(supervised("idle", {}, null, failing))).toBe(
      "Invalid key",
    );
    expect(chipErrorTitle(supervised("idle"))).toBeUndefined();
    expect(chipErrorTitle(agent({ presence: "active" }))).toBeUndefined();
  });

  it("says that a process whose turn waits for the network, a usage limit or a working login waits, never that it fails", () => {
    const waiting = (waits: "network" | "usage_limit" | "login") => ({
      ...supervised("idle", { stalled: 1 }),
      process: {
        state: "idle" as const,
        failed_reason: null,
        last_error: "API Error",
        model_unreachable: false,
        parked_by: null,
        waits_for: waits,
        work_moved_on: false,
      },
    });
    expect(agentStateText(waiting("network"))).toBe(
      "waiting for the network · 1 stalled",
    );
    expect(agentStateText(waiting("usage_limit"))).toBe(
      "waits for the usage limit reset · 1 stalled",
    );
    expect(agentStateText(waiting("login"))).toBe(
      "waits for a working login · 1 stalled",
    );
  });

  it("names the failures a person can act on", () => {
    expect(agentStateText(supervised("failed", {}, "mcp_unavailable"))).toBe(
      "failed: no fold connection",
    );
    expect(agentStateText(supervised("failed", {}, "fld_missing"))).toBe(
      "failed: fld not found",
    );
    expect(agentStateText(supervised("failed", {}, "claude_not_found"))).toBe(
      "failed: claude not found",
    );
    expect(agentStateText(supervised("failed", {}, "account_not_found"))).toBe(
      "failed: account not found",
    );
    expect(agentStateText(supervised("failed", {}, "disk_full"))).toBe(
      "failed: disk full",
    );
    const full = supervised("failed", {}, "disk_full");
    const movedOn: ProjectAgent = {
      ...full,
      process: full.process && { ...full.process, work_moved_on: true },
    };
    expect(agentStateText(movedOn)).toBe("ended");
    expect(
      agentStateText(supervised("failed", {}, "account_runtime_mismatch")),
    ).toBe("failed: no login of its harness");
    expect(agentStateText(supervised("failed", {}, "exited"))).toBe("failed");
    expect(failedText(null)).toBe("failed");
    expect(failedText("omp_effort_not_listed")).toBe(
      "failed: effort not listed for the model",
    );
    expect(failedText("omp_protocol")).toBe(
      "failed: omp sent what fold refuses",
    );
    expect(failedText("claude_permission_mode")).toBe(
      "failed: not in auto mode",
    );
  });

  it("reads a live session by the presence rules once the process has ended, and the process without one", () => {
    const session = (
      state: "stopped" | "failed",
      presence: ProjectAgent["presence"],
    ): ProjectAgent => ({
      ...supervised(state, { working: 1 }, "fld_missing"),
      presence,
    });
    expect(agentStateText(session("failed", "active"))).toBe("1 working");
    expect(chipPresence(session("failed", "active"), false)).toBe("active");
    expect(agentStateText(session("stopped", "idle"))).toBe("1 working");
    expect(chipPresence(session("stopped", "idle"), false)).toBe("idle");
    expect(agentStateText(session("failed", "offline"))).toBe(
      "failed: fld not found",
    );
    expect(chipPresence(session("failed", "offline"), false)).toBe("offline");
    expect(agentStateText(session("stopped", "offline"))).toBe("stopped");
    const running = { ...supervised("idle"), presence: "active" as const };
    expect(agentStateText(running)).toBe("idle");
    expect(chipPresence(running, false)).toBe("idle");
  });

  it("still reads paused while the project is paused", () => {
    expect(
      chipStateText(supervised("idle"), status({ state: "live" }), 0, true),
    ).toBe("paused");
  });
});

describe("chipPresence", () => {
  it("draws a supervised agent's dot from its process and any other agent's from its presence", () => {
    expect(chipPresence(agent({ presence: "idle" }), false)).toBe("idle");
    expect(chipPresence(supervised("starting"), false)).toBe("active");
    expect(chipPresence(supervised("working"), false)).toBe("active");
    expect(chipPresence(supervised("idle"), false)).toBe("idle");
    expect(chipPresence(supervised("stopping"), false)).toBe("idle");
    expect(chipPresence(supervised("stopped"), false)).toBe("offline");
    expect(chipPresence(supervised("failed"), false)).toBe("offline");
  });

  it("draws every agent but the main agent offline while the project is paused, whatever state its row kept", () => {
    expect(chipPresence(supervised("working"), true)).toBe("offline");
    expect(chipPresence(supervised("idle"), true)).toBe("offline");
    expect(chipPresence(agent({ presence: "active" }), true)).toBe("offline");
    const main = { ...agent({ presence: "active" }), tags: ["main"] };
    expect(chipPresence(main, true)).toBe("active");
  });
});

describe("chipStateText", () => {
  const now = new Date(2026, 9, 15, 14, 20, 0).getTime();
  const synced = new Date(2026, 9, 15, 14, 12, 31).getTime();

  it("shows the counts while the stream is live", () => {
    expect(
      chipStateText(
        agent({ working: 2 }),
        status({ state: "live" }),
        now,
        false,
      ),
    ).toBe("2 working");
  });

  it("shows a dash before the first connection", () => {
    expect(
      chipStateText(agent({ working: 2 }), INITIAL_STATUS, now, false),
    ).toBe("—");
  });

  it("shows the time of the last sync to the minute while reconnecting", () => {
    expect(
      chipStateText(
        agent({ working: 2 }),
        status({ state: "reconnecting", lastEventAt: synced }),
        now,
        true,
      ),
    ).toBe("as of 14:12");
  });

  it("shows a dash while reconnecting when nothing was ever synced", () => {
    expect(
      chipStateText(agent({}), status({ state: "reconnecting" }), now, false),
    ).toBe("—");
  });

  it("says paused for every agent but the main agent while the project is paused", () => {
    const live = status({ state: "live" });
    expect(chipStateText(agent({ working: 2 }), live, now, true)).toBe(
      "paused",
    );
    const main = { ...agent({ name: "main", working: 1 }), tags: ["main"] };
    expect(chipStateText(main, live, now, true)).toBe("1 working");
  });
});

describe("isPaused", () => {
  it("reads the overview's paused_since", () => {
    expect(isPaused(undefined)).toBe(false);
    expect(isPaused(null)).toBe(false);
    expect(isPaused(1_792_000_000_000)).toBe(true);
  });
});

describe("panelAgents", () => {
  it("puts connected agents first and keeps the API order inside each group, without changing the input", () => {
    const input = [
      agent({ name: "review", presence: "offline" }),
      agent({ name: "zed", presence: "idle" }),
      agent({ name: "backend", presence: "active" }),
    ];
    expect(panelAgents(input, false).map((a) => a.name)).toEqual([
      "zed",
      "backend",
      "review",
    ]);
    expect(input[0]?.name).toBe("review");
  });

  it("keeps a chip in place when its agent turns from active to idle", () => {
    const before = [
      agent({ name: "frontend", presence: "active" }),
      agent({ name: "backend", presence: "active" }),
    ];
    const after = [
      agent({ name: "frontend", presence: "idle" }),
      agent({ name: "backend", presence: "active" }),
    ];
    expect(panelAgents(after, false).map((a) => a.name)).toEqual(
      panelAgents(before, false).map((a) => a.name),
    );
  });

  it("puts a supervised agent with a running process among the connected ones", () => {
    const input = [
      { ...supervised("failed"), name: "web-lead" },
      agent({ name: "main", presence: "offline" }),
      { ...supervised("idle"), name: "api-lead" },
    ];
    expect(panelAgents(input, false).map((a) => a.name)).toEqual([
      "api-lead",
      "web-lead",
      "main",
    ]);
  });

  it("puts the paused agents after the main agent while the project is paused", () => {
    const input = [
      { ...supervised("working"), name: "web-lead" },
      { ...agent({ name: "main", presence: "active" }), tags: ["main"] },
      { ...supervised("idle"), name: "api-lead" },
    ];
    expect(panelAgents(input, true).map((a) => a.name)).toEqual([
      "main",
      "web-lead",
      "api-lead",
    ]);
  });

  it("lists every agent, connected ones first", () => {
    const input = [
      agent({ name: "a", presence: "offline" }),
      agent({ name: "b" }),
      agent({ name: "c", presence: "idle" }),
      agent({ name: "d" }),
      agent({ name: "e" }),
    ];
    const shown = panelAgents(input, false);
    expect(shown.map((a) => a.name)).toEqual(["b", "c", "d", "e", "a"]);
  });
});
