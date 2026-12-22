import { describe, expect, it, vi } from "vitest";
import { ApiError } from "@/api/errors";
import type { RoleEntry } from "@/api/workers";
import {
  needsItem,
  providerAccount,
  workerList,
  workerProcess,
} from "@/test/workers";
import {
  runSwitchBack,
  SwitchBackError,
  switchBackFailure,
  switchBackPlan,
  switchBackTarget,
  type SwitchBackPlan,
  type SwitchBackTarget,
} from "./switchBackModel";

const ASTRA = "openai-codex/gpt-6.3-astra";

const target: SwitchBackTarget = {
  agent: "builder",
  runtime: "claude",
  model: "sonnet",
  moved: "omp",
};

function role(fields: Partial<RoleEntry> = {}): RoleEntry {
  return {
    role: "task_worker",
    runtime: "omp",
    runtime_choices: ["claude", "omp"],
    model: ASTRA,
    cache_ttl: "1h",
    effort: null,
    ...fields,
  };
}

const failed = workerProcess("builder", {
  role: "task_worker",
  area: null,
  state: "failed",
  planned_runtime: "omp",
  planned_model: ASTRA,
  session_id: "s-2",
});

function list(fields: Parameters<typeof workerList>[0] = {}) {
  return workerList({
    workers: [failed],
    roles: [role()],
    account: { account: "work", accounts: ["default", "work"] },
    providers: [
      providerAccount("anthropic", "work", ["default", "work"]),
      providerAccount("openai-codex", "checker", ["checker"]),
    ],
    ...fields,
  });
}

function plan(fields: Parameters<typeof workerList>[0] = {}): SwitchBackPlan {
  const result = switchBackPlan(target, list(fields));
  if (!("plan" in result)) throw new Error(result.blocked);
  return result.plan;
}

describe("switchBackTarget", () => {
  it("takes the worker and the runtime and model it ran before from an item with the action", () => {
    expect(
      switchBackTarget(
        needsItem({
          kind: "runtime_move_failed",
          agent: "builder",
          runtime: "omp",
          from_runtime: "claude",
          from_model: "sonnet",
          actions: [{ action: "switch_back" }],
        }),
      ),
    ).toEqual(target);
    expect(
      switchBackTarget(
        needsItem({
          kind: "runtime_move_failed",
          agent: "builder",
          from_runtime: "omp",
          actions: [{ action: "switch_back" }],
        }),
      ),
    ).toEqual({ agent: "builder", runtime: "omp", model: null, moved: null });
  });

  it("offers nothing without the action, the agent or the earlier runtime", () => {
    const item = {
      kind: "runtime_move_failed" as const,
      agent: "builder",
      from_runtime: "claude" as const,
      actions: [{ action: "switch_back" as const }],
    };
    expect(switchBackTarget(needsItem({ ...item, actions: [] }))).toBeNull();
    expect(switchBackTarget(needsItem({ ...item, agent: null }))).toBeNull();
    expect(
      switchBackTarget(needsItem({ ...item, from_runtime: undefined })),
    ).toBeNull();
    expect(
      switchBackTarget(needsItem({ ...item, kind: "worker_unreachable" })),
    ).toBeNull();
  });
});

describe("switchBackPlan", () => {
  it("sets the role back on the provider's selected account, confirms the destination and continues the worker's session", () => {
    expect(plan()).toEqual({
      settings: {
        roles: [
          {
            role: "task_worker",
            runtime: "claude",
            model: "sonnet",
            effort: null,
            expected_runtime: "omp",
            expected_model: ASTRA,
            expected_effort: null,
            expected_account: "work",
          },
        ],
        confirm_provider_change: true,
      },
      apply: {
        expected_session: "s-2",
        expected_runtime: "claude",
        expected_model: "sonnet",
        expected_account: "work",
      },
      label: "Switch back to Claude Code",
      description:
        "Sets the role back to Claude Code with sonnet on the work account and starts @builder again there in a new session.",
    });
  });

  it("keeps an effort the earlier runtime takes and drops one it does not", () => {
    expect(
      plan({ roles: [role({ effort: "high" })] }).settings?.roles[0],
    ).toMatchObject({ effort: "high", expected_effort: "high" });
    expect(
      plan({ roles: [role({ effort: "minimal" })] }).settings?.roles[0],
    ).toMatchObject({ effort: null, expected_effort: "minimal" });
  });

  it("names the default account and no model for a role default", () => {
    const result = switchBackPlan(
      { ...target, model: null },
      list({
        providers: [providerAccount("anthropic", "default", ["default"])],
      }),
    );
    expect(result).toMatchObject({
      plan: {
        apply: { expected_model: null, expected_account: "default" },
        description:
          "Sets the role back to Claude Code on the default account and starts @builder again there in a new session.",
      },
    });
  });

  it("skips the settings once the role is back on them, so a switch back that stopped after them goes on", () => {
    expect(
      plan({ roles: [role({ runtime: "claude", model: "sonnet" })] }).settings,
    ).toBeNull();
  });

  it("waits for a list, a listed failed worker, a project that runs and the role of the move", () => {
    const blocked = (value: Parameters<typeof switchBackPlan>[1]) => {
      const result = switchBackPlan(target, value);
      return "blocked" in result ? result.blocked : null;
    };
    expect(blocked(undefined)).toContain("current worker");
    expect(blocked(list({ limits: null }))).toContain("current worker");
    expect(blocked(list({ workers: [] }))).toContain("no longer listed");
    expect(
      blocked(list({ workers: [{ ...failed, state: "working" }] })),
    ).toContain("running again");
    expect(
      blocked(list({ pause: { paused_since: 1, paused_by: "human:ana" } })),
    ).toContain("paused");
    expect(blocked(list({ roles: [] }))).toContain("settings changed");
    expect(
      blocked(list({ roles: [role({ model: "openai-codex/other" })] })),
    ).toContain("settings changed");
    expect(
      blocked(list({ workers: [{ ...failed, planned_runtime: "claude" }] })),
    ).toContain("settings changed");
  });
});

describe("runSwitchBack", () => {
  it("sends the settings, the continue and the restart in order", async () => {
    const order: string[] = [];
    const calls = {
      settings: vi.fn(() => {
        order.push("settings");
        return Promise.resolve();
      }),
      apply: vi.fn(() => {
        order.push("apply");
        return Promise.resolve();
      }),
      restart: vi.fn(() => {
        order.push("restart");
        return Promise.resolve();
      }),
    };
    const ready = plan();
    await runSwitchBack(ready, calls);
    expect(order).toEqual(["settings", "apply", "restart"]);
    expect(calls.settings).toHaveBeenCalledWith(ready.settings);
    expect(calls.apply).toHaveBeenCalledWith(ready.apply);

    order.length = 0;
    await runSwitchBack({ ...ready, settings: null }, calls);
    expect(order).toEqual(["apply", "restart"]);
  });

  it("stops at the first refusal and names its request", async () => {
    const refusal = new Error("refused");
    const restart = vi.fn(() => Promise.resolve());
    const run = runSwitchBack(plan(), {
      settings: () => Promise.resolve(),
      apply: () => Promise.reject(refusal),
      restart,
    });
    await expect(run).rejects.toMatchObject({ step: "apply", error: refusal });
    expect(restart).not.toHaveBeenCalled();
  });
});

describe("switchBackFailure", () => {
  const busy = new ApiError("worker_busy", "busy");

  it("words a refused settings change as Settings → Agents does", () => {
    const stale = new ApiError("stale_version", "x");
    expect(
      switchBackFailure(new SwitchBackError("settings", stale)),
    ).toMatchObject({
      code: "stale_version",
      text: expect.stringContaining("settings changed") as string,
    });
    expect(switchBackFailure(stale).code).toBe("stale_version");
  });

  it("says the role is back when the continue or the restart was refused", () => {
    const applied = switchBackFailure(new SwitchBackError("apply", busy));
    expect(applied.code).toBe("worker_busy");
    expect(applied.text).toMatch(/^The role is back on its earlier settings/);
    const restarted = switchBackFailure(new SwitchBackError("restart", busy));
    expect(restarted.text).toContain("A stop came first");
  });
});
