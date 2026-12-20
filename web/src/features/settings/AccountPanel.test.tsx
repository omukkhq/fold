// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ProjectAccount } from "@/api/workers";
import { LimitActions } from "@/app/LimitActions";
import { liveStatusStore } from "@/live/status";
import { errorReply, stubFetch } from "@/test/stubFetch";
import { providerAccount, workerList, workerProcess } from "@/test/workers";
import { AccountPanel } from "./AccountPanel";

afterEach(() => {
  cleanup();
  liveStatusStore.reset();
  vi.unstubAllGlobals();
});

const WORKERS = "GET /api/v1/projects/demo/workers";
const CHOOSE = "PUT /api/v1/projects/demo/account";

function workers(account: ProjectAccount) {
  return { body: workerList({ account }) };
}

function show(canWrite = true) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  render(
    <QueryClientProvider client={queryClient}>
      <AccountPanel slug="demo" canWrite={canWrite} className="" />
    </QueryClientProvider>,
  );
}

function select(): HTMLSelectElement {
  return screen.getByLabelText<HTMLSelectElement>("Anthropic account");
}

describe("AccountPanel", () => {
  it("shows a partial switch, retries only the failed agent and switches back, each pending until the daemon answers", async () => {
    const accounts = ["default", "work-a", "work-b"];
    let failed = true;
    let selected = "work-b";
    let answerRetry: () => void = () => {};
    const retried = new Promise<void>((resolve) => {
      answerRetry = resolve;
    });
    const view = () => ({
      ...providerAccount("anthropic", selected, accounts),
      switch: {
        previous: selected === "work-b" ? "work-a" : "work-b",
        by: "human:ana",
        selected_at: 1_760_000_000_000,
        result: failed ? ("partially_applied" as const) : ("applied" as const),
        agents: [
          {
            name: "reviews",
            outcome: failed ? ("failed" as const) : ("applied" as const),
            reason: failed ? "spawn" : null,
          },
          { name: "web-lead", outcome: "applied" as const, reason: null },
        ],
      },
    });
    const calls = stubFetch({
      [WORKERS]: () => ({ body: workerList({ providers: [view()] }) }),
      "POST /api/v1/projects/demo/account/retry": async () => {
        await retried;
        failed = false;
        return { body: view() };
      },
      [CHOOSE]: () => {
        selected = "work-a";
        return { body: view() };
      },
    });
    show();
    expect(
      await screen.findByText(
        "Partially applied · 1 of 2 moved to work-b · 1 failed",
      ),
    ).toBeTruthy();
    expect(screen.getByText("@reviews: Failed (spawn)")).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: "Retry failed" }));
    expect(
      await screen.findByRole("button", {
        name: "Retrying the failed agents…",
      }),
    ).toBeTruthy();
    expect(screen.queryByText("Applied · 2 of 2 moved to work-b")).toBeNull();
    answerRetry();
    expect(
      await screen.findByText("Applied · 2 of 2 moved to work-b"),
    ).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Retry failed" })).toBeNull();
    expect(
      calls.find((call) => call.path.endsWith("/account/retry"))?.body,
    ).toEqual({
      provider: "anthropic",
      expected_account: "work-b",
      agents: ["reviews"],
    });
    await userEvent.click(
      screen.getByRole("button", { name: "Switch back to work-a" }),
    );
    await waitFor(() => {
      expect(select().value).toBe("work-a");
    });
    expect(calls.find((call) => call.method === "PUT")?.body).toEqual({
      provider: "anthropic",
      account: "work-a",
      expected_account: "work-b",
    });
  });

  it("shows the selection beside the logins agents run on, and each login's running and waiting agents", async () => {
    const view = providerAccount("anthropic", "work-b", ["work-a", "work-b"]);
    const verified = {
      state: "active" as const,
      state_since: null,
      verified_at: 1_760_000_000_000,
    };
    const logins = {
      ...view,
      choices: view.choices.map((choice) => ({
        ...choice,
        logins: [
          {
            kind: "setup_token" as const,
            runtime: "claude" as const,
            paid_check: true,
            status: verified,
          },
        ],
      })),
    };
    const route = (account: string, running: boolean) => ({
      account,
      native: false,
      running,
      runtime: "claude" as const,
    });
    stubFetch({
      [WORKERS]: {
        body: workerList({
          providers: [logins],
          workers: [
            workerProcess("web-1", { route: route("work-a", true) }),
            workerProcess("web-2", {
              route: route("work-a", false),
              waits_for: "usage_limit",
            }),
            workerProcess("web-3", { route: route("work-b", true) }),
          ],
        }),
      },
    });
    show();
    expect(
      await screen.findByText(
        "Selected work-b · Running on work-a (1), work-b (1)",
      ),
    ).toBeTruthy();
    expect(screen.getByText("Waiting · 1")).toBeTruthy();
    expect(
      screen.getAllByText(/Claude Code · Stored setup token · 1 running/),
    ).toHaveLength(2);
  });

  it("chooses an account and stays pending until the daemon answers", async () => {
    let chosen = "default";
    let answer: () => void = () => {};
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    const calls = stubFetch({
      [WORKERS]: () =>
        workers({
          account: chosen,
          accounts: ["default", "work-a", "work-b"],
        }),
      [CHOOSE]: async () => {
        await answered;
        chosen = "work-b";
        return {
          body: {
            account: "work-b",
            accounts: ["default", "work-a", "work-b"],
          },
        };
      },
    });
    show();
    expect((await screen.findByLabelText("Anthropic account")).tagName).toBe(
      "SELECT",
    );
    expect(select().value).toBe("default");
    expect(
      screen.getByText(/finish its turn on the previous account/),
    ).toBeTruthy();
    await userEvent.selectOptions(select(), "work-b");
    expect(await screen.findByText("Saving…")).toBeTruthy();
    expect(select().disabled).toBe(true);
    expect(select().value).toBe("work-b");
    answer();
    await waitFor(() => {
      expect(select().disabled).toBe(false);
    });
    expect(select().value).toBe("work-b");
    expect(calls.find((call) => call.method === "PUT")?.body).toEqual({
      provider: "anthropic",
      account: "work-b",
      expected_account: "default",
    });
  });

  it("selects another provider's login apart from Anthropic and names the login each role uses", async () => {
    let account = "default";
    const accounts = ["default", "gpt-1", "gpt-2"];
    const list = () =>
      workerList({
        roles: [
          {
            role: "reviewer",
            runtime: "omp",
            runtime_choices: ["claude", "omp"],
            model: "openai-codex/gpt-6",
            cache_ttl: "1h",
            effort: null,
          },
        ],
        providers: [
          providerAccount("anthropic", "default", ["default"]),
          providerAccount("openai-codex", account, accounts),
        ],
      });
    const calls = stubFetch({
      [WORKERS]: () => ({ body: list() }),
      [CHOOSE]: () => {
        account = "gpt-2";
        return { body: providerAccount("openai-codex", account, accounts) };
      },
    });
    show();
    const codex = await screen.findByLabelText<HTMLSelectElement>(
      "OpenAI Codex account",
    );
    expect(codex.value).toBe("default");
    expect([...codex.options].map((option) => option.value)).toEqual(accounts);
    expect(screen.getByText(/Reviewer: omp's own login/)).toBeTruthy();
    await userEvent.selectOptions(codex, "gpt-2");
    await waitFor(() => {
      const current = screen.getByLabelText<HTMLSelectElement>(
        "OpenAI Codex account",
      );
      expect(current.disabled).toBe(false);
      expect(current.value).toBe("gpt-2");
    });
    expect(screen.getByText(/Reviewer: gpt-2/)).toBeTruthy();
    expect(select().value).toBe("default");
    expect(
      calls.filter((call) => call.method === "PUT").map((call) => call.body),
    ).toEqual([
      {
        provider: "openai-codex",
        expected_account: "default",
        account: "gpt-2",
      },
    ]);
  });

  it("blocks a stale choice and shares a pending selection with Needs you", async () => {
    // The web target is ES2023; Promise.withResolvers needs ES2024.
    let answer!: () => void;
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    const accounts = ["work-a", "work-b"];
    let chosen = "work-a";
    const calls = stubFetch({
      [WORKERS]: () => workers({ account: chosen, accounts }),
      "GET /api/v1/session": { body: { human: "tanim", authenticated: true } },
      [CHOOSE]: async () => {
        await answered;
        chosen = "work-b";
        return { body: { account: chosen, accounts } };
      },
    });
    const client = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    });
    liveStatusStore.set({ state: "reconnecting" });
    render(
      <QueryClientProvider client={client}>
        <AccountPanel slug="demo" canWrite className="" />
        <LimitActions
          slug="demo"
          provider="anthropic"
          selected="work-a"
          accounts={["work-b"]}
        />
      </QueryClientProvider>,
    );
    await screen.findByLabelText("Anthropic account");
    const button = await screen.findByRole<HTMLButtonElement>("button", {
      name: "Switch account",
    });
    expect(select().disabled).toBe(true);
    expect(button.disabled).toBe(true);
    act(() => {
      liveStatusStore.set({ state: "live" });
    });
    await userEvent.click(button);
    await userEvent.click(screen.getByRole("menuitem", { name: /^work-b/ }));
    expect(await screen.findByText("Saving…")).toBeTruthy();
    expect(select().disabled).toBe(true);
    expect(select().value).toBe("work-b");
    expect(button.disabled).toBe(true);
    answer();
    await waitFor(() => {
      expect(select().disabled).toBe(false);
    });
    expect(select().value).toBe("work-b");
    expect(calls.filter((call) => call.method === "PUT")).toHaveLength(1);
  });

  it("shows a refused choice with its code, keeps the project's account and reads the accounts again", async () => {
    let accounts = ["default", "work-a", "work-b"];
    stubFetch({
      [WORKERS]: () => workers({ account: "work-a", accounts }),
      [CHOOSE]: () => {
        accounts = ["default", "work-a"];
        return errorReply(404, "account_not_found");
      },
    });
    show();
    await screen.findByLabelText("Anthropic account");
    expect(select().value).toBe("work-a");
    await userEvent.selectOptions(select(), "work-b");
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("unavailable");
    expect(alert.textContent).toContain("code: account_not_found");
    expect(select().value).toBe("work-a");
    await waitFor(() => {
      expect([...select().options].map((option) => option.value)).toEqual([
        "default",
        "work-a",
      ]);
    });
  });

  it("refreshes available sign-ins without selecting a replacement for a reserved name", async () => {
    let accounts = ["default"];
    const calls = stubFetch({
      [WORKERS]: () => workers({ account: "reserved", accounts }),
    });
    show();
    await screen.findByLabelText("Anthropic account");
    expect(select().selectedOptions[0]?.textContent).toBe(
      "reserved (unavailable)",
    );
    expect(screen.getByText(/fld account login <new-name>/)).toBeTruthy();
    accounts = ["work-new"];
    await userEvent.click(
      screen.getByRole("button", { name: "Refresh accounts" }),
    );
    await screen.findByRole("option", { name: "work-new" });
    expect(screen.queryByRole("option", { name: "default" })).toBeNull();
    expect(select().value).toBe("reserved");
    expect(calls.some((call) => call.method === "PUT")).toBe(false);
  });

  it("does not offer the fallback account when the config cannot be read", async () => {
    let broken = true;
    stubFetch({
      [WORKERS]: () =>
        broken
          ? { body: workerList({ limits: null }) }
          : workers({ account: "work-a", accounts: ["work-a"] }),
    });
    show();
    expect((await screen.findByRole("alert")).textContent).toContain(
      ".fold/config.toml",
    );
    expect(screen.queryByLabelText("Account")).toBeNull();
    broken = false;
    await userEvent.click(screen.getByRole("button", { name: "Try again" }));
    await screen.findByLabelText("Anthropic account");
    expect(select().value).toBe("work-a");
  });

  it("lets nobody but a signed-in person choose, and shows a failed read", async () => {
    stubFetch({
      [WORKERS]: workers({
        account: "default",
        accounts: ["default"],
      }),
    });
    show(false);
    await screen.findByLabelText("Anthropic account");
    expect(select().disabled).toBe(true);
    expect(
      screen.getByText(/fld account login <name> on the host/),
    ).toBeTruthy();
    cleanup();
    stubFetch({ [WORKERS]: errorReply(503, "project_unavailable") });
    show();
    expect(
      await screen.findByText("Could not load the project's account"),
    ).toBeTruthy();
  });

  it("verifies a Claude Code login only after the person confirms the paid check, pending until the daemon answers", async () => {
    let verifiedAt: number | null = null;
    let answer: () => void = () => {};
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    const view = () => {
      const base = providerAccount("anthropic", "work-a", [
        "default",
        "work-a",
        "omp-a",
      ]);
      return {
        ...base,
        choices: base.choices.map((choice) =>
          choice.name === "default"
            ? choice
            : {
                ...choice,
                logins: [
                  choice.name === "work-a"
                    ? {
                        runtime: "claude" as const,
                        kind: "setup_token" as const,
                        paid_check: true,
                        status: {
                          state: "active" as const,
                          state_since: null,
                          verified_at: verifiedAt,
                        },
                      }
                    : {
                        runtime: "omp" as const,
                        kind: "omp" as const,
                        paid_check: false,
                        status: {
                          state: "disabled" as const,
                          state_since: 1_760_000_000_000,
                          verified_at: null,
                        },
                      },
                ],
              },
        ),
      };
    };
    const calls = stubFetch({
      [WORKERS]: () => ({ body: workerList({ providers: [view()] }) }),
      "POST /api/v1/projects/demo/account/verify": async () => {
        await answered;
        verifiedAt = 1_760_000_000_000;
        return {
          body: {
            status: {
              state: "active",
              state_since: null,
              verified_at: verifiedAt,
            },
            unchecked: null,
          },
        };
      },
    });
    show();
    expect(await screen.findAllByText("Not verified")).toHaveLength(2);
    expect(screen.getByText("Disabled")).toBeTruthy();
    expect(screen.getByText("Claude Code · Stored setup token")).toBeTruthy();
    expect(
      screen.getAllByRole("button", { name: /^Verify/ }),
      "a disabled login comes back only through the host",
    ).toHaveLength(1);
    await userEvent.click(screen.getByRole("button", { name: "Verify" }));
    expect(
      await screen.findByText(/one small Claude Code turn\. The turn is paid/),
    ).toBeTruthy();
    expect(calls.some((call) => call.path.endsWith("/verify"))).toBe(false);
    await userEvent.click(
      screen.getByRole("button", { name: "Run the paid check" }),
    );
    expect(
      await screen.findByRole("button", { name: "Checking work-a…" }),
    ).toBeTruthy();
    expect(screen.queryByText("work-a is verified.")).toBeNull();
    answer();
    expect(await screen.findByText("work-a is verified.")).toBeTruthy();
    expect(
      await screen.findByRole("button", { name: "Verify again" }),
    ).toBeTruthy();
    expect(calls.find((call) => call.path.endsWith("/verify"))?.body).toEqual({
      provider: "anthropic",
      account: "work-a",
      runtime: "claude",
      confirm_paid: true,
    });
  });

  it("a cancelled paid check sends nothing", async () => {
    const base = providerAccount("anthropic", "work-a", ["default", "work-a"]);
    const view = {
      ...base,
      choices: base.choices.map((choice) =>
        choice.name === "default"
          ? choice
          : {
              ...choice,
              logins: [
                {
                  runtime: "claude" as const,
                  kind: "native" as const,
                  paid_check: true,
                  status: {
                    state: "draining" as const,
                    state_since: 1_760_000_000_000,
                    verified_at: 1_760_000_000_000,
                  },
                },
              ],
            },
      ),
    };
    const calls = stubFetch({
      [WORKERS]: () => ({ body: workerList({ providers: [view] }) }),
    });
    show();
    expect(await screen.findByText("Draining")).toBeTruthy();
    expect(screen.getByText("Verified")).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: "Verify again" }));
    await userEvent.click(
      await screen.findByRole("button", { name: "Cancel" }),
    );
    expect(calls.some((call) => call.path.endsWith("/verify"))).toBe(false);
  });
});
