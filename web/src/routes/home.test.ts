import { beforeEach, describe, expect, it, vi } from "vitest";
import { daemon, ok, refuse } from "@/test/daemon";
import { readProjectHome } from "./home";

vi.mock("@/api/client", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/api/client")>();
  const { daemon: fake } = await import("@/test/daemon");
  return { ...real, api: fake.api };
});

const P = "/api/v1/projects/demo";

function summary(goal: string) {
  return {
    goal,
    version: 2,
    outcome: goal,
    owner: "human:ana",
    created_by: "human:ana",
    created_at: 1,
    review: {
      active_version: 1,
      submitted_by: null,
      submitted_at: null,
      decision: null,
      decided_by: null,
      decided_at: null,
      reason: null,
    },
  };
}

beforeEach(() => {
  daemon.reset();
});

describe("readProjectHome", () => {
  it("opens the board while no goal has an approved version, from one read of one goal", async () => {
    daemon.on(`GET ${P}/goals`, ok({ goals: [], next: null }));
    expect(await readProjectHome("demo")).toBe("board");
    expect(daemon.calls.map((call) => call.path)).toEqual([
      `${P}/goals?filter=approved&limit=1`,
    ]);
  });

  it("opens Goals once any goal has an approved version, whatever page it is on", async () => {
    daemon.on(`GET ${P}/goals`, ok({ goals: [summary("G-9")], next: "G-9" }));
    expect(await readProjectHome("demo")).toBe("goals");
    expect(daemon.calls).toHaveLength(1);
  });

  it("opens the board when the goals cannot be read", async () => {
    daemon.on(`GET ${P}/goals`, refuse(503, "project_unavailable"));
    expect(await readProjectHome("demo")).toBe("board");
  });

  it("leaves an ended session to the sign-in redirect instead of opening the board", async () => {
    daemon.on(`GET ${P}/goals`, refuse(401, "auth_required"));
    await expect(readProjectHome("demo")).rejects.toMatchObject({
      code: "auth_required",
    });
  });
});
