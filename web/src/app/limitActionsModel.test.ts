import { describe, expect, it } from "vitest";
import type { ChoiceLogin, ProviderAccount } from "@/api/workers";
import { formatAsOfMinute, formatTimeZone } from "@/format/time";
import { providerAccount, workerList, workerProcess } from "@/test/workers";
import {
  limitCounts,
  startsNewSession,
  switchItems,
  switchPendingLabel,
  waitingAgents,
  waitingReset,
  waitsForLogin,
  waitText,
} from "./limitActionsModel";
import { RESET_UNKNOWN } from "./needsYouModel";

function login(
  fields: Partial<ChoiceLogin> = {},
  status: Partial<ChoiceLogin["status"]> = {},
): ChoiceLogin {
  return {
    kind: "setup_token",
    runtime: "claude",
    paid_check: true,
    status: {
      state: "active",
      state_since: null,
      verified_at: 1_760_000_000_000,
      ...status,
    },
    ...fields,
  };
}

/** Anthropic with `work-a` selected; each named account holds the given Claude Code login. */
function anthropic(
  logins: Record<string, ChoiceLogin>,
  accounts: string[] = Object.keys(logins),
): ProviderAccount {
  return {
    ...providerAccount("anthropic", "work-a", accounts),
    choices: Object.entries(logins).map(([name, entry]) => ({
      name,
      runtimes: name === "default" ? [] : ["claude"],
      usable: accounts.includes(name),
      logins: name === "default" ? [] : [entry],
    })),
  };
}

describe("switchItems", () => {
  it("leaves the control out without a target", () => {
    expect(switchItems([])).toBeNull();
    expect(switchItems([], anthropic({ "work-a": login() }))).toBeNull();
  });

  it("lists every target by its name in one list, in the daemon's order, without hints while the choices load", () => {
    expect(switchItems(["work-b"])).toEqual([
      { account: "work-b", label: "work-b", hint: "", disabled: false },
    ]);
    expect(
      switchItems(["work-b", "work-c", "personal", "spare"])?.map(
        (item) => item.account,
      ),
    ).toEqual(["work-b", "work-c", "personal", "spare"]);
  });

  it("labels each offered target with its verification and session effect, then the excluded choices disabled with their reason", () => {
    const view = anthropic(
      {
        "work-a": login(),
        "work-b": login(),
        native: login({ kind: "native" }),
        fresh: login({}, { verified_at: null }),
        expired: login(),
        off: login({}, { state: "disabled" }),
        drain: login({}, { state: "draining" }),
      },
      ["work-a", "work-b", "native", "fresh", "expired"],
    );
    // The daemon leaves out `expired`, whose login it saw refused.
    expect(switchItems(["work-b", "native", "fresh"], view)).toEqual([
      {
        account: "work-b",
        label: "work-b",
        hint: "Eligible · same session",
        disabled: false,
      },
      {
        account: "native",
        label: "native",
        hint: "Eligible · new session",
        disabled: false,
      },
      {
        account: "fresh",
        label: "fresh",
        hint: "Not verified · same session",
        disabled: false,
      },
      {
        account: "expired",
        label: "expired",
        hint: "Needs sign-in",
        disabled: true,
      },
      { account: "off", label: "off", hint: "Disabled", disabled: true },
      { account: "drain", label: "drain", hint: "Draining", disabled: true },
    ]);
  });

  it("counts default as verified, and a choice without the login a role needs as needing a sign-in", () => {
    const view: ProviderAccount = {
      ...anthropic({ "work-a": login(), default: login() }),
      choices: [
        { name: "default", runtimes: [], usable: true, logins: [] },
        {
          name: "work-a",
          runtimes: ["claude"],
          usable: true,
          logins: [login()],
        },
        { name: "omp-only", runtimes: ["omp"], usable: false, logins: [] },
      ],
    };
    expect(switchItems(["default"], view)).toEqual([
      {
        account: "default",
        label: "default",
        hint: "Eligible · same session",
        disabled: false,
      },
      {
        account: "omp-only",
        label: "omp-only",
        hint: "Needs sign-in",
        disabled: true,
      },
    ]);
  });
});

describe("startsNewSession", () => {
  it("starts a new session into or out of a separate login, and always for omp", () => {
    const view = anthropic({
      "work-a": login(),
      "work-b": login(),
      native: login({ kind: "native" }),
    });
    expect(startsNewSession(view, "work-a", "work-a")).toBe(false);
    expect(startsNewSession(view, "work-a", "work-b")).toBe(false);
    expect(startsNewSession(view, "native", "work-b")).toBe(true);
    expect(startsNewSession(view, "default", "native")).toBe(true);
    const omp = providerAccount("openai-codex", "gpt-1", ["gpt-1", "gpt-2"]);
    expect(startsNewSession(omp, "gpt-1", "gpt-2")).toBe(true);
  });
});

describe("switchPendingLabel", () => {
  it("names the account a pending switch goes to", () => {
    expect(switchPendingLabel("default")).toBe("Switching to default…");
  });
});

describe("limitCounts", () => {
  const list = workerList({
    providers: [
      providerAccount("anthropic", "work-a", ["work-a"]),
      providerAccount("openai-codex", "gpt-1", ["gpt-1"]),
    ],
    workers: [
      workerProcess("web-1", { role: "task_worker", waits_for: "usage_limit" }),
      workerProcess("web-2", { role: "task_worker", waits_for: "usage_limit" }),
      workerProcess("web-lead", { waits_for: "login" }),
      workerProcess("review-1", {
        role: "reviewer",
        route: {
          account: "work-a",
          native: false,
          running: true,
          runtime: "claude",
        },
      }),
      workerProcess("review-2", {
        role: "reviewer",
        route: {
          account: "work-a",
          native: false,
          running: true,
          runtime: "claude",
        },
      }),
      workerProcess("omp-1", {
        role: "reviewer",
        planned_runtime: "omp",
        route: {
          account: "gpt-1",
          native: false,
          running: true,
          runtime: "omp",
          model: "openai-codex/astra",
        },
      }),
      workerProcess("stopped", {
        role: "reviewer",
        route: {
          account: "work-a",
          native: false,
          running: false,
          runtime: "claude",
        },
      }),
    ],
  });

  it("counts the waiting agents by kind, then the agents that still work on the provider", () => {
    expect(
      limitCounts(list, "anthropic", waitingAgents(list, "anthropic")),
    ).toBe("2 task workers and 1 lead wait. 2 reviewers still work.");
    expect(limitCounts(list, "openai-codex", ["web-1"])).toBe(
      "1 task worker waits. 1 reviewer still works.",
    );
  });

  it("names unknown agents as agents, and has no count without a wait", () => {
    expect(limitCounts(undefined, "anthropic", ["a", "b"])).toBe(
      "2 agents wait.",
    );
    expect(limitCounts(list, "anthropic", [])).toBeNull();
    expect(limitCounts(list, "openai-codex", ["web-1", "omp-1"])).toBe(
      "1 task worker and 1 reviewer wait.",
    );
    expect(
      limitCounts(list, "anthropic", ["web-1", "x", "omp-1", "main"]),
    ).toBe(
      "1 task worker, 1 reviewer and 2 agents wait. 2 reviewers still work.",
    );
  });

  it("finds the waiting agents of one provider only", () => {
    expect(waitingAgents(list, "anthropic")).toEqual([
      "web-1",
      "web-2",
      "web-lead",
    ]);
    expect(waitingAgents(list, "openai-codex")).toEqual([]);
  });
});

describe("waitingReset and waitText", () => {
  const now = 1_760_000_000_000;
  const wait = (fields: Parameters<typeof workerProcess>[1]) =>
    workerList({
      workers: [
        workerProcess("web-1", { waits_for: "usage_limit", ...fields }),
        workerProcess("web-2", { waits_for: "login" }),
      ],
    });

  it("gives Claude Code's words, else the earliest instant with its time zone, else the unknown reset", () => {
    expect(
      waitingReset(wait({ wait_reset: "Mon 12:00am" }), "anthropic", now),
    ).toBe("resets Mon 12:00am");
    const at = now + 3_600_000;
    expect(waitingReset(wait({ wait_resets_at: at }), "anthropic", now)).toBe(
      `resets at ${formatAsOfMinute(now, at)} ${formatTimeZone(at)}`,
    );
    expect(waitingReset(wait({}), "anthropic", now)).toBe(RESET_UNKNOWN);
  });

  it("has no reset for a provider without a usage-limit wait", () => {
    expect(
      waitingReset(
        workerList({
          workers: [workerProcess("web-2", { waits_for: "login" })],
        }),
        "anthropic",
        now,
      ),
    ).toBeNull();
  });

  it("says that waiting needs no action, with the reset when known", () => {
    expect(waitText("work-a", "resets Mon 12:00am", false)).toBe(
      "To wait, do nothing. fold tries the waiting turns on work-a again after the reset (resets Mon 12:00am).",
    );
    expect(waitText("work-a", null, false)).toBe(
      "To wait, do nothing. fold tries the waiting turns on work-a again after the reset.",
    );
    expect(waitText("work-a", null, true)).toBe(
      "To wait, do nothing. fold tries the waiting turns again when the work-a login works.",
    );
  });

  it("names both ends when agents wait for a usage limit and for a login", () => {
    const mixed = wait({ wait_reset: "Mon 12:00am" });
    expect(waitsForLogin(mixed, "anthropic")).toBe(true);
    expect(
      waitsForLogin(
        workerList({
          workers: [workerProcess("web-1", { waits_for: "usage_limit" })],
        }),
        "anthropic",
      ),
    ).toBe(false);
    expect(
      waitText("work-a", waitingReset(mixed, "anthropic", now), true),
    ).toBe(
      "To wait, do nothing. fold tries the usage-limit turns on work-a again after the reset (resets Mon 12:00am), and the login turns when the work-a login works.",
    );
  });
});
