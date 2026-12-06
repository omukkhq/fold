import { QueryClient } from "@tanstack/react-query";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { daemon, ok, refuse } from "@/test/daemon";
import { taskPlan } from "@/test/payloads";
import { apiErrorCode } from "./errors";
import { keys } from "./keys";
import { planOfTaskQuery, taskPlansQuery } from "./plans";

vi.mock("@/api/client", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/api/client")>();
  const { daemon: fake } = await import("@/test/daemon");
  return { ...real, api: fake.api };
});

const P = "/api/v1/projects/demo";
const plan = taskPlan("billing-v2", { tasks: [{ id: "T-1", key: "api" }] });

beforeEach(() => {
  daemon.reset();
});

describe("plan reads", () => {
  it("reads the published plans under the plans prefix", async () => {
    daemon.on(`GET ${P}/task-plans`, ok({ plans: [plan] }));
    const query = taskPlansQuery("demo");
    expect(await new QueryClient().query(query)).toEqual([plan]);
    expect(query.queryKey).toEqual(keys.taskPlans("demo"));
  });

  it("reads the plan of a task, and null for a task no plan created", async () => {
    daemon.on(`GET ${P}/tasks/T-1/plan`, ok({ plan }));
    daemon.on(`GET ${P}/tasks/T-2/plan`, ok({ plan: null }));
    const client = new QueryClient();
    expect(await client.query(planOfTaskQuery("demo", "T-1"))).toEqual(plan);
    expect(await client.query(planOfTaskQuery("demo", "T-2"))).toBeNull();
    expect(planOfTaskQuery("demo", "T-1").queryKey.slice(0, 2)).toEqual(
      keys.taskPlans("demo"),
    );
  });

  it("passes the daemon's refusal on", async () => {
    daemon.on(`GET ${P}/task-plans`, refuse(404, "project_not_found"));
    await expect(
      new QueryClient().query({
        ...taskPlansQuery("demo"),
        retry: false,
      }),
    ).rejects.toSatisfy((error) => apiErrorCode(error) === "project_not_found");
  });
});
