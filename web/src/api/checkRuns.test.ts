import { beforeEach, describe, expect, it, vi } from "vitest";
import { daemon, ok, refuse } from "@/test/daemon";
import { listCheckRuns } from "./checkRuns";

vi.mock("./client", async () => {
  const { daemon } = await import("@/test/daemon");
  return { api: daemon.api };
});

const empty = { runs: [], queued: [], next_before: null };

describe("listCheckRuns", () => {
  beforeEach(() => {
    daemon.reset();
  });

  it("sends the filters, and the cursor only for a later page", async () => {
    daemon.on("GET /api/v1/projects/:slug/check-runs", ok(empty));
    await listCheckRuns("demo", { changeset: "C-824" }, null);
    await listCheckRuns("demo", { state: "failed" }, "cr-40");
    expect(daemon.calls.map((c) => c.path)).toEqual([
      "/api/v1/projects/demo/check-runs?changeset=C-824",
      "/api/v1/projects/demo/check-runs?state=failed&before=cr-40",
    ]);
  });

  it("rejects with the daemon's code", async () => {
    daemon.on(
      "GET /api/v1/projects/:slug/check-runs",
      refuse(400, "invalid_id"),
    );
    await expect(
      listCheckRuns("demo", { task: "T-0" }, null),
    ).rejects.toMatchObject({ code: "invalid_id" });
  });
});
