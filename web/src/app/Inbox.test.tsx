// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  Outlet,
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
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import type { TaskStatus } from "@/api/board";
import { notificationStore } from "@/features/notifications/store";
import { applyEvent } from "@/live/apply";
import { isEventEnvelope, type EventEnvelope } from "@/live/envelope";
import { keys } from "@/api/keys";
import type { NeedsYouItem } from "@/api/workers";
import { errorReply, stubFetch } from "@/test/stubFetch";
import { needsItem } from "@/test/workers";
import { Inbox } from "./Inbox";

beforeAll(() => {
  Element.prototype.hasPointerCapture = () => false;
  Element.prototype.releasePointerCapture = () => {};
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

function moved(
  seq: number,
  task: string,
  to: TaskStatus,
  from: TaskStatus = "in_progress",
): EventEnvelope {
  return {
    kind: "event",
    seq,
    type: "task.status_changed",
    actor: "fold",
    task,
    proposal: null,
    workspace: null,
    revision: null,
    data: { from, to },
    created_at: Date.now() + seq,
  };
}

function receive(slug: string, event: EventEnvelope) {
  act(() => {
    notificationStore.receive(slug, event, {
      replay: true,
      title: (task) => (task === "T-12" ? "Add the bell" : null),
    });
  });
}

async function renderInbox(
  items: NeedsYouItem[],
  human: string | null,
  slug = "demo",
  routes: Parameters<typeof stubFetch>[0] = {},
) {
  const calls = stubFetch({
    "GET /api/v1/session": { body: { human, authenticated: true } },
    [`GET /api/v1/projects/${slug}/needs-you`]: { body: { items } },
    [`GET /api/v1/projects/${slug}/main/plans`]: {
      body: { plans: [], next: null },
    },
    [`GET /api/v1/projects/${slug}/goals`]: {
      body: { goals: [], next: null },
    },
    ...routes,
  });
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  const root = createRootRoute({
    component: () => (
      <>
        <Inbox slug={slug} />
        <Outlet />
      </>
    ),
  });
  const index = createRoute({
    getParentRoute: () => root,
    path: "/",
    component: () => <p>Home</p>,
  });
  const agents = createRoute({
    getParentRoute: () => root,
    path: "/p/$slug/agents",
    component: () => <p>Agents screen</p>,
  });
  const task = createRoute({
    getParentRoute: () => root,
    path: "/p/$slug/t/$task",
    component: function TaskScreen() {
      const { task: id } = task.useParams();
      return <p>Task screen {id}</p>;
    },
  });
  const router = createRouter({
    routeTree: root.addChildren([index, agents, task]),
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });
  render(
    <QueryClientProvider client={client}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  await screen.findByText("Home");
  return { client, router, calls };
}

const permission = needsItem({
  kind: "permission",
  screen: "worker",
  question: "pq-3",
  agent: "web-worker",
  tool: "Bash",
  task: "T-12",
});

const openInbox = async (name: RegExp = /^Inbox/) => {
  await userEvent.click(await screen.findByRole("button", { name }));
  return screen.getByRole("dialog", { name: "Inbox" });
};

describe("Inbox, Needs you", () => {
  it("shows no gold count while nothing waits, and opens on the card moves", async () => {
    const { client } = await renderInbox([], "tanim", "quiet");
    await vi.waitFor(() => {
      expect(client.getQueryData(keys.needsYou("quiet"))).toEqual({
        items: [],
      });
    });
    const button = screen.getByRole("button", { name: "Inbox" });
    expect(button.textContent).toBe("Inbox");
    const inbox = await openInbox();
    expect(
      within(inbox)
        .getByRole("tab", { name: /Updates/ })
        .getAttribute("aria-selected"),
    ).toBe("true");
    await userEvent.click(
      within(inbox).getByRole("tab", { name: "Needs you" }),
    );
    expect(within(inbox).getByText("Nothing waits for you.")).toBeTruthy();
  });

  it("lists each goal version that waits for approval, counts it and opens that exact version", async () => {
    const goal = (id: string, version: number, decision: "approve" | null) => ({
      goal: id,
      version,
      outcome: `Outcome of ${id}`,
      owner: "human:ana",
      created_by: "main",
      created_at: 1,
      review: {
        active_version: id === "G-2" ? 1 : null,
        submitted_by: "main",
        submitted_at: Date.now() - 60_000,
        decision,
        decided_by: null,
        decided_at: null,
        reason: null,
      },
    });
    const { router } = await renderInbox([], "tanim", "demo", {
      "GET /api/v1/projects/demo/goals": ({ search }) => ({
        body:
          search.get("after") === "G-1"
            ? { goals: [goal("G-2", 2, null)], next: null }
            : { goals: [goal("G-1", 1, "approve")], next: "G-1" },
      }),
    });
    const inbox = await openInbox(/^Inbox, 1 waits/);
    const approvals = within(
      within(inbox).getByRole("region", { name: "Goal approvals" }),
    );
    const link = approvals.getByRole("link", { name: /Approve G-2 v2/ });
    expect(link.textContent).toContain("replaces active v1");
    expect(link.getAttribute("href")).toBe("/p/demo/goals/G-2?version=2");
    expect(within(inbox).queryByText("Nothing waits for you.")).toBeNull();
    await userEvent.click(link);
    expect(router.state.location.href).toBe("/p/demo/goals/G-2?version=2");
  });

  it("says when the goal approvals could not load", async () => {
    await renderInbox([], "tanim", "demo", {
      "GET /api/v1/projects/demo/goals": errorReply(500, "internal"),
    });
    const inbox = await openInbox();
    await userEvent.click(
      within(inbox).getByRole("tab", { name: "Needs you" }),
    );
    expect(
      await within(inbox).findByText("Goal approvals could not load."),
    ).toBeTruthy();
  });

  it("names who answers what waits under the items", async () => {
    const since = Date.now() - 2 * 60 * 60_000;
    await renderInbox([], "tanim", "demo", {
      "GET /api/v1/projects/demo/needs-you": {
        body: {
          items: [{ ...permission, since }],
          people: [{ human: null, items: 1, new: 1, oldest: since }],
        },
      },
    });
    await screen.findByRole("button", { name: "Inbox, 1 waits for you" });
    const inbox = await openInbox();
    await userEvent.click(
      within(inbox).getByRole("tab", { name: /Needs you/ }),
    );
    expect(
      within(inbox).getByText("Waiting by person: anyone 1, 1 new, oldest 2 h"),
    ).toBeTruthy();
  });

  it("counts the items for this human and opens each item's screen", async () => {
    const { router } = await renderInbox(
      [
        permission,
        needsItem({
          kind: "human_review",
          screen: "proposal",
          proposal: "P-4",
          human: "ana",
        }),
      ],
      "tanim",
    );
    const button = await screen.findByRole("button", {
      name: "Inbox, 1 waits for you",
    });
    expect(button.textContent).toBe("Inbox1");
    const inbox = await openInbox();
    const ask = within(inbox).getByRole("region", { name: "Agents ask you" });
    expect(ask.textContent).toContain("@web-worker asks to run Bash on T-12");
    expect(
      within(inbox).queryByRole("region", { name: "Waiting for you" }),
    ).toBeNull();
    await userEvent.click(within(inbox).getByRole("link"));
    expect(await screen.findByText("Agents screen")).toBeTruthy();
    expect(router.state.location.search).toEqual({ question: "pq-3" });
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("ends the sentence of a review or a draft with its title", async () => {
    await renderInbox(
      [
        needsItem({
          kind: "human_review",
          proposal: "P-4",
          title: "Audit log",
        }),
        needsItem({ kind: "request_draft", request: "RQ-5" }),
      ],
      null,
    );
    const inbox = await openInbox();
    const wait = within(inbox).getByRole("region", { name: "Waiting for you" });
    const [review, draft] = within(wait).getAllByRole("listitem");
    expect(review?.textContent).toContain("P-4 needs your review: Audit log");
    expect(draft?.textContent).toContain("RQ-5 has a draft ready to approve");
  });

  it("marks a human review whose version changes fold-checks.toml, and no other", async () => {
    await renderInbox(
      [
        needsItem({
          kind: "human_review",
          proposal: "P-4",
          title: "Checks",
          changes_checks_file: true,
        }),
        needsItem({
          kind: "human_review",
          proposal: "P-5",
          title: "Plain",
          changes_checks_file: false,
        }),
        needsItem({ kind: "human_review", proposal: "P-6", title: "Absent" }),
      ],
      null,
    );
    const inbox = await openInbox();
    const wait = within(inbox).getByRole("region", { name: "Waiting for you" });
    const [checks, plain, absent] = within(wait).getAllByRole("listitem");
    expect(checks?.textContent).toContain("Changes fold-checks.toml");
    expect(plain?.textContent).not.toContain("fold-checks.toml");
    expect(absent?.textContent).not.toContain("fold-checks.toml");
  });

  it("keeps each id on one line, cuts a long title and gives its whole text on keyboard focus, without a native title", async () => {
    const title = "Record changes in an audit log for every write";
    await renderInbox(
      [
        needsItem({
          kind: "human_review",
          screen: "proposal",
          proposal: "P-4",
          task: "T-7",
          title,
        }),
      ],
      null,
    );
    const inbox = await openInbox();
    expect(within(inbox).getByText("P-4").className).toContain(
      "whitespace-nowrap",
    );
    const sentence = within(inbox).getByText(title).closest(".line-clamp-2");
    expect(sentence).not.toBeNull();
    expect(inbox.querySelector("[title]")).toBeNull();
    expect(screen.queryByRole("tooltip")).toBeNull();
    const link = within(inbox).getByRole("link");
    expect(link.getAttribute("data-state")).toBe("closed");
    act(() => {
      link.focus();
    });
    expect((await screen.findByRole("tooltip")).textContent).toBe(title);
  });

  it("shows an unstash conflict as a line that opens the repository screen and counts it", async () => {
    await renderInbox(
      [
        permission,
        needsItem({
          kind: "unstash_conflicted",
          screen: "repository",
          paths: ["src/forms/index.ts", "a.ts", "b.ts"],
        }),
      ],
      null,
    );
    const inbox = await openInbox(/^Inbox, 2 wait for you/);
    const project = within(inbox).getByRole("region", { name: "Project" });
    expect(within(project).getByText("fld record").tagName).toBe("CODE");
    expect(project.textContent).toContain(
      "Unstash conflicts. Fix the files and run fld record",
    );
    expect(
      within(project).getByText("src/forms/index.ts and 2 more"),
    ).toBeTruthy();
    expect(within(project).getByRole("link").getAttribute("href")).toBe(
      "/p/demo/repository",
    );
    expect(within(inbox).getAllByRole("link")).toHaveLength(2);
  });

  it("shows the command that brings the Git branch back as caption code, and the paths of an item as plain words", async () => {
    await renderInbox(
      [
        needsItem({
          kind: "head_moved",
          screen: "repository",
          reason: "run `git switch main` in the project folder",
        }),
        needsItem({
          kind: "folder_held",
          screen: "repository",
          paths: ["a`b`.md"],
        }),
      ],
      null,
    );
    const inbox = await openInbox();
    const project = within(inbox).getByRole("region", { name: "Project" });
    const command = within(project).getByText("git switch main");
    expect(command.tagName).toBe("CODE");
    expect(command.className).toContain("text-13");
    expect(within(project).getByText("a`b`.md").tagName).toBe("SPAN");
  });

  it("shows a failed setup preflight with its log's end and both actions, and starts over for a newer failure", async () => {
    const failed = needsItem({
      kind: "setup_preflight_failed",
      screen: "repository",
      title: "The [setup] of fold-checks.toml failed on main r1 (exit 4)",
      log: "error: .env not found",
      actions: [
        { action: "run_setup_again" },
        { action: "let_starts_continue" },
      ],
    });
    const { client } = await renderInbox([failed], "tanim", "demo", {
      "POST /api/v1/projects/demo/setup-preflight/runs": {
        status: 202,
        body: { revision: "r1" },
      },
    });
    const inbox = await openInbox();
    const project = within(inbox).getByRole("region", { name: "Project" });
    expect(project.textContent).toContain(
      "Task workers wait until the setup passes",
    );
    expect(project.textContent).toContain("failed on main r1 (exit 4)");
    expect(project.textContent).toContain("error: .env not found");
    expect(within(project).queryByRole("link")).toBeNull();
    expect(
      within(project).getByRole("button", { name: "Let starts continue" }),
    ).toBeTruthy();
    await userEvent.click(
      within(project).getByRole("button", { name: "Run setup again" }),
    );
    expect((await within(project).findByRole("status")).textContent).toContain(
      "fold started the setup of main r1 again",
    );
    act(() => {
      client.setQueryData(keys.needsYou("demo"), {
        items: [
          { ...failed, since: failed.since + 1, log: "error: no database" },
        ],
      });
    });
    await vi.waitFor(() => {
      expect(project.textContent).toContain("error: no database");
    });
    expect(within(project).queryByRole("status")).toBeNull();
  });

  it("shows a failed cleanup with its folder, file, log end and what to do, without a button, and drops it without a reload when the stream says the cleanup passed", async () => {
    const failed = needsItem({
      kind: "cleanup_failed",
      screen: "repository",
      title: "The [cleanup] of fold-checks.toml ran out of time in ws-12",
      code: "workspace_cleanup_timed_out",
      folder: "ws-12",
      paths: ["fold-checks.toml"],
      log: "stopping the database",
      reason: "Stop the services by hand, then run `fld gc`",
    });
    let listed = [failed];
    const { client, calls } = await renderInbox([], "tanim", "demo", {
      "GET /api/v1/projects/demo/needs-you": () => ({
        body: { items: listed },
      }),
    });
    const inbox = await openInbox();
    const project = await within(inbox).findByRole("region", {
      name: "Project",
    });
    expect(project.textContent).toContain(
      "A cleanup ran out of time. Services may still run",
    );
    expect(project.textContent).toContain("ran out of time in ws-12");
    expect(project.textContent).toContain("stopping the database");
    expect(within(project).getByText("fold-checks.toml").tagName).toBe("SPAN");
    expect(within(project).getByText("fld gc").tagName).toBe("CODE");
    expect(within(project).queryByRole("button")).toBeNull();
    const links = within(project).getAllByRole("link");
    expect(links.map((link) => link.getAttribute("href"))).toEqual([
      "/p/demo/repository",
      "/p/demo/diff?to=ws-12",
    ]);
    const before = calls.filter((call) =>
      call.path.endsWith("/needs-you"),
    ).length;
    listed = [];
    const frame: unknown = { kind: "needs_you_changed", project: "demo" };
    if (!isEventEnvelope(frame)) throw new Error("not a frame");
    act(() => {
      applyEvent(client, "demo", frame);
    });
    expect(await screen.findByText("Nothing waits for you.")).toBeTruthy();
    expect(screen.queryByText(/A cleanup ran out of time/)).toBeNull();
    expect(
      calls.filter((call) => call.path.endsWith("/needs-you")).length,
    ).toBe(before + 1);
  });

  it("shows a failed cleanup of the check folder without a code or a log", async () => {
    await renderInbox(
      [
        needsItem({
          kind: "cleanup_failed",
          screen: "repository",
          folder: "checks",
        }),
      ],
      "tanim",
    );
    const inbox = await openInbox();
    const project = within(inbox).getByRole("region", { name: "Project" });
    expect(project.textContent).toContain(
      "A cleanup failed. Services may still run",
    );
    expect(project.textContent).toContain("Check folder of main:");
    expect(within(project).getByText(".fold/checks/main").tagName).toBe("SPAN");
    expect(project.textContent).toContain("The cleanup wrote no output.");
    expect(within(project).getAllByRole("link")).toHaveLength(1);
  });

  it("shows a failed cleanup without a folder", async () => {
    await renderInbox(
      [needsItem({ kind: "cleanup_failed", screen: "repository" })],
      "tanim",
    );
    const inbox = await openInbox();
    const project = within(inbox).getByRole("region", { name: "Project" });
    expect(project.textContent).toContain(
      "A cleanup failed. Services may still run",
    );
    expect(project.textContent).not.toContain("Check folder of main");
    expect(project.textContent).not.toContain("Workspace:");
  });

  it("shows a stalled worker with its whole restart command and Restart worker", async () => {
    await renderInbox(
      [
        needsItem({
          kind: "worker_stalled",
          screen: "task",
          agent: "a-worker-with-a-long-name",
          task: "T-12",
          reason:
            "restart it in a new session: `fld worker restart a-worker-with-a-long-name`",
          activity: {
            state: "silent",
            slot: null,
            call: null,
            since: 1_760_000_000_000,
            supervised: true,
            told: ["web-lead"],
            parked_by: null,
            wait_for: null,
          },
        }),
      ],
      null,
    );
    const inbox = await openInbox();
    const waiting = within(inbox).getByRole("region", {
      name: "Waiting for you",
    });
    const command = within(waiting).getByText(
      "fld worker restart a-worker-with-a-long-name",
    );
    const title = command.closest(".basis-full");
    expect(title?.className).toContain("wrap-anywhere");
    expect(title?.className).not.toContain("truncate");
    expect(
      within(waiting).getByRole("button", {
        name: "Restart a-worker-with-a-long-name in a new session",
      }),
    ).toBeTruthy();
  });

  it("shows a blocked integration with its run and next steps, links the proposal and the run apart, and drops it without a reload when the proposal integrates", async () => {
    const blocked = needsItem({
      kind: "integration_blocked",
      screen: "proposal",
      proposal: "P-2",
      task: "T-5",
      title: "Add the audit log",
      version: 3,
      run: "cr-12",
      integration_reason: "fold_failed",
      reason: "read the run's log, fix the fault, then integrate again",
    });
    let listed = [blocked];
    const { client } = await renderInbox([], "tanim", "demo", {
      "GET /api/v1/projects/demo/needs-you": () => ({
        body: { items: listed },
      }),
    });
    const inbox = await openInbox();
    const wait = await within(inbox).findByRole("region", {
      name: "Waiting for you",
    });
    expect(wait.textContent).toContain(
      "P-2 v3: fold could not run its integration checks (cr-12)",
    );
    expect(wait.textContent).toContain(
      "read the run's log, fix the fault, then integrate again",
    );
    const proposal = within(wait)
      .getAllByRole("link")
      .find((link) => link.getAttribute("href") === "/p/demo/proposals/P-2");
    const run = within(wait).getByRole("link", { name: "Open the check run" });
    expect(proposal).toBeTruthy();
    expect(run.getAttribute("href")).toBe("/p/demo/runs/cr-12");
    expect(proposal?.contains(run)).toBe(false);
    listed = [];
    const frame: unknown = {
      kind: "event",
      seq: 9,
      type: "proposal.integrated",
      actor: "fold",
      task: "T-5",
      proposal: "P-2",
      workspace: null,
      revision: null,
      data: {},
      created_at: Date.now(),
    };
    if (!isEventEnvelope(frame)) throw new Error("not a frame");
    act(() => {
      applyEvent(client, "demo", frame);
    });
    expect(await screen.findByText("Nothing waits for you.")).toBeTruthy();
    expect(
      screen.queryByText(/could not run its integration checks/),
    ).toBeNull();
  });

  it("shows the whole advice of a usage limit, which a cut line would hide, with no tooltip that repeats it", async () => {
    await renderInbox(
      [
        needsItem({
          kind: "usage_limit",
          screen: "worker",
          agents: ["web-lead", "api-worker"],
          limit: "weekly",
          account: "work-a",
          reason:
            "fold runs each waiting turn again after the reset; pause the agents to start no new turns until then",
          actions: [{ action: "pause" }],
        }),
      ],
      null,
    );
    const inbox = await openInbox();
    const project = within(inbox).getByRole("region", { name: "Project" });
    const title = within(project)
      .getByText(/pause the agents to start no new turns until then/)
      .closest(".basis-full");
    expect(title?.className).toContain("wrap-anywhere");
    expect(title?.className).not.toContain("truncate");
    // The line shows the advice whole, so it opens no tooltip that repeats it.
    const link = within(project).getByRole("link");
    expect(link.hasAttribute("data-state")).toBe(false);
    act(() => {
      link.focus();
    });
    expect(screen.queryByRole("tooltip")).toBeNull();
  });

  it("offers the usage limit's targets in one Switch account control under the line, outside its link, with no separate switch button", async () => {
    const { calls } = await renderInbox(
      [
        needsItem({
          kind: "usage_limit",
          provider: "anthropic",
          screen: "worker",
          agents: ["web-lead"],
          limit: "weekly",
          account: "work-a",
          reason: "fold runs each waiting turn again after the reset",
          actions: [
            { action: "pause" },
            { action: "switch_account", account: "default" },
            { action: "switch_account", account: "work-b" },
          ],
        }),
      ],
      "tanim",
    );
    const inbox = await openInbox();
    const project = within(inbox).getByRole("region", { name: "Project" });
    // The list and the switch itself are the LimitActions tests'; the line holds the one opener next to Pause.
    const opener = await within(project).findByRole("button", {
      name: "Switch account",
    });
    expect(opener.getAttribute("aria-haspopup")).toBe("menu");
    expect(opener.closest("a")).toBeNull();
    expect(
      within(project).queryAllByRole("button", {
        name: /Switch to|Choose an account/,
      }),
    ).toHaveLength(0);
    expect(calls.some((call) => call.method === "PUT")).toBe(false);
  });

  it("switches the incident provider and guards its current selection, not the failed launch", async () => {
    const { calls } = await renderInbox(
      [
        needsItem({
          kind: "login_refused",
          provider: "openai",
          account: "old",
          selected_account: "gpt-1",
          agents: ["reviewer"],
          actions: [
            { action: "pause" },
            { action: "switch_account", account: "gpt-2" },
          ],
        }),
      ],
      "tanim",
      "demo",
      {
        "PUT /api/v1/projects/demo/account": {
          body: { account: "gpt-2", accounts: ["gpt-1", "gpt-2"] },
        },
      },
    );
    const inbox = await openInbox();
    expect(within(inbox).getByText(/OpenAI · Selected: gpt-1/)).toBeTruthy();
    await userEvent.click(
      await within(inbox).findByRole("button", { name: "Switch account" }),
    );
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "gpt-2" }),
    );
    await waitFor(() => {
      expect(calls.find((call) => call.method === "PUT")?.body).toEqual({
        provider: "openai",
        account: "gpt-2",
        expected_account: "gpt-1",
      });
    });
  });

  it("refreshes host sign-ins on opening a limit with no previous alternatives", async () => {
    const limit = needsItem({
      kind: "usage_limit",
      provider: "anthropic",
      screen: "worker",
      agents: ["web-lead"],
      account: "work-a",
      actions: [{ action: "pause" }],
    });
    let current = limit;
    const { calls } = await renderInbox([], "tanim", "demo", {
      "GET /api/v1/projects/demo/needs-you": () => ({
        body: { items: [current] },
      }),
    });
    await screen.findByRole("button", { name: /Inbox, 1 waits for you/ });
    current = {
      ...limit,
      actions: [
        ...limit.actions,
        { action: "switch_account", account: "work-new" },
      ],
    };
    const inbox = await openInbox();
    await userEvent.click(
      await within(inbox).findByRole("button", { name: "Switch account" }),
    );
    expect(
      await screen.findByRole("menuitem", { name: "work-new" }),
    ).toBeTruthy();
    expect(calls.some((call) => call.method === "PUT")).toBe(false);
  });

  it("shows a refused login with the account, its whole fix, and one Switch account control outside its link", async () => {
    const { calls } = await renderInbox(
      [
        needsItem({
          kind: "login_refused",
          provider: "anthropic",
          screen: "worker",
          agents: ["web-lead", "api-worker"],
          account: "work-a",
          title: "Invalid API key · Please run /login",
          reason: "check `fld account list` on the host, or switch the account",
          actions: [
            { action: "pause" },
            { action: "switch_account", account: "work-b" },
          ],
        }),
      ],
      "tanim",
    );
    const inbox = await openInbox();
    const project = within(inbox).getByRole("region", { name: "Project" });
    expect(
      within(project).getByText(/The Claude Code login of/).textContent,
    ).toContain("work-a");
    const command = within(project).getByText("fld account list");
    const title = command.closest(".basis-full");
    expect(title?.className).toContain("wrap-anywhere");
    expect(title?.className).not.toContain("truncate");
    const opener = await within(project).findByRole("button", {
      name: "Switch account",
    });
    expect(opener.closest("a")).toBeNull();
    const [line, manage] = within(project).getAllByRole("link");
    expect(line?.contains(command)).toBe(true);
    expect(manage?.textContent).toBe("Manage logins");
    expect(manage?.getAttribute("href")).toBe("/p/demo/settings#accounts");
    expect(line?.contains(manage ?? null)).toBe(false);
    expect(calls.some((call) => call.method === "PUT")).toBe(false);
  });

  it("shows main's invalid checks file as a line that opens nothing and counts it", async () => {
    await renderInbox(
      [
        permission,
        needsItem({
          kind: "checks_file_invalid_on_main",
          screen: "repository",
          title: "fold-checks.toml line 12: unknown field `tiemout`",
          paths: ["fold-checks.toml"],
        }),
      ],
      null,
    );
    const inbox = await openInbox(/^Inbox, 2 wait for you/);
    const project = within(inbox).getByRole("region", { name: "Project" });
    expect(
      within(project).getByText(
        "Integrations wait until the checks file on main is fixed",
      ),
    ).toBeTruthy();
    expect(
      within(project).getByText(
        "fold-checks.toml line 12: unknown field `tiemout`",
      ),
    ).toBeTruthy();
    expect(within(project).queryByRole("link")).toBeNull();
  });
});

describe("Inbox, Updates", () => {
  it("groups the moves of one task in one row and marks them read once shown", async () => {
    await renderInbox([permission], null, "count");
    receive("count", moved(1, "T-12", "review"));
    receive("count", moved(2, "T-14", "done"));
    receive("count", moved(3, "T-12", "done", "review"));
    await screen.findByRole("button", {
      name: "Inbox, 1 waits for you, 3 new updates",
    });
    const inbox = await openInbox();
    const updates = within(inbox).getByRole("tab", { name: /Updates/ });
    expect(updates.textContent).toBe("Updates3 new");
    await userEvent.click(updates);
    const rows = within(inbox).getAllByRole("listitem");
    expect(rows).toHaveLength(2);
    expect(
      within(inbox).getByRole("link", {
        name: /^T-12 moved In progress to Review to Done/,
      }),
    ).toBeTruthy();
    expect(
      within(inbox).getByRole("link", {
        name: /^T-14 moved In progress to Done/,
      }),
    ).toBeTruthy();
    expect(within(inbox).getByText("Add the bell")).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "Inbox, 1 waits for you" }),
    ).toBeTruthy();
  });

  it("opens the task of a row", async () => {
    await renderInbox([], null, "open");
    receive("open", moved(1, "T-12", "review"));
    const inbox = await openInbox();
    await userEvent.click(
      within(inbox).getByRole("link", { name: /T-12 moved/ }),
    );
    expect(await screen.findByText("Task screen T-12")).toBeTruthy();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("clears the moves of one task and then every move", async () => {
    await renderInbox([], null, "clear");
    receive("clear", moved(1, "T-12", "review"));
    receive("clear", moved(2, "T-14", "done"));
    receive("clear", moved(3, "T-14", "review", "done"));
    const inbox = await openInbox();
    await userEvent.click(
      within(inbox).getByRole("button", { name: "Clear the moves of T-14" }),
    );
    expect(within(inbox).getAllByRole("listitem")).toHaveLength(1);
    expect(notificationStore.feed("clear").map((e) => e.task)).toEqual([
      "T-12",
    ]);
    await userEvent.click(
      within(inbox).getByRole("button", { name: "Clear all" }),
    );
    expect(within(inbox).queryAllByRole("listitem")).toHaveLength(0);
    expect(within(inbox).getByText("No card moves")).toBeTruthy();
    expect(
      within(inbox).queryByRole("button", { name: "Clear all" }),
    ).toBeNull();
  });
});
