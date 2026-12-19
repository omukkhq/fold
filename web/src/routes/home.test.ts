import { QueryClient } from "@tanstack/react-query";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { keys } from "@/api/keys";
import { daemon, ok, refuse } from "@/test/daemon";
import { readProjectHome } from "./home";

vi.mock("@/api/client", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/api/client")>();
  const { daemon: fake } = await import("@/test/daemon");
  return { ...real, api: fake.api };
});

const P = "/api/v1/projects/demo";

function summary(goal: string, active: number | null) {
  return {
    goal,
    version: 1,
    outcome: goal,
    owner: "human:ana",
    created_by: "human:ana",
    created_at: 1,
    review: {
      active_version: active,
      submitted_by: null,
      submitted_at: null,
      decision: active === null ? null : "approve",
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
  it("opens the board of a project without goals", async () => {
    daemon.on(`GET ${P}/goals`, ok({ goals: [], next: null }));
    expect(await readProjectHome(new QueryClient(), "demo")).toBe("board");
  });

  it("opens the board while every goal is a draft or waits for approval", async () => {
    daemon.on(
      `GET ${P}/goals`,
      ok({ goals: [summary("G-1", null), summary("G-2", null)], next: null }),
    );
    expect(await readProjectHome(new QueryClient(), "demo")).toBe("board");
  });

  it("reads later pages until an approved goal shows, and keeps them for the Goals screen", async () => {
    daemon.on(`GET ${P}/goals`, (call) =>
      call.path.includes("after=G-1")
        ? ok({ goals: [summary("G-2", 1)], next: "G-2" })
        : ok({ goals: [summary("G-1", null)], next: "G-1" }),
    );
    const client = new QueryClient();
    expect(await readProjectHome(client, "demo")).toBe("goals");
    expect(daemon.calls.map((call) => call.path)).toEqual([
      `${P}/goals`,
      `${P}/goals?after=G-1`,
    ]);
    const cached = client.getQueryData<{ pages: unknown[] }>(
      keys.goals("demo"),
    );
    expect(cached?.pages).toHaveLength(2);
  });

  it("stops at the first page that has an approved goal", async () => {
    daemon.on(
      `GET ${P}/goals`,
      ok({ goals: [summary("G-1", 1)], next: "G-1" }),
    );
    expect(await readProjectHome(new QueryClient(), "demo")).toBe("goals");
    expect(daemon.calls).toHaveLength(1);
  });

  it("opens the board when the goals cannot be read", async () => {
    daemon.on(`GET ${P}/goals`, refuse(503, "project_unavailable"));
    expect(await readProjectHome(new QueryClient(), "demo")).toBe("board");
  });

  it("opens the board when a later page cannot be read", async () => {
    daemon.on(`GET ${P}/goals`, (call) =>
      call.path.includes("after=")
        ? refuse(500, "internal")
        : ok({ goals: [summary("G-1", null)], next: "G-1" }),
    );
    expect(await readProjectHome(new QueryClient(), "demo")).toBe("board");
  });
});
