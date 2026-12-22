import { describe, expect, it } from "vitest";
import { ApiError } from "@/api/errors";
import type { RoleEntry, WorkerList } from "@/api/workers";
import { providerAccount, workerList, workerProcess } from "@/test/workers";
import {
  blockedRole,
  changeRole,
  changesRole,
  conflictingRole,
  consentText,
  destination,
  effortOnRuntime,
  effortOptions,
  effortText,
  loginBlock,
  missingModel,
  modelEntry,
  modelOnRuntime,
  offersOmp,
  ompModelOptions,
  parseEffort,
  roleRepairs,
  runtimeOptions,
  settingsFailure,
  shownEffort,
} from "./agentModel";

const reviewer: RoleEntry = {
  role: "reviewer",
  runtime: "claude",
  runtime_choices: ["claude", "omp"],
  model: "sonnet",
  cache_ttl: "1h",
  effort: null,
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
        efforts: [],
      },
      {
        selector: "zai/glm-5",
        provider: "zai",
        name: "GLM 5",
        priced: false,
        efforts: [],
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

  it("offers the runtime's efforts, for omp only those the model lists, and keeps the saved one", () => {
    const values = (options: { value: string }[]) =>
      options.map((option) => option.value);
    expect(
      values(effortOptions(list(), "claude", null, undefined, null)),
    ).toEqual(["", "low", "medium", "high", "xhigh", "max"]);
    const models = [
      {
        selector: "anthropic/claude-haiku-4-5",
        provider: "anthropic",
        name: "Claude Haiku 4.5",
        priced: true,
        efforts: ["minimal", "low", "medium", "high", "xhigh"] as const,
      },
    ].map((model) => ({ ...model, efforts: [...model.efforts] }));
    expect(
      values(
        effortOptions(
          list(),
          "omp",
          "anthropic/claude-haiku-4-5",
          models,
          null,
        ),
      ),
    ).toEqual(["", "minimal", "low", "medium", "high", "xhigh"]);
    // A model omp has not listed yet offers every omp effort; a save checks the model's own list.
    expect(
      values(effortOptions(list(), "omp", "zai/glm-5", models, null)),
    ).toHaveLength(7);
    const kept = effortOptions(
      list(),
      "omp",
      "anthropic/claude-haiku-4-5",
      models,
      "max",
    );
    expect(kept.at(-1)).toEqual({
      value: "max",
      label: "max (not taken by this model)",
    });
    expect(
      effortOptions(list(), "claude", null, undefined, "minimal").at(-1),
    ).toEqual({
      value: "minimal",
      label: "minimal (not taken by this runtime)",
    });
    expect(effortOptions(list(), "claude", null, undefined, null)[0]).toEqual({
      value: "",
      label: "Default",
    });
  });

  it("keeps an effort across a runtime change only while the new runtime takes it", () => {
    expect(effortOnRuntime(list(), "minimal", "claude")).toBeNull();
    expect(effortOnRuntime(list(), "minimal", "omp")).toBe("minimal");
    expect(effortOnRuntime(list(), "high", "claude")).toBe("high");
    expect(effortOnRuntime(list(), null, "omp")).toBeNull();
    expect(parseEffort(list(), "xhigh")).toBe("xhigh");
    expect(parseEffort(list(), "")).toBeNull();
    expect(parseEffort(list(), "auto")).toBeNull();
    expect(effortText("medium")).toBe("Effort medium");
    expect(effortText(null)).toBe("Default effort");
  });

  it("shows a draft's effort, fold's default included, and else the saved one", () => {
    const saved = { effort: "high" as const };
    expect(shownEffort(saved, undefined)).toBe("high");
    expect(shownEffort(saved, {})).toBe("high");
    expect(shownEffort(saved, { effort: null })).toBeNull();
    expect(shownEffort(saved, { effort: "low" })).toBe("low");
  });

  it("treats an effort-only edit as a change and a stale effort as a conflict", () => {
    const same = changeRole(list(), reviewer, "claude", "sonnet");
    expect(changesRole(same)).toBe(false);
    const medium = changeRole(list(), reviewer, "claude", "sonnet", "medium");
    expect(changesRole(medium)).toBe(true);
    expect(medium.expected_effort).toBeNull();
    expect(conflictingRole(list(), medium)).toBe(false);
    const saved = list({ roles: [{ ...reviewer, effort: "high" }] });
    expect(conflictingRole(saved, medium)).toBe(true);
    expect(
      settingsFailure(new ApiError("omp_effort_not_listed", "x")).text,
    ).toContain("effort");
  });

  it("asks for a model only on a runtime without a role default, and never picks one", () => {
    expect(modelEntry(list(), "omp")).toEqual({ required: true });
    expect(modelEntry(list(), "claude")).toEqual({ required: false });
    expect(modelEntry(list({ runtimes: [] }), "omp")).toEqual({
      required: false,
    });
    const typed = list({
      runtimes: [
        { runtime: "omp", provider: null, requires_model: true, efforts: [] },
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
    expect(changeRole(list(), reviewer, "omp", "openai-codex/m")).toEqual({
      role: "reviewer",
      runtime: "omp",
      model: "openai-codex/m",
      effort: null,
      expected_runtime: "claude",
      expected_model: "sonnet",
      expected_effort: null,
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

  it("offers the runtimes the daemon lists for a role and keeps a saved one", () => {
    expect(runtimeOptions(reviewer)).toEqual(["claude", "omp"]);
    expect(
      runtimeOptions({ runtime: "claude", runtime_choices: ["claude"] }),
    ).toEqual(["claude"]);
    expect(
      runtimeOptions({ runtime: "omp", runtime_choices: ["claude"] }),
    ).toEqual(["claude", "omp"]);
    expect(offersOmp([reviewer])).toBe(true);
    expect(
      offersOmp([
        { ...reviewer, role: "task_worker", runtime_choices: ["claude"] },
      ]),
    ).toBe(false);
    expect(offersOmp([])).toBe(false);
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
      blockedRole(
        list({ main_supervised: true }),
        { ...reviewer, role: "main", runtime_choices: ["claude"] },
        "omp",
      ),
    ).toBe("This role does not support omp.");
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

describe("roleRepairs", () => {
  const ompModel = "openai-codex/astra";
  const failed = workerProcess("review-1", {
    role: "reviewer",
    state: "failed",
    failed_reason: "spawn",
  });

  it("offers a retry of a failed launch at once, and nothing for a working agent or another role", () => {
    const repairs = roleRepairs(
      list({
        workers: [failed, workerProcess("review-2", { role: "reviewer" })],
      }),
      reviewer,
    );
    expect(repairs).toEqual([
      {
        name: "review-1",
        reason: "Launch failed (spawn)",
        blocked: null,
        accounts: false,
        retry: true,
      },
    ]);
    expect(
      roleRepairs(list({ workers: [failed] }), {
        ...reviewer,
        role: "task_worker",
      }),
    ).toEqual([]);
  });

  it("offers no retry for a failed agent whose work went on without it", () => {
    expect(
      roleRepairs(
        list({ workers: [{ ...failed, work_moved_on: true }] }),
        reviewer,
      ),
    ).toEqual([]);
  });

  it("holds the retry of a launch whose login is missing or of a paused project, and links an account failure to Accounts", () => {
    const missing = workerList({
      providers: [
        providerAccount("anthropic", "work-a", ["work-a"]),
        {
          ...providerAccount("openai-codex", "gpt-1", []),
        },
      ],
      roles: [reviewer],
      workers: [
        workerProcess("review-1", {
          role: "reviewer",
          state: "failed",
          failed_reason: "account_not_found",
          planned_runtime: "omp",
          planned_model: ompModel,
        }),
      ],
    });
    const [repair] = roleRepairs(missing, reviewer);
    expect(repair?.blocked).toBe(
      "Choose an available OpenAI Codex login in Accounts.",
    );
    expect(repair?.accounts).toBe(true);
    expect(loginBlock(missing, "omp", ompModel)).toBe(repair?.blocked);
    const paused = roleRepairs(
      list({
        workers: [
          workerProcess("review-1", {
            role: "reviewer",
            state: "failed",
            failed_reason: "account_disabled",
          }),
        ],
        pause: { paused_since: 1, paused_by: "human:ana" },
      }),
      reviewer,
    );
    expect(paused[0]).toMatchObject({
      blocked: "The project is paused.",
      accounts: true,
      reason: "Launch failed (account_disabled)",
    });
    const unnamed = roleRepairs(
      list({
        workers: [
          workerProcess("review-1", {
            role: "reviewer",
            state: "failed",
            planned_runtime: "omp",
          }),
        ],
      }),
      reviewer,
    );
    expect(unnamed[0]).toMatchObject({
      reason: "Failed",
      blocked: null,
      accounts: false,
    });
    const crashed = roleRepairs(
      list({
        workers: [
          workerProcess("review-1", {
            role: "reviewer",
            state: "failed",
            failed_reason: "exited",
          }),
        ],
      }),
      reviewer,
    );
    expect(crashed[0]).toMatchObject({
      reason: "Process ended unexpectedly (exited)",
      retry: true,
      accounts: false,
    });
  });

  it("links a wait for a login to Accounts without a retry, since fold resumes it", () => {
    expect(
      roleRepairs(
        list({
          workers: [
            workerProcess("review-1", {
              role: "reviewer",
              state: "idle",
              waits_for: "login",
            }),
          ],
        }),
        reviewer,
      ),
    ).toEqual([
      {
        name: "review-1",
        reason:
          "Waits for a working login. fold resumes it once the login works.",
        blocked: null,
        accounts: true,
        retry: false,
      },
    ]);
  });
});
