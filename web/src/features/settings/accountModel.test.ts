import { describe, expect, it } from "vitest";
import { ApiError } from "@/api/errors";
import type { ChoiceLogin, ProviderAccount } from "@/api/workers";
import { providerAccount, workerList, workerProcess } from "@/test/workers";
import {
  DEFAULT_ACCOUNT,
  accountFailure,
  accountHint,
  accountOptions,
  canVerify,
  loginBadges,
  loginRows,
  loginUse,
  loginUsed,
  outcomeLine,
  paidCheckText,
  projectAccount,
  providerName,
  providerOf,
  providers,
  retryTargets,
  roleAccount,
  runtimesOf,
  selectedVsRunning,
  shownValue,
  switchBackTarget,
  switchProgress,
  switchSummary,
  verifyBody,
  verifyLabel,
  verifyResult,
  waitingProviders,
} from "./accountModel";

function login(fields: Partial<ChoiceLogin> = {}): ChoiceLogin {
  return {
    runtime: "claude",
    kind: "setup_token",
    paid_check: true,
    status: { state: "active", state_since: null, verified_at: null },
    ...fields,
  };
}

function view(fields: Partial<ProviderAccount> = {}): ProviderAccount {
  const accounts = fields.accounts ?? [DEFAULT_ACCOUNT, "work-a", "work-b"];
  return {
    provider: "anthropic",
    account: DEFAULT_ACCOUNT,
    accounts,
    choices: accounts.map((name) => ({
      name,
      runtimes: name === DEFAULT_ACCOUNT ? [] : ["claude" as const],
      usable: true,
      logins: [],
    })),
    runtimes: ["claude"],
    ...fields,
  };
}

const CODEX: ProviderAccount = {
  provider: "openai-codex",
  account: "gpt-1",
  accounts: [DEFAULT_ACCOUNT, "gpt-1"],
  choices: [
    { name: DEFAULT_ACCOUNT, runtimes: [], usable: true, logins: [] },
    { name: "gpt-1", runtimes: ["omp"], usable: true, logins: [] },
  ],
  runtimes: ["omp"],
};

function refused(code: string): ApiError {
  return new ApiError(code, "");
}

describe("accountModel", () => {
  it("offers default first, then each account, by name only, and keeps a missing one shown", () => {
    expect(accountOptions(view())).toEqual([
      {
        value: DEFAULT_ACCOUNT,
        label: "default",
      },
      { value: "work-a", label: "work-a" },
      { value: "work-b", label: "work-b" },
    ]);
    expect(accountOptions(CODEX).at(-1)).toEqual({
      value: "gpt-1",
      label: "gpt-1",
    });
    const mixed = view({
      accounts: [DEFAULT_ACCOUNT, "work-a", "omp-a", "both"],
      choices: [
        { name: DEFAULT_ACCOUNT, runtimes: [], usable: true, logins: [] },
        { name: "work-a", runtimes: ["claude"], usable: true, logins: [] },
        { name: "omp-a", runtimes: ["omp"], usable: true, logins: [] },
        { name: "both", runtimes: ["claude", "omp"], usable: true, logins: [] },
      ],
    });
    expect(accountOptions(mixed).map((option) => option.label)).toEqual([
      "default",
      "work-a (Claude Code login)",
      "omp-a (omp login)",
      "both (Claude Code and omp logins)",
    ]);
    expect(accountOptions(view({ account: "gone" })).at(-1)).toEqual({
      value: "gone",
      label: "gone (unavailable)",
    });
    expect(accountOptions(view({ account: "work-a" }))).toHaveLength(3);
    expect(accountOptions(view(), "new-login").at(-1)).toEqual({
      value: "new-login",
      label: "new-login",
    });
  });

  it("shows the choice under way, else the project's account", () => {
    expect(shownValue(view(), undefined)).toBe(DEFAULT_ACCOUNT);
    expect(shownValue(view({ account: "work-a" }), undefined)).toBe("work-a");
    expect(shownValue(view({ account: "work-a" }), "work-b")).toBe("work-b");
  });

  it("says what a change does, how to add an account and what a missing one means", () => {
    expect(accountHint(view(), true)).toBe("Saving…");
    expect(accountHint(view(), false)).toContain(
      "new session with the same assignment",
    );
    expect(accountHint(view({ accounts: [DEFAULT_ACCOUNT] }), false)).toContain(
      "fld account login <name>",
    );
    const unavailable = accountHint(view({ account: "reserved" }), false);
    expect(unavailable).toContain("reserved is unavailable");
    expect(unavailable).toContain("fld account list");
    expect(unavailable).toContain("fld account login <new-name>");
    expect(unavailable).not.toContain("fld account login reserved");
    // A host without Claude Code's own login lists no default, and a project that still names it needs that login.
    expect(
      accountHint(
        view({ accounts: ["work-a"], account: DEFAULT_ACCOUNT }),
        false,
      ),
    ).toContain("claude auth login");
    expect(accountHint(view({ accounts: [] }), false)).toContain(
      "claude auth login",
    );
    expect(accountHint(CODEX, false, "openai-codex")).toContain(
      "default is omp's own login for OpenAI Codex",
    );
    expect(
      accountHint({ ...CODEX, account: "gone" }, false, "openai-codex"),
    ).toContain(
      "fld account login <name> --provider openai-codex --runtime omp",
    );
    const other = view({
      account: "omp-a",
      choices: [
        { name: "omp-a", runtimes: ["omp"], usable: false, logins: [] },
      ],
    });
    expect(accountHint(other, false)).toBe(
      "omp-a has no Claude Code login, which a role on Anthropic runs on. Add one with fld account login omp-a on the host, or choose default.",
    );
    const claudeOnly = view({
      account: "work-a",
      runtimes: ["claude", "omp"],
      choices: [
        { name: "work-a", runtimes: ["claude"], usable: false, logins: [] },
      ],
    });
    expect(accountHint(claudeOnly, false)).toBe(
      "work-a has no omp login, which a role on Anthropic runs on. Add one with fld account login work-a --provider anthropic --runtime omp on the host, or choose default.",
    );
  });

  it("words each refusal by its code", () => {
    for (const [code, words] of [
      ["account_not_found", "unavailable"],
      ["account_runtime_mismatch", "no login of the harness"],
      ["omp_model_not_listed", "omp lists no such model"],
      ["invalid_account_name", "account's name"],
      ["invalid_config", ".fold/config.toml"],
      ["accounts_io", "accounts folder"],
      ["human_required", "signed-in person"],
    ] as const) {
      const failure = accountFailure(refused(code));
      expect(failure.code).toBe(code);
      expect(failure.text).toContain(words);
    }
    expect(accountFailure(refused("human_name_required")).text).toBe(
      "Tell fold your name first, then try once more.",
    );
    expect(
      accountFailure(refused("account_not_found"), "openai-codex").text,
    ).toContain("fld account list --provider openai-codex");
    const lost = accountFailure(new Error("offline"));
    expect(lost.code).toBeNull();
    expect(lost.text).toContain("Check the selected account");
  });

  it("takes the provider from the model and never from the runtime alone", () => {
    const list = workerList({
      providers: [...workerList().providers, CODEX],
    });
    expect(providerOf(list, "claude", null)).toBe("anthropic");
    expect(providerOf(list, "omp", "openai-codex/gpt-6")).toBe("openai-codex");
    expect(providerOf(list, "omp", "anthropic/claude-opus-5-5")).toBe(
      "anthropic",
    );
    expect(providerOf(list, "omp", null)).toBeNull();
    expect(providerOf(list, "omp", "sonnet")).toBeNull();
    expect(providers(list)).toEqual(["anthropic", "openai-codex"]);
    expect(runtimesOf(list, "openai-codex")).toEqual(["omp"]);
    expect(runtimesOf(list, "zai")).toEqual([]);
    expect(roleAccount(list, "omp", "openai-codex/gpt-6")?.account).toBe(
      "gpt-1",
    );
    expect(roleAccount(list, "claude", "opus")?.account).toBe(DEFAULT_ACCOUNT);
    expect(roleAccount(list, "omp", "zai/glm-5")).toBeNull();
    expect(projectAccount(workerList({ limits: null }), "anthropic")).toBe(
      null,
    );
    expect(providerName("openai-codex")).toBe("OpenAI Codex");
    expect(providerName("zai")).toBe("zai");
  });

  it("names the login a role actually runs on", () => {
    expect(loginUsed("claude", DEFAULT_ACCOUNT)).toBe(
      "Claude Code's own login",
    );
    expect(loginUsed("omp", DEFAULT_ACCOUNT)).toBe("omp's own login");
    expect(loginUsed("omp", "gpt-1")).toBe("gpt-1 (omp)");
    expect(loginUsed("claude", "work-a")).toBe("work-a (Claude Code)");
  });

  it("finds the providers whose workers wait for a login or a usage limit", () => {
    const list = workerList({
      workers: [
        workerProcess("a", { waits_for: "login" }),
        workerProcess("b", {
          waits_for: "usage_limit",
          planned_runtime: "omp",
          planned_model: "openai-codex/gpt-6",
        }),
        workerProcess("c", {
          waits_for: "network",
          planned_runtime: "omp",
          planned_model: "zai/glm-5",
        }),
      ],
    });
    expect([...waitingProviders(list)]).toEqual(["anthropic", "openai-codex"]);
    expect(
      waitingProviders(workerList({ workers: list.workers.slice(2) })).size,
    ).toBe(0);
  });

  describe("the outcome of a saved selection", () => {
    const moved = (
      result: "pending" | "applied" | "partially_applied" | "failed",
      agents: {
        name: string;
        outcome: "pending" | "applied" | "failed";
        reason?: string;
      }[],
      previous: string | null = "work-a",
    ) =>
      view({
        account: "work-b",
        switch: {
          previous,
          by: "human:ana",
          selected_at: 1_760_000_000_000,
          result,
          agents: agents.map((agent) => ({ reason: null, ...agent })),
        },
      });

    it("names a partial result and retries only the failed agents", () => {
      const partial = moved("partially_applied", [
        { name: "review-1", outcome: "failed", reason: "spawn" },
        { name: "web-lead", outcome: "applied" },
        { name: "web-worker", outcome: "pending" },
      ]);
      expect(switchSummary(partial)).toBe(
        "Partially applied · 1 of 3 moved to work-b · 1 at the next safe boundary · 1 failed",
      );
      expect(retryTargets(partial)).toEqual(["review-1"]);
      expect(switchProgress(partial)).toBe(switchSummary(partial));
      expect(switchProgress(moved("applied", []))).toBeNull();
      expect(switchProgress(view())).toBeNull();
      expect(partial.switch?.agents.map(outcomeLine)).toEqual([
        "@review-1: Failed (spawn)",
        "@web-lead: Moved",
        "@web-worker: Pending",
      ]);
    });

    it("claims nothing without a saved selection and counts no agent as moved before it runs", () => {
      expect(switchSummary(view())).toBeNull();
      expect(retryTargets(view())).toEqual([]);
      expect(
        switchSummary(
          moved("pending", [{ name: "web-lead", outcome: "pending" }]),
        ),
      ).toBe("Pending · 0 of 1 moved to work-b · 1 at the next safe boundary");
      expect(switchSummary(moved("applied", []))).toBe(
        "Applied · no managed agent uses Anthropic",
      );
      expect(
        outcomeLine({ name: "web-lead", outcome: "failed", reason: null }),
      ).toBe("@web-lead: Failed");
    });

    it("offers Switch back only to a previous login that is still a usable choice", () => {
      expect(switchBackTarget(moved("applied", []))).toBe("work-a");
      expect(switchBackTarget(view())).toBeNull();
      expect(switchBackTarget(moved("applied", [], null))).toBeNull();
      expect(switchBackTarget(moved("applied", [], "work-b"))).toBeNull();
      expect(
        switchBackTarget({
          ...moved("applied", []),
          accounts: ["default", "work-b"],
        }),
      ).toBeNull();
    });
  });
});

describe("the lifecycle of a login", () => {
  it("lists each login of the named choices and leaves default out", () => {
    const both = {
      ...view(),
      choices: [
        { name: DEFAULT_ACCOUNT, runtimes: [], usable: true, logins: [] },
        {
          name: "both",
          runtimes: ["claude" as const, "omp" as const],
          usable: true,
          logins: [
            login(),
            login({ runtime: "omp", kind: "omp", paid_check: false }),
          ],
        },
      ],
    };
    expect(loginRows(both).map((row) => row.key)).toEqual([
      "both:claude",
      "both:omp",
    ]);
  });

  it("marks a login fold has not verified for a person, and a disabled one as refused", () => {
    expect(loginBadges(login())).toEqual([
      { text: "Not verified", tone: "warn" },
    ]);
    const verified = login({
      status: { state: "draining", state_since: 5, verified_at: 4 },
    });
    expect(loginBadges(verified)).toEqual([
      { text: "Verified", tone: "ok" },
      { text: "Draining", tone: "warn" },
    ]);
    const disabled = login({
      status: { state: "disabled", state_since: 5, verified_at: null },
    });
    expect(loginBadges(disabled)).toEqual([
      { text: "Not verified", tone: "warn" },
      { text: "Disabled", tone: "bad" },
    ]);
    expect(loginBadges(verified, 2)).toEqual([
      { text: "Verified", tone: "ok" },
      { text: "Draining", tone: "warn" },
      { text: "Waiting · 2", tone: "neutral" },
    ]);
    expect(loginBadges(login(), 1, true)).toEqual([
      { text: "Not verified", tone: "warn" },
      { text: "Waiting · 1", tone: "warn" },
    ]);
    expect(canVerify(disabled)).toBe(false);
    expect(canVerify(verified)).toBe(true);
    expect(verifyLabel(login())).toBe("Verify");
    expect(verifyLabel(verified)).toBe("Verify again");
  });

  it("asks before a paid check only, and sends the confirmation only for one", () => {
    expect(paidCheckText("work-a", login())).toContain(
      "paid from that login's subscription",
    );
    const omp = login({ runtime: "omp", kind: "omp", paid_check: false });
    expect(paidCheckText("omp-a", omp)).toBeNull();
    expect(
      verifyBody(
        "anthropic",
        { key: "k", account: "work-a", login: login() },
        true,
      ),
    ).toEqual({
      provider: "anthropic",
      account: "work-a",
      runtime: "claude",
      confirm_paid: true,
    });
    expect(
      verifyBody(
        "openai-codex",
        { key: "k", account: "omp-a", login: omp },
        true,
      ).confirm_paid,
    ).toBe(false);
  });

  it("says what a check showed", () => {
    const status = {
      state: "active" as const,
      state_since: null,
      verified_at: 9,
    };
    expect(verifyResult("work-a", { status, unchecked: null })).toBe(
      "work-a is verified.",
    );
    expect(
      verifyResult("work-a", {
        status: { ...status, verified_at: null },
        unchecked: "Claude Code could not reach the model",
      }),
    ).toBe(
      "work-a is still Not verified: Claude Code could not reach the model.",
    );
    expect(
      verifyResult("work-a", {
        status: { ...status, verified_at: null },
        unchecked: null,
      }),
    ).toBe("work-a is still Not verified.");
  });

  it("names the step for each refusal of the lifecycle", () => {
    for (const code of [
      "account_disabled",
      "account_draining",
      "account_token_rejected",
      "paid_check_unconfirmed",
    ]) {
      const failure = accountFailure(refused(code));
      expect(failure.code).toBe(code);
      expect(failure.text.length).toBeGreaterThan(0);
    }
    expect(accountFailure(refused("account_disabled")).text).toContain(
      "fld account enable",
    );
  });
});

describe("login use", () => {
  const claude = (account: string, running: boolean) => ({
    account,
    native: false,
    running,
    runtime: "claude" as const,
  });
  const list = workerList({
    providers: [
      providerAccount("anthropic", "work-b", ["work-a", "work-b"]),
      providerAccount("openai-codex", "gpt-1", ["gpt-1"]),
    ],
    workers: [
      workerProcess("web-1", { route: claude("work-a", true) }),
      workerProcess("web-2", { route: claude("work-a", true) }),
      workerProcess("web-3", { route: claude("work-b", true) }),
      workerProcess("web-4", {
        route: claude("work-a", false),
        waits_for: "usage_limit",
      }),
      workerProcess("web-5", { route: claude("work-a", false) }),
      workerProcess("web-6", {
        route: claude("work-a", true),
        waits_for: "network",
      }),
      workerProcess("review-1", {
        role: "reviewer",
        route: {
          account: "gpt-1",
          native: false,
          running: true,
          runtime: "omp",
          model: "openai-codex/astra",
        },
        waits_for: "login",
      }),
      workerProcess("web-7"),
    ],
  });

  it("counts the agents a login runs and the agents that wait on it, by the launch, not the selection", () => {
    expect(loginUse(list, "anthropic", "work-a", "claude")).toEqual({
      running: ["web-1", "web-2", "web-6"],
      waiting: ["web-4"],
      signIn: false,
    });
    expect(loginUse(list, "anthropic", "work-a", "omp")).toEqual({
      running: [],
      waiting: [],
      signIn: false,
    });
    expect(loginUse(list, "openai-codex", "gpt-1", "omp")).toEqual({
      running: [],
      waiting: ["review-1"],
      signIn: true,
    });
  });

  it("shows the selection beside the logins the live processes run on", () => {
    const anthropic = projectAccount(list, "anthropic");
    const openai = projectAccount(list, "openai-codex");
    if (!anthropic || !openai) throw new Error("no selection");
    expect(selectedVsRunning(list, anthropic)).toBe(
      "Selected work-b · Running on work-a (3), work-b (1)",
    );
    expect(selectedVsRunning(list, openai)).toBe(
      "Selected gpt-1 · Running on gpt-1 (1)",
    );
    expect(selectedVsRunning(workerList(), anthropic)).toBe(
      "Selected work-b · No agent runs",
    );
  });
});
