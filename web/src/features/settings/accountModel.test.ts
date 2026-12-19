import { describe, expect, it } from "vitest";
import { ApiError } from "@/api/errors";
import type { ProviderAccount } from "@/api/workers";
import { workerList, workerProcess } from "@/test/workers";
import {
  DEFAULT_ACCOUNT,
  accountFailure,
  accountHint,
  accountOptions,
  loginUsed,
  outcomeLine,
  projectAccount,
  providerName,
  providerOf,
  providers,
  retryTargets,
  roleAccount,
  runtimesOf,
  shownValue,
  switchBackTarget,
  switchSummary,
  waitingProviders,
} from "./accountModel";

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
    { name: DEFAULT_ACCOUNT, runtimes: [], usable: true },
    { name: "gpt-1", runtimes: ["omp"], usable: true },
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
        { name: DEFAULT_ACCOUNT, runtimes: [], usable: true },
        { name: "work-a", runtimes: ["claude"], usable: true },
        { name: "omp-a", runtimes: ["omp"], usable: true },
        { name: "both", runtimes: ["claude", "omp"], usable: true },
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
      choices: [{ name: "omp-a", runtimes: ["omp"], usable: false }],
    });
    expect(accountHint(other, false)).toBe(
      "omp-a has no Claude Code login, which a role on Anthropic runs on. Add one with fld account login omp-a on the host, or choose default.",
    );
    const claudeOnly = view({
      account: "work-a",
      runtimes: ["claude", "omp"],
      choices: [{ name: "work-a", runtimes: ["claude"], usable: false }],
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
        "Partially applied · 1 of 3 running on work-b · 1 at the next safe boundary · 1 failed",
      );
      expect(retryTargets(partial)).toEqual(["review-1"]);
      expect(partial.switch?.agents.map(outcomeLine)).toEqual([
        "@review-1: Failed (spawn)",
        "@web-lead: Running on it",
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
      ).toBe(
        "Pending · 0 of 1 running on work-b · 1 at the next safe boundary",
      );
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
