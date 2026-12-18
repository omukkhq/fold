import { describe, expect, it } from "vitest";
import { ApiError } from "@/api/errors";
import type { RoleEntry, WorkerList } from "@/api/workers";
import { workerList } from "@/test/workers";
import {
  blockedRole,
  changeRole,
  conflictingRole,
  consentText,
  destination,
  missingModel,
  modelEntry,
  modelOnRuntime,
  settingsFailure,
} from "./agentModel";

const reviewer: RoleEntry = {
  role: "reviewer",
  runtime: "claude",
  model: "sonnet",
  cache_ttl: "1h",
};

function list(fields: Partial<WorkerList> = {}): WorkerList {
  return workerList({
    account: { account: "work-a", accounts: ["work-a"] },
    openai_account: { account: "gpt-1", accounts: ["gpt-1"] },
    roles: [reviewer],
    ...fields,
  });
}

const names = (role: string) => (role === "reviewer" ? "Reviewer" : role);

describe("agentModel", () => {
  it("shows the model as stored and the provider the daemon pairs with the runtime", () => {
    expect(destination(list(), "omp", "openai-codex/gpt-7", "gpt-1")).toBe(
      "omp · openai-codex/gpt-7 · OpenAI · gpt-1",
    );
    expect(destination(list(), "claude", null, "")).toBe(
      "Claude Code · Role default · Anthropic · Not selected",
    );
    expect(
      destination(list({ runtimes: [] }), "omp", "anthropic/claude", "a"),
    ).toBe("omp · anthropic/claude · Unknown provider · a");
  });

  it("asks for a model only on a runtime without a role default, and never picks one", () => {
    expect(modelEntry(list(), "omp")).toEqual({
      required: true,
      example: "openai-codex/gpt-6.3-astra",
    });
    expect(modelEntry(list(), "claude")).toEqual({
      required: false,
      example: null,
    });
    expect(modelEntry(list({ runtimes: [] }), "omp")).toEqual({
      required: false,
      example: null,
    });
    const typed = list({
      runtimes: [
        {
          runtime: "omp",
          provider: "openai",
          requires_model: true,
          example_model: null,
        },
      ],
    });
    expect(missingModel(typed, changeRole(typed, reviewer, "omp", null))).toBe(
      true,
    );
    expect(modelOnRuntime(reviewer, "omp")).toBeNull();
    expect(modelOnRuntime(reviewer, "claude")).toBe("sonnet");
    const toOmp = changeRole(list(), reviewer, "omp", null);
    expect(missingModel(list(), toOmp)).toBe(true);
    expect(missingModel(list(), { ...toOmp, model: "  " })).toBe(true);
    expect(missingModel(list(), { ...toOmp, model: "openai-codex/x" })).toBe(
      false,
    );
    expect(
      missingModel(list(), changeRole(list(), reviewer, "claude", null)),
    ).toBe(false);
  });

  it("snapshots the destination's selection for the change", () => {
    expect(changeRole(list(), reviewer, "omp", "m")).toEqual({
      role: "reviewer",
      runtime: "omp",
      model: "m",
      expected_runtime: "claude",
      expected_model: "sonnet",
      expected_account: "gpt-1",
    });
    expect(
      changeRole(list({ limits: null }), reviewer, "omp", "m").expected_account,
    ).toBe("");
  });

  it("asks consent only for a change of runtime, naming every destination", () => {
    const models = changeRole(list(), reviewer, "claude", "opus");
    expect(consentText(list(), [models], names)).toBeNull();
    const moved = changeRole(list(), reviewer, "omp", "openai-codex/x");
    expect(consentText(list(), [models, moved], names)).toBe(
      "Send the work details, proposal details and diffs of new Reviewer assignments to omp · openai-codex/x · OpenAI · gpt-1.",
    );
    expect(
      consentText(
        list(),
        [moved, { ...moved, role: "main", expected_account: "" }],
        names,
      ),
    ).toContain(" and of new main assignments to omp");
  });

  it("finds a change that the saved settings or the selection overtook", () => {
    const change = changeRole(list(), reviewer, "omp", "openai-codex/x");
    expect(conflictingRole(list(), change)).toBe(false);
    expect(
      conflictingRole(
        list({ openai_account: { account: "gpt-2", accounts: ["gpt-2"] } }),
        change,
      ),
    ).toBe(true);
    expect(
      conflictingRole(
        list({ roles: [{ ...reviewer, model: "opus" }] }),
        change,
      ),
    ).toBe(true);
    expect(conflictingRole(list({ roles: [] }), change)).toBe(true);
  });

  it("names what blocks a role on a runtime", () => {
    expect(blockedRole(list(), reviewer, "omp")).toBeNull();
    expect(
      blockedRole(list(), { ...reviewer, model_unavailable: true }, "claude"),
    ).toMatch(/model in .fold\/config.toml/);
    expect(
      blockedRole(
        list({ limits: { reviewer: 0, task_worker: 4, max_per_area: null } }),
        reviewer,
        "claude",
      ),
    ).toMatch(/limit of zero/);
    expect(
      blockedRole(list(), { ...reviewer, role: "task_worker" }, "omp"),
    ).toBe("Only reviewers support omp.");
    expect(
      blockedRole(list(), { ...reviewer, omp_blocked: "Remove it." }, "omp"),
    ).toBe("Remove it.");
    expect(blockedRole(list(), { ...reviewer, role: "main" }, "claude")).toBe(
      "Main uses your personal session.",
    );
    expect(
      blockedRole(
        list({ openai_account: { account: "gone", accounts: [] } }),
        reviewer,
        "omp",
      ),
    ).toBe("Choose an available OpenAI login in Accounts.");
    expect(blockedRole(list({ runtimes: [] }), reviewer, "omp")).toBe(
      "Choose an available omp login in Accounts.",
    );
  });

  it("words a refusal by its code", () => {
    expect(settingsFailure(new Error("offline")).code).toBeNull();
    for (const code of [
      "stale_version",
      "main_not_supervised",
      "account_not_found",
      "invalid_config",
      "worker_busy",
      "review_claim_required",
      "invalid_request",
      "project_paused",
    ]) {
      const failure = settingsFailure(new ApiError(code, "the message"));
      expect(failure.code).toBe(code);
      expect(failure.text).not.toContain("the message");
    }
    expect(settingsFailure(new ApiError("other", "")).code).toBe("other");
  });
});
