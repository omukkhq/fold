import { describe, expect, it } from "vitest";
import type { AgentView } from "@/api/agents";
import { agent } from "@/test/agents";
import { workerProcess } from "@/test/workers";
import { RECENT_STOPPED, agentsSummary, teamScopeNote } from "./scope";

function withProcess(name: string, state: "stopped" | "working"): AgentView {
  return agent(name, {
    process: {
      state,
      failed_reason: null,
      last_error: null,
      model_unreachable: false,
      waits_for: null,
      parked_by: null,
      work_moved_on: false,
    },
  });
}

const stoppedAgents = (n: number) =>
  Array.from({ length: n }, (_, i) => withProcess(`a${String(i)}`, "stopped"));
const stoppedWorkers = (n: number) =>
  Array.from({ length: n }, (_, i) =>
    workerProcess(`w${String(i)}`, { state: "stopped" }),
  );

describe("teamScopeNote", () => {
  it("is silent while every stopped row fits under the daemon's limit", () => {
    expect(
      teamScopeNote(
        [...stoppedAgents(RECENT_STOPPED - 1), withProcess("main", "working")],
        stoppedWorkers(RECENT_STOPPED - 1),
      ),
    ).toBeNull();
    expect(teamScopeNote([], [])).toBeNull();
  });

  it("says that older ended agents are not listed once the stopped agents reach the limit", () => {
    expect(teamScopeNote(stoppedAgents(RECENT_STOPPED), [])).toBe(
      "Older ended agents are not listed.",
    );
  });

  it("says that older stopped workers are not listed once the stopped workers reach the limit", () => {
    expect(teamScopeNote([], stoppedWorkers(RECENT_STOPPED))).toBe(
      "Older stopped workers are not listed.",
    );
  });

  it("names both when both reach the limit", () => {
    expect(
      teamScopeNote(
        stoppedAgents(RECENT_STOPPED),
        stoppedWorkers(RECENT_STOPPED),
      ),
    ).toBe("Older ended agents and stopped workers are not listed.");
  });

  it("counts running processes as listed, never as stopped", () => {
    const running = Array.from({ length: 9 }, (_, i) =>
      withProcess(`r${String(i)}`, "working"),
    );
    expect(teamScopeNote(running, [])).toBeNull();
  });
});

describe("agentsSummary", () => {
  it("counts the listed agents, never all agents", () => {
    expect(agentsSummary(3, 8)).toBe("3 working · 8 listed");
  });
});
