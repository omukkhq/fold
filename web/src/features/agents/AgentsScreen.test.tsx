// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
} from "@tanstack/react-router";
import {
  act,
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { AgentView } from "@/api/agents";
import { keys } from "@/api/keys";
import type { Session } from "@/api/session";
import type {
  QueuedStartEntry,
  WorkerList,
  WorkerProcess,
} from "@/api/workers";
import type { AgentsSearch } from "@/features/workers/search";
import { applyEvent } from "@/live/apply";
import { liveStatusStore } from "@/live/status";
import { agent } from "@/test/agents";
import { byContent } from "@/test/content";
import { helper, projectCost, tokens } from "@/test/cost";
import { localDayStart } from "@/format/days";
import { errorReply, stubFetch, type StubReply } from "@/test/stubFetch";
import {
  areaEntry,
  permissionQuestion,
  providerAccount,
  workerList,
  workerProcess,
} from "@/test/workers";
import { AgentsScreen } from "./AgentsScreen";

afterEach(() => {
  cleanup();
  liveStatusStore.reset();
  vi.unstubAllGlobals();
});

const BASE = "/api/v1/projects/demo";

const launched = {
  account: "work-a",
  runtime: "claude",
  native: true,
  running: true,
  model: "sonnet",
  effort: "medium",
} satisfies NonNullable<WorkerProcess["route"]>;

const selection = { account: "work-b", accounts: ["work-a", "work-b"] };

const team = workerList({
  areas: [areaEntry("web", "frontend", { lead: "web-lead" })],
  workers: [
    workerProcess("web-lead"),
    workerProcess("web-worker", {
      role: "task_worker",
      started_by: "web-lead",
      tasks: ["T-12"],
      model: "sonnet",
      state: "stopping",
    }),
    workerProcess("review", { role: "review_lead", area: null, state: "idle" }),
  ],
  roles: [
    {
      role: "area_lead",
      runtime: "claude",
      runtime_choices: ["claude"],
      cache_ttl: "1h",
      effort: null,
      model: null,
    },
    {
      role: "review_lead",
      runtime: "claude",
      runtime_choices: ["claude"],
      cache_ttl: "1h",
      effort: null,
      model: null,
    },
  ],
});

type Routes = Record<string, StubReply | (() => StubReply)>;

function routes(extra: Routes = {}): Routes {
  return {
    "GET /api/v1/session": { body: { human: "tanim", authenticated: true } },
    [`GET ${BASE}/worker-questions`]: { body: { items: [] } },
    [`GET ${BASE}/needs-you`]: { body: { items: [] } },
    [`GET ${BASE}/reviews/batches`]: { body: { batches: [] } },
    [`GET ${BASE}/board`]: { body: { columns: [] } },
    [`GET ${BASE}/labels`]: {
      body: { labels: [{ name: "frontend", color: "slate" }] },
    },
    ...extra,
  };
}

async function setup(
  agents: AgentView[],
  workers: WorkerList,
  search: AgentsSearch = {},
  onSearch: (next: AgentsSearch) => void = () => undefined,
  session: Session = { human: "tanim", authenticated: true },
) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  queryClient.setQueryData(keys.agents("demo"), agents);
  queryClient.setQueryData(keys.session(), session);
  queryClient.setQueryData(keys.workers("demo"), workers);
  queryClient.setQueryData(keys.areas("demo"), workers);
  const root = createRootRoute();
  const index = createRoute({
    getParentRoute: () => root,
    path: "/",
    component: () => (
      <AgentsScreen slug="demo" search={search} onSearch={onSearch} />
    ),
  });
  const router = createRouter({
    routeTree: root.addChildren([index]),
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });
  render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  await screen.findByRole("heading", { name: "Agents" });
  return queryClient;
}

function row(name: string): HTMLElement {
  const item = screen
    .getAllByText(`@${name}`)
    .map((element) => element.closest("li"))
    .find((element) => element !== null);
  if (!item) throw new Error(`no row for ${name}`);
  return item;
}

/** Opens a worker's row to its session, where Model, Context and New session are. */
async function openRow(name: string): Promise<HTMLElement> {
  const toggle = within(row(name)).getByRole("button", {
    name: `Session of @${name}`,
  });
  if (toggle.getAttribute("aria-expanded") !== "true") {
    await userEvent.click(toggle);
  }
  return row(name);
}

function startButton(): HTMLElement {
  const [first] = screen.getAllByRole("button", { name: "Start a lead" });
  if (!first) throw new Error("no start button");
  return first;
}

describe("AgentsScreen", () => {
  it("shows how to start when no agent connected and fold runs no worker", async () => {
    stubFetch(routes());
    await setup([], workerList());
    const empty = screen.getByRole("region", { name: "No agents yet" });
    expect(within(empty).getByText("fld claude")).toBeTruthy();
    expect(
      within(empty).getByRole("button", { name: "Start a lead" }),
    ).toBeTruthy();
  });

  it("says that older ended agents and stopped workers are not listed once the stopped rows reach the daemon's limit", async () => {
    stubFetch(routes());
    const stopped = Array.from({ length: 5 }, (_, i) =>
      workerProcess(`old-${String(i)}`, { state: "stopped" }),
    );
    await setup(
      [agent("main")],
      workerList({ workers: [...stopped, ...team.workers] }),
    );
    expect(
      await screen.findByText("Older stopped workers are not listed."),
    ).toBeTruthy();
  });

  it("says nothing about older rows while fewer stopped workers than the limit are listed", async () => {
    stubFetch(routes());
    await setup([agent("main")], team);
    expect(screen.queryByText(/are not listed/)).toBeNull();
  });

  it("offers Start and Stop only to a named human", async () => {
    stubFetch(
      routes({
        "GET /api/v1/session": { body: { human: null, authenticated: true } },
      }),
    );
    await setup([agent("main")], team, {}, undefined, {
      human: null,
      authenticated: true,
    });
    expect(screen.queryByRole("button", { name: "Start a lead" })).toBeNull();
    expect(screen.queryByRole("button", { name: /^Stop/ })).toBeNull();
  });

  it("shows the main agent alone with the no-leads state", async () => {
    stubFetch(routes());
    await setup([agent("main")], workerList());
    expect(screen.getByText("No leads yet")).toBeTruthy();
    expect(
      screen.getByText(byContent(/Ask @main to plan the work/)),
    ).toBeTruthy();
    expect(within(row("main")).getByText("active")).toBeTruthy();
    expect(await within(row("main")).findByText("@tanim")).toBeTruthy();
  });

  it("groups the team under the main agent, the areas and review", async () => {
    stubFetch(routes());
    await setup([agent("main")], team);
    const table = screen.getByRole("region", { name: "Team" });
    expect(within(table).getByText("Main agent")).toBeTruthy();
    expect(await within(table).findByText("frontend")).toBeTruthy();
    expect(
      within(table).getByText("area web · lead owns 0 tasks"),
    ).toBeTruthy();
    expect(within(table).getByText("Review")).toBeTruthy();
    const lead = row("web-lead");
    expect(within(lead).getByText("Area lead")).toBeTruthy();
    expect(within(lead).getByText("$5.87")).toBeTruthy();
    expect(within(lead).queryByText("91%")).toBeNull();
    expect(within(table).queryByText(/cache/i)).toBeNull();
    expect(within(lead).queryByText("164k")).toBeNull();
    expect(within(await openRow("web-lead")).getByText("164k")).toBeTruthy();
    const taskWorker = row("web-worker");
    expect(within(taskWorker).getByText("T-12")).toBeTruthy();
    expect(
      within(taskWorker).getByRole("button", { name: "Stopping web-worker…" })
        .textContent,
    ).toContain("Stopping…");
    expect(
      within(row("review")).getByText("waiting for its next turn"),
    ).toBeTruthy();
  });

  it("keeps the selection, launch, requested override and latest model distinct", async () => {
    stubFetch(routes());
    await setup(
      [agent("main")],
      workerList({
        account: selection,
        workers: [
          workerProcess("web-lead", {
            route: launched,
            requested_model: "haiku",
            model: "claude-sonnet-4-6",
            previous_sessions: [
              {
                session_id: "abcd1234-ended",
                reason: "account_changed",
                ended_at: 1,
                account: "work-old",
              },
            ],
          }),
        ],
      }),
    );
    expect(row("main").textContent).not.toContain("work-b");
    const lead = within(row("web-lead"));
    for (const fact of [
      "Selected work-b",
      "Running on work-a (Claude Code)",
      "Runtime Claude Code",
      "Launch model sonnet",
      "Effort medium (set by fold)",
      "Model override haiku",
      "Sign-in Separate profile",
    ]) {
      expect(lead.getByText(byContent(fact))).toBeTruthy();
    }
    const detail = within(await openRow("web-lead"));
    expect(detail.getByText("Selected").nextElementSibling?.textContent).toBe(
      "work-b",
    );
    expect(detail.getByText("Running on").nextElementSibling?.textContent).toBe(
      "work-a (Claude Code)",
    );
    expect(detail.getByText("Runtime").nextElementSibling?.textContent).toBe(
      "Claude Code",
    );
    expect(
      detail.getByText("Latest model").nextElementSibling?.textContent,
    ).toBe("claude-sonnet-4-6");
    expect(
      detail.getByText(/abcd1234 · work-old · binding changed/),
    ).toBeTruthy();
  });

  it("shows an omp reviewer's own login and launch without presenting unknown cost as zero", async () => {
    const run = workerProcess("review-1", {
      role: "reviewer",
      area: null,
      state: "idle",
      proposals: ["P-1"],
      route: {
        runtime: "omp",
        account: "gpt-1",
        running: true,
        native: false,
        model: "openai-codex/gpt-6.3-astra",
      },
      waits_for: "login",
      cost_micro_usd: 0,
      transcript: null,
    });
    const list = workerList({
      workers: [run],
      account: selection,
      providers: [
        providerAccount("anthropic", selection.account, selection.accounts),
        providerAccount("openai-codex", "gpt-2", ["gpt-1", "gpt-2", "gpt-3"]),
      ],
    });
    const calls = stubFetch(
      routes({
        [`GET ${BASE}/workers`]: { body: list },
        [`PUT ${BASE}/account`]: errorReply(409, "stale_version"),
      }),
    );
    await setup([], list);
    const line = row("review-1").textContent;
    expect(line).toContain("Running on gpt-1");
    expect(line).toContain("Selected gpt-2");
    // A launch that passed no effort ran at the runtime's default, which no runtime reports.
    expect(line).not.toContain("Effort");
    expect(line).not.toContain("work-b");
    expect(line).toContain("Runtime omp");
    expect(line).toContain("Unavailable");
    expect(
      within(await openRow("review-1")).queryByText("Transcript"),
    ).toBeNull();
    expect(screen.getByText("1 reviewer waits.")).toBeTruthy();
    expect(
      screen.getByText(
        "To wait, do nothing. fold tries the waiting turns again when the gpt-2 login works.",
      ),
    ).toBeTruthy();
    await userEvent.click(
      screen.getByRole("button", { name: "Switch account" }),
    );
    expect(screen.queryByRole("menuitem", { name: /^work-a/ })).toBeNull();
    await userEvent.click(
      await screen.findByRole("menuitem", { name: /^gpt-3/ }),
    );
    await screen.findByText(/The selection changed/);
    expect(calls.find((call) => call.method === "PUT")?.body).toEqual({
      provider: "openai-codex",
      expected_account: "gpt-2",
      account: "gpt-3",
    });
  });

  it("requires a fresh handoff decision if the selected destination changes while the dialog is open", async () => {
    const astra = "openai-codex/gpt-6.3-astra";
    const run = workerProcess("review-1", {
      role: "reviewer",
      area: null,
      state: "idle",
      proposals: ["P-1"],
      route: launched,
      planned_runtime: "claude",
      planned_model: "sonnet",
    });
    const list = workerList({
      workers: [run],
      roles: [
        {
          role: "reviewer",
          runtime: "omp",
          runtime_choices: ["claude", "omp"],
          model: astra,
          cache_ttl: "1h",
          effort: null,
        },
      ],
      account: selection,
      providers: [
        providerAccount("anthropic", selection.account, selection.accounts),
        providerAccount("openai-codex", "gpt-1", ["gpt-1", "gpt-2"]),
      ],
    });
    const updated = {
      ...list,
      providers: [
        providerAccount("anthropic", selection.account, selection.accounts),
        providerAccount("openai-codex", "gpt-2", ["gpt-2"]),
      ],
    };
    const calls = stubFetch(
      routes({
        [`GET ${BASE}/workers`]: { body: updated },
        [`GET ${BASE}/agents`]: { body: { agents: [] } },
        [`POST ${BASE}/workers/review-1/apply-settings`]: { status: 204 },
      }),
    );
    const client = await setup([], list);
    const handoff = { name: "Continue with current role settings" };
    await userEvent.click(await screen.findByRole("button", handoff));
    expect((await screen.findByRole("dialog")).textContent).toContain(
      "OpenAI Codex · gpt-1",
    );
    act(() => {
      client.setQueryData(keys.workers("demo"), updated);
    });
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull();
    });
    expect(calls.filter((call) => call.method === "POST")).toHaveLength(0);
    await userEvent.click(await screen.findByRole("button", handoff));
    const dialog = await screen.findByRole("dialog");
    expect(dialog.textContent).toContain("P-1");
    expect(dialog.textContent).toContain("OpenAI Codex · gpt-2");
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Confirm handoff" }),
    );
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull();
    });
    expect(
      calls.filter((call) => call.method === "POST").map((call) => call.body),
    ).toEqual([
      {
        expected_session: run.session_id,
        expected_runtime: "omp",
        expected_model: astra,
        expected_account: "gpt-2",
      },
    ]);
  });

  it("does not offer to replace a busy or overridden assignment, or one waiting for permission", async () => {
    const worker = workerProcess("web-lead", {
      state: "idle",
      route: launched,
      planned_runtime: "claude",
      planned_model: "sonnet",
    });
    stubFetch(
      routes({
        [`GET ${BASE}/worker-questions`]: {
          body: { items: [permissionQuestion({ worker: "web-lead" })] },
        },
      }),
    );
    await setup(
      [],
      workerList({
        roles: [
          {
            role: "area_lead",
            runtime: "claude",
            runtime_choices: ["claude"],
            model: "opus",
            cache_ttl: "1h",
            effort: null,
          },
        ],
        workers: [
          worker,
          {
            ...worker,
            name: "busy",
            state: "working",
            pending_move: { runtime: "claude", model: "opus" },
          },
          { ...worker, name: "pinned", requested_model: "sonnet" },
        ],
      }),
    );
    await screen.findByText("Answer the permission request first.");
    expect(row("busy").textContent).toContain(
      "The move waits for the worker's next safe boundary.",
    );
    expect(row("pinned").textContent).toContain(
      "A model override takes precedence.",
    );
    expect(
      screen.queryByRole("button", {
        name: "Continue with current role settings",
      }),
    ).toBeNull();
  });

  it("shows a known running account but no fallback selection when config is unavailable", async () => {
    stubFetch(routes());
    await setup(
      [],
      workerList({
        limits: null,
        workers: [workerProcess("web-lead", { route: launched })],
      }),
    );
    expect(
      screen.getByText("Selection unknown · Check .fold/config.toml"),
    ).toBeTruthy();
    expect(screen.queryByText("default")).toBeNull();
    expect(row("web-lead").textContent).toContain("Running on work-a");
    const detail = within(await openRow("web-lead"));
    expect(detail.getByText("Selection").nextElementSibling?.textContent).toBe(
      "Unknown",
    );
    expect(detail.getByText("Running on").nextElementSibling?.textContent).toBe(
      "work-a (Claude Code)",
    );
    expect(detail.queryByText("default")).toBeNull();
  });

  it("distinguishes a paused worker's last launch from an unrecorded or failed launch", async () => {
    stubFetch(routes());
    await setup(
      [],
      workerList({
        account: { account: "removed", accounts: ["work-a"] },
        pause: { paused_since: 1, paused_by: "human:ana" },
        workers: [
          workerProcess("web-lead", {
            state: "idle",
            route: { ...launched, running: false },
          }),
          workerProcess("review", {
            role: "review_lead",
            area: null,
            state: "failed",
            failed_reason: "account_not_found",
          }),
        ],
      }),
    );
    expect(
      screen.getByText(/Not available on this host/).textContent,
    ).toContain("Project paused");
    expect(within(row("web-lead")).getByText("paused")).toBeTruthy();
    expect(
      within(row("web-lead")).getByText(
        byContent("Last launch work-a (Claude Code)"),
      ),
    ).toBeTruthy();
    expect(row("web-lead").textContent).toContain("Binding Inactive");
    expect(row("web-lead").textContent).not.toContain("Running on");
    expect(row("review").textContent).toContain("No binding recorded");
    expect(row("review").textContent).not.toContain("Runtime");
    expect(row("review").textContent).toContain("account not found");
    expect((await openRow("review")).textContent).toContain(
      "Check the selected account in Settings.",
    );
  });

  it.each([
    "workers.account_changed",
    "worker.route_bound",
    "snapshot",
  ] as const)(
    "re-reads the selected and attached accounts after %s instead of trusting event data",
    async (type) => {
      const bound = type !== "workers.account_changed";
      const before = workerList({
        account: bound ? selection : { ...selection, account: "work-a" },
        workers: [
          workerProcess("web-lead", { state: "idle", route: launched }),
        ],
      });
      stubFetch(
        routes({
          [`GET ${BASE}/agents`]: { body: { agents: [] } },
          [`GET ${BASE}/workers`]: {
            body: workerList({
              account: selection,
              workers: [
                workerProcess("web-lead", {
                  state: "idle",
                  route: bound ? { ...launched, account: "work-b" } : launched,
                }),
              ],
            }),
          },
        }),
      );
      const client = await setup([], before);
      expect(row("web-lead").textContent).toContain("Running on work-a");
      act(() => {
        applyEvent(
          client,
          "demo",
          type === "snapshot"
            ? { kind: "snapshot", seq: 10, workspaces: [] }
            : {
                kind: "event",
                seq: 10,
                type,
                actor: "fold",
                task: null,
                workspace: null,
                proposal: null,
                revision: null,
                created_at: 10,
                data: { agent: "web-lead", account: "older", new: "older" },
              },
        );
      });
      await waitFor(() => {
        const text = row("web-lead").textContent;
        expect(text).toContain("Selected work-b");
        expect(text).toContain(
          bound ? "Running on work-b" : "Running on work-a (Claude Code)",
        );
      });
    },
  );

  it("marks the last known binding during a disconnect and a failed refresh, then recovers", async () => {
    let unavailable = true;
    const workers = workerList({
      account: selection,
      workers: [workerProcess("web-lead", { route: launched })],
    });
    stubFetch(
      routes({
        [`GET ${BASE}/workers`]: () =>
          unavailable
            ? errorReply(503, "project_unavailable")
            : { body: workers },
      }),
    );
    const client = await setup([], workers);
    act(() => {
      liveStatusStore.set({ state: "reconnecting" });
    });
    expect(await screen.findByText(/Live updates paused/)).toBeTruthy();
    expect(row("web-lead").textContent).toContain("Last seen on work-a");
    await act(async () => {
      liveStatusStore.set({ state: "live" });
      await client.invalidateQueries({ queryKey: keys.workers("demo") });
    });
    expect(await screen.findByText("Could not refresh workers.")).toBeTruthy();
    expect(row("web-lead").textContent).not.toContain("Running on");
    unavailable = false;
    await userEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(
      await within(row("web-lead")).findByText(
        byContent("Running on work-a (Claude Code)"),
      ),
    ).toBeTruthy();
  });

  it("lists each waiting start with its reason, and follows a change of the queue without a reload", async () => {
    stubFetch(routes());
    const queue: QueuedStartEntry[] = [
      {
        position: 1,
        role: "task_worker",
        area: "web",
        name: null,
        tasks: ["T-385"],
        proposals: [],
        plan: null,
        priority: false,
        queued_by: "web-lead",
        queued_at: Date.now(),
        waiting_for: "setup_of_main_failed",
        owed_agent: null,
      },
    ];
    const client = await setup([agent("main")], { ...team, queue });
    const waiting = screen.getByRole("region", { name: "Waiting starts" });
    const first = within(waiting).getByRole("listitem");
    expect(first.textContent).toContain("Task worker for T-385");
    expect(first.getAttribute("data-wait-tone")).toBe("person");
    expect(first.textContent).toContain("The setup of main failed");
    act(() => {
      client.setQueryData(keys.workers("demo"), {
        ...team,
        queue: [
          {
            ...queue[0],
            waiting_for: "owed_resume",
            owed_agent: "reviewer-66",
          },
        ],
      });
    });
    expect(
      await within(waiting).findByText("Waits for the resume of reviewer-66"),
    ).toBeTruthy();
    act(() => {
      client.setQueryData(keys.workers("demo"), { ...team, queue: [] });
    });
    await waitFor(() => {
      expect(
        screen.queryByRole("region", { name: "Waiting starts" }),
      ).toBeNull();
    });
  });

  it("keeps Stop pending until the list shows the daemon's new state", async () => {
    let stopped = false;
    stubFetch(
      routes({
        [`POST ${BASE}/workers/web-lead/stop`]: () => {
          stopped = true;
          return { body: workerProcess("web-lead", { state: "stopping" }) };
        },
        [`GET ${BASE}/workers`]: () => ({
          body: stopped
            ? workerList({
                areas: team.areas,
                workers: [
                  workerProcess("web-lead", { state: "stopped", exit_code: 0 }),
                ],
              })
            : team,
        }),
      }),
    );
    await setup([], team);
    await userEvent.click(
      within(row("web-lead")).getByRole("button", { name: "Stop web-lead" }),
    );
    await waitFor(() => {
      expect(within(row("web-lead")).getByText("stopped")).toBeTruthy();
    });
    expect(
      within(row("web-lead")).queryByRole("button", { name: /^Stop/ }),
    ).toBeNull();
    expect(within(row("web-lead")).getByText("exit code 0")).toBeTruthy();
    expect(
      within(await openRow("web-lead")).getByRole("button", {
        name: "Start web-lead in a new session",
      }),
    ).toBeTruthy();
  });

  it("starts a worker in a new session after the human confirms", async () => {
    let restarted = false;
    const calls = stubFetch(
      routes({
        [`POST ${BASE}/workers/web-lead/restart`]: () => {
          restarted = true;
          return { body: workerProcess("web-lead", { state: "starting" }) };
        },
        [`GET ${BASE}/workers`]: () => ({
          body: restarted
            ? workerList({
                areas: team.areas,
                workers: [
                  workerProcess("web-lead", {
                    previous_sessions: [
                      { session_id: "s-1", reason: "requested", ended_at: 1 },
                    ],
                  }),
                ],
              })
            : team,
        }),
      }),
    );
    await setup([], team);
    await userEvent.click(
      within(await openRow("web-lead")).getByRole("button", {
        name: "Start web-lead in a new session",
      }),
    );
    const dialog = await screen.findByRole("dialog", {
      name: "Start web-lead in a new session",
    });
    await userEvent.type(
      within(dialog).getByLabelText("Instructions"),
      "Plan again.",
    );
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Start new session" }),
    );
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull();
    });
    const sent = calls.find((call) => call.path.endsWith("/restart"));
    expect(sent?.body).toEqual({ instructions: "Plan again." });
    expect(
      await within(row("web-lead")).findByText("Area lead · 1 earlier session"),
    ).toBeTruthy();
  });

  it("shows a refused restart in the dialog with its code", async () => {
    stubFetch(
      routes({
        [`POST ${BASE}/workers/web-lead/restart`]: errorReply(
          409,
          "project_paused",
        ),
      }),
    );
    await setup([], team);
    await userEvent.click(
      within(await openRow("web-lead")).getByRole("button", {
        name: "Start web-lead in a new session",
      }),
    );
    const dialog = await screen.findByRole("dialog");
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Start new session" }),
    );
    const alert = await within(dialog).findByRole("alert");
    expect(alert.textContent).toContain(
      "The agents of this project are paused.",
    );
    expect(alert.textContent).toContain("code: project_paused");
  });

  it("shows a refused stop with its code", async () => {
    stubFetch(
      routes({
        [`POST ${BASE}/workers/web-lead/stop`]: errorReply(
          404,
          "worker_process_not_found",
        ),
      }),
    );
    await setup([], team);
    await userEvent.click(
      within(row("web-lead")).getByRole("button", { name: "Stop web-lead" }),
    );
    const alert = await within(row("web-lead")).findByRole("alert");
    expect(alert.textContent).toContain(
      "fold runs no process for this worker.",
    );
    expect(alert.textContent).toContain("code: worker_process_not_found");
  });

  it("starts a lead from the dialog and follows its steps from the stream", async () => {
    let started = false;
    const calls = stubFetch(
      routes({
        [`POST ${BASE}/workers`]: () => {
          started = true;
          return {
            status: 201,
            body: workerProcess("web-lead", { state: "starting" }),
          };
        },
        [`GET ${BASE}/workers`]: () => ({
          body: started
            ? workerList({
                areas: team.areas,
                workers: [workerProcess("web-lead", { state: "working" })],
              })
            : workerList({ areas: team.areas }),
        }),
      }),
    );
    const client = await setup(
      [agent("main")],
      workerList({ areas: team.areas }),
    );
    await userEvent.click(startButton());
    const dialog = screen.getByRole("dialog", { name: "Start a lead" });
    expect(
      within(dialog).getByRole("radio", { name: "Area lead" }),
    ).toHaveProperty("checked", true);
    await userEvent.selectOptions(
      within(dialog).getByLabelText("Model"),
      "sonnet",
    );
    await userEvent.type(
      within(dialog).getByLabelText("Instructions"),
      "Own the web area",
    );
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Start lead" }),
    );
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull();
    });
    expect(calls.find((c) => c.method === "POST")?.body).toEqual({
      role: "area_lead",
      area: "web",
      model: "sonnet",
      instructions: "Own the web area",
    });
    expect(within(row("web-lead")).getByText("working")).toBeTruthy();
    act(() => {
      applyEvent(client, "demo", {
        kind: "worker_output",
        agent: "web-lead",
        step: "tool_use",
        tool: "Agent",
        text_length: null,
      });
    });
    expect(await within(row("web-lead")).findByText("Agent")).toBeTruthy();
  });

  it("keeps the dialog open with the refusal and its code", async () => {
    stubFetch(
      routes({ [`POST ${BASE}/workers`]: errorReply(409, "area_has_lead") }),
    );
    await setup([agent("main")], team);
    await userEvent.click(startButton());
    const dialog = screen.getByRole("dialog", { name: "Start a lead" });
    expect(within(dialog).queryByText("Cache time")).toBeNull();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Start lead" }),
    );
    const alert = await within(dialog).findByRole("alert");
    expect(alert.textContent).toContain(
      "A lead for the web area is already running.",
    );
    expect(alert.textContent).toContain("code: area_has_lead");
  });

  it("starts the review lead without an area", async () => {
    const calls = stubFetch(
      routes({
        [`POST ${BASE}/workers`]: {
          status: 201,
          body: workerProcess("review", { role: "review_lead", area: null }),
        },
        [`GET ${BASE}/workers`]: { body: team },
      }),
    );
    await setup([agent("main")], team);
    await userEvent.click(startButton());
    const dialog = screen.getByRole("dialog", { name: "Start a lead" });
    await userEvent.click(
      within(dialog).getByRole("radio", { name: "Review lead" }),
    );
    expect(within(dialog).queryByText("Area")).toBeNull();
    expect(
      within(dialog).getByText(/gives one proposal or a group of related ones/),
    ).toBeTruthy();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Start lead" }),
    );
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull();
    });
    expect(calls.find((c) => c.method === "POST")?.body).toEqual({
      role: "review_lead",
    });
  });

  it("asks for a permission answer and shows the daemon's answer", async () => {
    const question = permissionQuestion({ worker: "web-worker" });
    let answered = false;
    const calls = stubFetch(
      routes({
        [`GET ${BASE}/worker-questions`]: () => ({
          body: { items: answered ? [] : [question] },
        }),
        [`POST ${BASE}/worker-questions/pq-3/answer`]: () => {
          answered = true;
          return {
            body: {
              ...question,
              answer: {
                behavior: "allow",
                answered_by: "human:tanim",
                message: null,
                answered_at: Date.now(),
              },
            },
          };
        },
      }),
    );
    const onSearch = vi.fn();
    await setup([], team, { question: "pq-3" }, onSearch);
    const panel = screen.getByRole("complementary", {
      name: "Permission question",
    });
    expect(await within(panel).findByText("Bash")).toBeTruthy();
    expect(within(panel).getByText("Task worker")).toBeTruthy();
    expect(await within(row("web-worker")).findByText("asks you")).toBeTruthy();
    await userEvent.click(within(panel).getByRole("button", { name: "Allow" }));
    const status = await within(panel).findByRole("status");
    expect(status.textContent).toContain("Allowed by @tanim");
    expect(calls.find((c) => c.method === "POST")?.body).toEqual({
      behavior: "allow",
    });
    await userEvent.click(within(panel).getByRole("button", { name: "Close" }));
    expect(onSearch).toHaveBeenCalledWith({});
  });

  it("says when the asked question is no longer open", async () => {
    stubFetch(routes());
    await setup([], team, { question: "pq-9" });
    const panel = screen.getByRole("complementary", {
      name: "Permission question",
    });
    expect(
      await within(panel).findByText(/no open request any more/),
    ).toBeTruthy();
  });

  it("shows a refused answer with its code", async () => {
    stubFetch(
      routes({
        [`GET ${BASE}/worker-questions`]: {
          body: {
            items: [permissionQuestion({ input: {} })],
          },
        },
        [`POST ${BASE}/worker-questions/pq-3/answer`]: errorReply(
          409,
          "permission_question_closed",
        ),
      }),
    );
    await setup([], team, { question: "pq-3" });
    const panel = screen.getByRole("complementary", {
      name: "Permission question",
    });
    await within(panel).findByText("Bash");
    await userEvent.click(within(panel).getByRole("button", { name: "Deny" }));
    const alert = await within(panel).findByRole("alert");
    expect(alert.textContent).toContain("code: permission_question_closed");
  });

  it("opens the Cost tab with its range, its totals, its tables and the main agent's note", async () => {
    const calls = stubFetch(
      routes({
        [`GET ${BASE}/cost`]: { body: projectCost(localDayStart(Date.now())) },
      }),
    );
    const searches: AgentsSearch[] = [];
    await setup([], team, { tab: "cost", range: "week" }, (next) => {
      searches.push(next);
    });
    const totals = await screen.findByRole("list", { name: "Totals" });
    expect(within(totals).getByText("$10.00")).toBeTruthy();
    expect(within(totals).getByText("60% · 2 workers")).toBeTruthy();
    const since = calls.find((call) => call.path === `${BASE}/cost`)?.search;
    expect(Number(since?.get("since"))).toBeLessThan(Date.now());
    // A tile's tokens are its hover text, which focus opens as well.
    expect(within(totals).queryByText(/2\.0M tokens/)).toBeNull();
    const total = within(totals).getByText("Total").closest("li");
    act(() => {
      total?.focus();
    });
    expect((await screen.findByRole("tooltip")).textContent).toContain(
      "2.0M tokens · 160.0k output",
    );
    expect(screen.getByRole("region", { name: "Cost by day" })).toBeTruthy();
    const tokens = screen.getByRole("region", { name: "Tokens" });
    expect(within(tokens).getByText("Cache read")).toBeTruthy();
    expect(
      within(tokens).getByText("87% of the input came from the prompt cache"),
    ).toBeTruthy();
    const measure = screen.getByRole("group", { name: "Measure" });
    await userEvent.click(
      within(measure).getByRole("button", { name: "Tokens" }),
    );
    expect(
      within(measure)
        .getByRole("button", { name: "Tokens" })
        .getAttribute("aria-pressed"),
    ).toBe("true");
    expect(screen.getByRole("region", { name: "Tokens by day" })).toBeTruthy();
    const tasks = screen.getByRole("region", { name: "Tasks" });
    expect(within(tasks).getByText("1.1M")).toBeTruthy();
    expect(
      within(tasks).getByRole("link", { name: /T-12/ }).getAttribute("href"),
    ).toBe("/p/demo/t/T-12");
    expect(within(tasks).getAllByText("—").length).toBeGreaterThan(0);
    const workers = screen.getByRole("region", { name: "Workers" });
    expect(within(workers).getByText("stopped")).toBeTruthy();
    expect(within(workers).getByText("64.0k")).toBeTruthy();
    expect(screen.getByText(/does not supervise/)).toBeTruthy();
    expect(
      screen
        .getByRole("button", { name: "Last 7 days" })
        .getAttribute("aria-pressed"),
    ).toBe("true");
    await userEvent.click(screen.getByRole("button", { name: "Today" }));
    await userEvent.click(screen.getByRole("button", { name: "All time" }));
    await userEvent.click(screen.getByRole("tab", { name: "Team" }));
    expect(searches.slice(0, 2)).toEqual([
      { tab: "cost", range: "today" },
      { tab: "cost" },
    ]);
    expect(searches.at(-1)).toEqual({});
  });

  it("shows runtime coverage and links review and rework to the recorded versions", async () => {
    const view = projectCost(localDayStart(Date.now()));
    stubFetch(
      routes({
        [`GET ${BASE}/cost`]: {
          body: {
            ...view,
            measurements: view.measurements.map((entry) =>
              entry.runtime === "omp"
                ? { ...entry, cost_reports: 2, token_reports: 5 }
                : entry,
            ),
          },
        },
      }),
    );
    await setup([], team, { tab: "cost" });
    const panel = within(
      await screen.findByRole("region", { name: "Usage breakdown" }),
    );
    expect(
      panel.getByText("Cost reports: 36 of 40 · Token reports: 39 of 40"),
    ).toBeTruthy();
    expect(
      panel.getByText(/^Native subagent: Breakdown unavailable/),
    ).toBeTruthy();
    expect(panel.queryByText(/Advisor:/)).toBeNull();
    const runtimes = panel.getByRole("list", { name: "Usage by runtime" });
    expect(within(runtimes).getByText("Unknown runtime")).toBeTruthy();
    expect(
      within(runtimes).getByText("omp").closest("li")?.textContent,
    ).toContain(
      "Tokens: 300.0k (partial) · Model calls: Unavailable · Cost: $1.50 (partial)",
    );
    await userEvent.click(panel.getByRole("button", { name: "Milestone" }));
    expect(
      panel.getByRole("link", { name: /G-2 · MS-5/ }).getAttribute("href"),
    ).toBe("/p/demo/milestones/MS-5");
    expect(panel.getByText("Shared")).toBeTruthy();
    expect(panel.getByText("Unattributed")).toBeTruthy();
    await userEvent.click(panel.getByRole("button", { name: "Proposal" }));
    expect(
      panel.getByRole("link", { name: /P-3 v2 · Review/ }).getAttribute("href"),
    ).toBe("/p/demo/proposals/P-3?version=2");
    expect(
      panel.getByRole("link", { name: /P-7 v1 · Rework/ }).getAttribute("href"),
    ).toBe("/p/demo/proposals/P-7?version=1");
  });

  it("leaves out the main agent's note when fold runs the main agent and counts its cost", async () => {
    stubFetch(
      routes({
        [`GET ${BASE}/cost`]: { body: projectCost(localDayStart(Date.now())) },
      }),
    );
    await setup([], { ...team, main_supervised: true }, { tab: "cost" });
    await screen.findByRole("list", { name: "Totals" });
    expect(screen.queryByText(/does not supervise/)).toBeNull();
  });

  it("keeps measured zeros visible when no turn reports a cost", async () => {
    const view = projectCost(localDayStart(Date.now()));
    const zero = tokens(0);
    stubFetch(
      routes({
        [`GET ${BASE}/cost`]: {
          body: {
            ...view,
            total: { ...view.total, tokens: zero, cost_micro_usd: 0 },
            measurements: view.measurements.map((entry) => ({
              ...entry,
              cost_micro_usd: null,
              cost_reports: 0,
              tokens: zero,
              subagent: helper("measured", { reports: entry.turns }),
            })),
          },
        },
      }),
    );
    await setup([], team, { tab: "cost" });
    expect(await screen.findByText("Cost reports unavailable.")).toBeTruthy();
    const totals = screen.getByRole("list", { name: "Totals" });
    expect(within(totals).queryByText("$0.00")).toBeNull();
    const panel = screen.getByRole("region", { name: "Tokens" });
    expect(within(panel).getByText("Cache read")).toBeTruthy();
    expect(within(panel).queryByText(/No turn/)).toBeNull();
    const runtimes = screen.getByRole("list", { name: "Usage by runtime" });
    expect(
      within(runtimes).getByText("omp").closest("li")?.textContent,
    ).toContain("Native subagent: 0 requests · 0 tokens · 6 of 6 reports");
  });

  it("shows the Tokens panel's empty state while no turn reported its tokens", async () => {
    const view = projectCost(localDayStart(Date.now()));
    stubFetch(
      routes({
        [`GET ${BASE}/cost`]: {
          body: {
            ...view,
            total: { ...view.total, tokens: tokens(0) },
            measurements: view.measurements.map((entry) => ({
              ...entry,
              token_reports: 0,
              tokens: tokens(0),
            })),
          },
        },
      }),
    );
    await setup([], team, { tab: "cost" });
    const panel = await screen.findByRole("region", { name: "Tokens" });
    expect(
      within(panel).getByText("No turn in this range reported its tokens."),
    ).toBeTruthy();
    expect(within(panel).queryByText(/prompt cache/)).toBeNull();
  });

  it("says when the range has no cost and shows a failed read with its code", async () => {
    stubFetch(
      routes({
        [`GET ${BASE}/cost`]: {
          body: projectCost(0, {
            measurements: [],
            total: {
              cost_micro_usd: 0,
              tokens: tokens(0),
              turns: 0,
              workers: 0,
            },
          }),
        },
      }),
    );
    await setup([], team, { tab: "cost" });
    expect(await screen.findByText("No cost in this range")).toBeTruthy();
    cleanup();
    stubFetch(
      routes({ [`GET ${BASE}/cost`]: errorReply(503, "project_unavailable") }),
    );
    await setup([], team, { tab: "cost" });
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("project_unavailable");
  });
  it("shows the account of each launch and filters the team by account and by waiting, through the URL", async () => {
    stubFetch(routes());
    const route = (account: string) => ({
      account,
      runtime: "claude" as const,
      native: false,
      running: true,
    });
    const list = workerList({
      ...team,
      providers: [providerAccount("anthropic", "work-b", ["work-a", "work-b"])],
      workers: [
        workerProcess("web-lead", { route: route("work-b") }),
        workerProcess("web-worker", {
          role: "task_worker",
          started_by: "web-lead",
          tasks: ["T-12"],
          state: "idle",
          waits_for: "usage_limit",
          route: route("work-a"),
        }),
        workerProcess("review", {
          role: "review_lead",
          area: null,
          state: "idle",
        }),
      ],
    });
    const searches: AgentsSearch[] = [];
    await setup([], list, {}, (next) => {
      searches.push(next);
    });
    expect(row("web-worker").textContent).toContain("selected work-b");
    const filters = screen.getByRole("group", { name: "Team filters" });
    await userEvent.selectOptions(
      within(filters).getByLabelText("Account"),
      "work-a",
    );
    await userEvent.click(
      within(filters).getByRole("button", { name: "Waiting only" }),
    );
    expect(searches).toEqual([{ account: "work-a" }, { waiting: true }]);
    cleanup();
    stubFetch(routes());
    searches.length = 0;
    await setup([], list, { waiting: true }, (next) => {
      searches.push(next);
    });
    expect(screen.getByText("@web-worker")).toBeTruthy();
    expect(screen.queryByText("@review")).toBeNull();
    cleanup();
    stubFetch(routes());
    await setup([], list, { account: "nobody" }, (next) => {
      searches.push(next);
    });
    const empty = screen.getByRole("region", {
      name: "No agents match the filters",
    });
    await userEvent.click(
      within(empty).getByRole("button", { name: "Clear filters" }),
    );
    expect(searches.at(-1)).toEqual({});
  });

  it("filters the Cost tab through the URL, with its charges, context, login usage and links to the team", async () => {
    const view = projectCost(localDayStart(Date.now()), {
      context: [
        {
          role: "task_worker",
          turns: 20,
          context_reports: 20,
          cache_reports: 20,
          cache_write_1h: 40_000,
          cache_write_5m: 0,
          first: { median: 20_000, p90: 30_000, max: 40_000 },
          peak: { median: 90_000, p90: 120_000, max: 150_000 },
        },
        {
          role: "reviewer",
          turns: 6,
          context_reports: 0,
          cache_reports: 0,
          cache_write_1h: 0,
          cache_write_5m: 0,
          first: null,
          peak: null,
        },
      ],
    });
    stubFetch(
      routes({
        [`GET ${BASE}/cost`]: { body: view },
        "GET /api/v1/connections/usage": {
          body: {
            since: null,
            not_counted: ["old"],
            connections: [
              {
                account: "default",
                account_added_at: null,
                runtime: "claude",
                provider: "anthropic",
                cost_micro_usd: 0,
                cost_reported: false,
                tokens: tokens(100),
                turns: 3,
                workers: 1,
                projects: [],
              },
            ],
          },
        },
      }),
    );
    const searches: AgentsSearch[] = [];
    await setup([], team, { tab: "cost", role: "task_worker" }, (next) => {
      searches.push(next);
    });
    expect(
      (await screen.findByRole("status", { name: "" })).textContent,
    ).toContain("Filtered by Role: Task workers.");
    const charges = screen.getByRole("list", { name: "Charges and coverage" });
    expect(within(charges).getByText("Not reported")).toBeTruthy();
    expect(within(charges).getByText("$6.00")).toBeTruthy();
    const workers = screen.getByRole("region", { name: "Workers" });
    expect(within(workers).queryByText("@reviewer-1")).toBeNull();
    expect(
      within(workers)
        .getByRole("link", { name: "@web-worker" })
        .getAttribute("href"),
    ).toBe("/p/demo/agents?agent=web-worker");
    const context = screen.getByRole("region", { name: "Context by role" });
    expect(within(context).getByText("20.0k · 30.0k · 40.0k")).toBeTruthy();
    expect(within(context).queryByText("Reviewers")).toBeNull();
    const logins = screen.getByRole("region", { name: "Usage by login" });
    expect(
      await within(logins).findByText("default · Claude Code"),
    ).toBeTruthy();
    expect(within(logins).getAllByText("Unknown").length).toBeGreaterThan(0);
    expect(within(logins).getByText(/Not counted.*: old\./)).toBeTruthy();
    await userEvent.click(
      screen.getByRole("button", { name: "Show only claude-sonnet-5" }),
    );
    await userEvent.selectOptions(screen.getByLabelText("Goal"), "G-2");
    await userEvent.selectOptions(screen.getByLabelText("Task"), "T-12");
    await userEvent.click(screen.getByRole("button", { name: "Today" }));
    expect(searches).toEqual([
      { tab: "cost", role: "task_worker", model: "claude-sonnet-5" },
      { tab: "cost", role: "task_worker", goal: "G-2" },
      { tab: "cost", role: "task_worker", task: "T-12" },
      { tab: "cost", role: "task_worker", range: "today" },
    ]);
  });

  it("keeps the Cost tab working when the login usage cannot load, and says no cost matches a filter without turns", async () => {
    stubFetch(
      routes({
        [`GET ${BASE}/cost`]: {
          body: projectCost(localDayStart(Date.now())),
        },
        "GET /api/v1/connections/usage": errorReply(500, "internal_error"),
      }),
    );
    const searches: AgentsSearch[] = [];
    await setup([], team, { tab: "cost", account: "work-z" }, (next) => {
      searches.push(next);
    });
    const empty = await screen.findByRole("region", {
      name: "No cost matches the filters",
    });
    expect(
      await screen.findByText("Could not load the usage by login."),
    ).toBeTruthy();
    expect(screen.queryByRole("region", { name: "Workers" })).toBeNull();
    await userEvent.click(
      within(empty).getByRole("button", { name: "Clear filters" }),
    );
    expect(searches.at(-1)).toEqual({ tab: "cost" });
  });
  it("keeps a partial switch and its Retry failed in Agents after the waits end, retrying only the failed agents", async () => {
    let answer: () => void = () => {};
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    const view = {
      ...providerAccount("anthropic", "work-b", ["work-a", "work-b"]),
      switch: {
        previous: "work-a",
        by: "human:ana",
        selected_at: 1_760_000_000_000,
        result: "partially_applied" as const,
        agents: [
          { name: "web-lead", outcome: "applied" as const, reason: null },
          { name: "web-worker", outcome: "failed" as const, reason: "spawn" },
        ],
      },
    };
    const list = workerList({
      ...team,
      providers: [view],
      workers: [
        workerProcess("web-lead"),
        workerProcess("web-worker", {
          role: "task_worker",
          state: "failed",
          failed_reason: "spawn",
        }),
      ],
    });
    const calls = stubFetch({
      ...routes({ [`GET ${BASE}/workers`]: { body: list } }),
      [`POST ${BASE}/account/retry`]: async () => {
        await answered;
        return { body: view };
      },
    });
    await setup([], list);
    expect(
      screen.getByText("Partially applied · 1 of 2 moved to work-b · 1 failed"),
    ).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Switch account" })).toBeNull();
    act(() => {
      liveStatusStore.set({ state: "reconnecting" });
    });
    expect(
      screen
        .getByRole("button", { name: "Retry failed" })
        .hasAttribute("disabled"),
    ).toBe(true);
    act(() => {
      liveStatusStore.set({ state: "live" });
    });
    await userEvent.click(screen.getByRole("button", { name: "Retry failed" }));
    expect(
      await screen.findByRole("button", {
        name: "Retrying the failed agents…",
      }),
    ).toBeTruthy();
    await waitFor(() => {
      expect(
        calls.find((call) => call.path.endsWith("/account/retry"))?.body,
      ).toEqual({
        provider: "anthropic",
        expected_account: "work-b",
        agents: ["web-worker"],
      });
    });
    answer();
    await screen.findByRole("button", { name: "Retry failed" });
  });
});
