import { describe, expect, it } from "vitest";
import { ApiError } from "@/api/errors";
import type { RoleEntry, WorkerList } from "@/api/workers";
import { providerAccount, workerList } from "@/test/workers";
import {
  blockedRole,
  changeRole,
  conflictingRole,
  consentText,
  destination,
  missingModel,
  modelEntry,
  modelOnRuntime,
  ompModelOptions,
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
    providers: [
      providerAccount("anthropic", "work-a", ["work-a"]),
      providerAccount("openai-codex", "gpt-1", ["gpt-1"]),
    ],
    roles: [reviewer],
    ...fields,
  });
}

const names = (role: string) => (role === "reviewer" ? "Reviewer" : role);

describe("agentModel", () => {
  it("shows the model as stored, the provider it names and the login the role uses", () => {
    expect(destination(list(), "omp", "openai-codex/gpt-7", "gpt-1")).toBe(
      "omp · openai-codex/gpt-7 · OpenAI Codex · gpt-1 (omp)",
    );
    expect(destination(list(), "claude", null, "")).toBe(
      "Claude Code · Role default · Anthropic · Claude Code's own login",
    );
    expect(
      destination(list(), "omp", "anthropic/claude-opus-5-5", "default"),
    ).toBe("omp · anthropic/claude-opus-5-5 · Anthropic · omp's own login");
    expect(destination(list(), "omp", null, "default")).toBe(
      "omp · Role default · Provider follows the model · omp's own login",
    );
  });

  it("offers the models omp lists and keeps a saved one it no longer lists", () => {
    const models = [
      {
        selector: "anthropic/claude-opus-5-5",
        provider: "anthropic",
        name: "Claude Opus 5.5",
        priced: true,
      },
      {
        selector: "zai/glm-5",
        provider: "zai",
        name: "GLM 5",
        priced: false,
      },
    ];
    expect(ompModelOptions(models, null)).toEqual([
      {
        value: "anthropic/claude-opus-5-5",
        label: "Anthropic · Claude Opus 5.5 (anthropic/claude-opus-5-5)",
      },
      { value: "zai/glm-5", label: "zai · GLM 5 (zai/glm-5) · cost unknown" },
    ]);
    expect(ompModelOptions(models, "openai-codex/gone").at(-1)).toEqual({
      value: "openai-codex/gone",
      label: "openai-codex/gone (not listed by omp)",
    });
    expect(ompModelOptions(models, "zai/glm-5")).toHaveLength(2);
  });

  it("asks for a model only on a runtime without a role default, and never picks one", () => {
    expect(modelEntry(list(), "omp")).toEqual({ required: true });
    expect(modelEntry(list(), "claude")).toEqual({ required: false });
    expect(modelEntry(list({ runtimes: [] }), "omp")).toEqual({
      required: false,
    });
    const typed = list({
      runtimes: [{ runtime: "omp", provider: null, requires_model: true }],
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
    expect(changeRole(list(), reviewer, "omp", "openai-codex/m")).toEqual({
      role: "reviewer",
      runtime: "omp",
      model: "openai-codex/m",
      expected_runtime: "claude",
      expected_model: "sonnet",
      expected_account: "gpt-1",
    });
    expect(
      changeRole(list(), reviewer, "omp", "anthropic/m").expected_account,
    ).toBe("work-a");
    // A provider the project names nowhere runs on omp's own login.
    expect(changeRole(list(), reviewer, "omp", "zai/m").expected_account).toBe(
      "default",
    );
    expect(
      changeRole(list({ limits: null }), reviewer, "omp", "openai-codex/m")
        .expected_account,
    ).toBe("default");
  });

  it("asks consent only for a change of runtime or provider, naming every destination", () => {
    const models = changeRole(list(), reviewer, "claude", "opus");
    expect(consentText(list(), [models], names)).toBeNull();
    const moved = changeRole(list(), reviewer, "omp", "openai-codex/x");
    expect(consentText(list(), [models, moved], names)).toBe(
      "Send the work details, proposal details and diffs of new Reviewer assignments to omp · openai-codex/x · OpenAI Codex · gpt-1 (omp).",
    );
    const onOmp = {
      ...reviewer,
      runtime: "omp" as const,
      model: "openai-codex/x",
    };
    const otherProvider = changeRole(
      list({ roles: [onOmp] }),
      onOmp,
      "omp",
      "anthropic/claude-opus-5-5",
    );
    expect(consentText(list(), [otherProvider], names)).toContain(
      "omp · anthropic/claude-opus-5-5 · Anthropic · work-a",
    );
    const sameProvider = changeRole(
      list({ roles: [onOmp] }),
      onOmp,
      "omp",
      "openai-codex/y",
    );
    expect(consentText(list(), [sameProvider], names)).toBeNull();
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
        list({
          providers: [
            providerAccount("anthropic", "work-a", ["work-a"]),
            providerAccount("openai-codex", "gpt-2", ["gpt-2"]),
          ],
        }),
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
    const gone = list({
      providers: [
        providerAccount("anthropic", "work-a", ["work-a"]),
        providerAccount("openai-codex", "gone", []),
      ],
    });
    expect(blockedRole(gone, reviewer, "omp")).toBeNull();
    expect(blockedRole(gone, reviewer, "omp", "openai-codex/x")).toBe(
      "Choose an available OpenAI Codex login in Accounts.",
    );
    expect(blockedRole(list(), reviewer, "omp", "anthropic/x")).toBe(
      "The Anthropic account work-a has no omp login. Add one with fld account login work-a --provider anthropic --runtime omp on the host, or choose default in Accounts.",
    );
    expect(blockedRole(list(), reviewer, "omp", "zai/x")).toBeNull();
    expect(
      blockedRole(list({ runtimes: [] }), reviewer, "claude", null),
    ).toBeNull();
  });

  it("words a refusal by its code", () => {
    expect(settingsFailure(new Error("offline")).code).toBeNull();
    for (const code of [
      "stale_version",
      "main_not_supervised",
      "account_not_found",
      "account_runtime_mismatch",
      "omp_model_not_listed",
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
    expect(
      settingsFailure(new ApiError("account_runtime_mismatch", "")).text,
    ).toContain("has no login of this role's harness");
    expect(settingsFailure(new ApiError("other", "")).code).toBe("other");
  });
});
