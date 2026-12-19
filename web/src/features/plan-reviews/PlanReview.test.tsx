// @vitest-environment jsdom
import { QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider, createMemoryHistory } from "@tanstack/react-router";
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { keys } from "@/api/keys";
import type { PlanCandidate, PlanSummary } from "@/api/planCandidates";
import { createQueryClient } from "@/app/queryClient";
import { createAppRouter } from "@/app/router";
import { applyEvent } from "@/live/apply";
import { message, thread } from "@/test/messages";
import { errorReply, shellRoutes, stubFetch } from "@/test/stubFetch";
import { ThemeProvider } from "@/theme/ThemeProvider";

const base = "/api/v1/projects/demo";
const plans = `${base}/main/plans`;
const version = `${plans}/queue/versions/2`;
const discussion = `m-${String(41)}`;
const summary: PlanSummary = {
  name: "queue",
  version: 2,
  latest_version: 2,
  summary: "Keep offline edits on restart",
  author: "main",
  created_at: 1700000000000,
  source_draft: "offline",
  scope: {
    goal: "G-7",
    goal_version: 4,
    milestone: "MS-2",
    expected_plan_revision: 1,
  },
  thread: discussion,
  review_all: true,
  decision: null,
  kind: "plan",
  reason: null,
  criteria: [],
  operations: [],
  route: "human",
  exposure: {
    providers: [],
    payers: [],
    spend_micro_usd: null,
    external_resources: [],
  },
};
const task: PlanCandidate["tasks"][number] = {
  key: "store",
  title: "Persist edits",
  description: "Test a cold restart.",
  kind: "proposal",
  labels: ["main", "storage"],
  needs: ["T-8"],
  parent: "T-9",
  reviewer: null,
  review_reason: null,
  hold: "Wait for a sample export",
  model: "opus",
  area: "main",
  checklist: [
    { checklist: "Durability", text: "Kill the process" },
    { checklist: null, text: "Reopen the app" },
  ],
  main_approves: true,
  feature: true,
};
const candidate: PlanCandidate = {
  summary,
  tasks: [
    task,
    {
      ...task,
      key: "restore",
      title: "Restore edits",
      kind: "no_proposal",
      needs: ["store"],
      parent: null,
      model: null,
      feature: false,
      hold: null,
      main_approves: false,
      review_reason: "Check data handling",
      reviewer: "ava",
      checklist: [],
    },
  ],
  escalations: [],
};
const published: PlanSummary = {
  ...summary,
  decision: {
    action: "approve_and_publish",
    actor: "human:ana",
    at: 1700000001000,
    reason: null,
    tasks: [
      { key: "store", id: "T-52" },
      { key: "restore", id: "T-53" },
    ],
    delegation_digest: null,
  },
};
const approve = "Approve and publish v2";

function scopeRoutes(slug = "demo") {
  return {
    [`GET /api/v1/projects/${slug}/goals/G-7`]: {
      // A newer draft is not the active version.
      body: {
        summary: { goal: "G-7", version: 5, review: { active_version: 4 } },
      },
    },
    [`GET /api/v1/projects/${slug}/milestones/MS-2/plans`]: {
      body: { revision: 1, plans: [summary] },
    },
  };
}

async function enabledApproval() {
  const button = await screen.findByRole("button", { name: approve });
  await waitFor(() => {
    expect(button).toHaveProperty("disabled", false);
  });
  return button;
}

function open(path = "plan-reviews/queue/2") {
  const queryClient = createQueryClient();
  const router = createAppRouter(queryClient);
  router.update({
    history: createMemoryHistory({ initialEntries: [`/p/demo/${path}`] }),
    context: { queryClient },
  });
  render(
    <ThemeProvider>
      <QueryClientProvider client={queryClient}>
        <RouterProvider router={router} />
      </QueryClientProvider>
    </ThemeProvider>,
  );
  return { client: queryClient, router };
}

beforeEach(() => {
  vi.spyOn(window, "scrollTo").mockImplementation(() => undefined);
  Element.prototype.scrollIntoView = () => undefined;
  Element.prototype.scrollTo = () => undefined;
  Element.prototype.hasPointerCapture = () => false;
  Element.prototype.releasePointerCapture = () => {};
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("plan reviews", () => {
  it("counts every pending page, opens the exact plan from Inbox and recovers a lost publication receipt without repeating the click", async () => {
    let committed = false;
    const other = {
      ...summary,
      name: "another",
      thread: null,
      beyond_delegation: true,
    };
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      ...scopeRoutes(),
      [`GET ${plans}`]: ({ search }) => ({
        body:
          search.get("after") === "another"
            ? { plans: committed ? [] : [summary], next: null }
            : { plans: [other], next: "another" },
      }),
      [`GET ${version}`]: () => ({
        body: committed ? { ...candidate, summary: published } : candidate,
      }),
      [`POST ${version}/decision`]: () => {
        committed = true;
        throw new TypeError("Lost response");
      },
    });
    open("plan-reviews");
    await userEvent.click(
      await screen.findByRole("button", { name: /Inbox, 2/ }),
    );
    const inbox = within(screen.getByRole("dialog", { name: "Inbox" }));
    expect(
      inbox.getByRole("link", { name: /Discussion/ }).getAttribute("href"),
    ).toBe(`/p/demo/messages?thread=${discussion}`);
    // Only the version that goes beyond its goal's granted delegation says so.
    expect(
      inbox.getByRole("link", { name: /another v2/ }).textContent,
    ).toContain("Beyond delegation");
    expect(
      inbox.getByRole("link", { name: /queue v2/ }).textContent,
    ).not.toContain("Beyond delegation");
    await userEvent.click(inbox.getByRole("link", { name: /queue v2/ }));
    const button = await enabledApproval();
    expect(screen.getByText("Wait for a sample export")).toBeTruthy();
    expect(screen.getByText(/overrides main self-approval/)).toBeTruthy();
    expect(screen.getByText("@ava")).toBeTruthy();
    expect(screen.getByText("Check data handling")).toBeTruthy();
    expect(screen.getByText("opus")).toBeTruthy();
    expect(screen.getByText(/Feature parent/)).toBeTruthy();
    expect(screen.getAllByText("Durability")).toHaveLength(2);
    expect(screen.getByRole("link", { name: "T-9" }).getAttribute("href")).toBe(
      "/p/demo/t/T-9",
    );
    expect(
      screen.getByRole("link", { name: /G-7 v4/ }).getAttribute("href"),
    ).toBe("/p/demo/goals/G-7?version=4&milestone=MS-2");
    await userEvent.click(button);
    expect(
      (await screen.findByRole("link", { name: "T-52" })).getAttribute("href"),
    ).toBe("/p/demo/t/T-52");
    expect(screen.getByText("@ana")).toBeTruthy();
    expect(screen.queryByRole("button", { name: approve })).toBeNull();
    await screen.findByRole("button", { name: "Inbox, 1 waits for you" });
    const writes = calls.filter((call) => call.method === "POST");
    expect(writes.map((call) => [call.path, call.body])).toEqual([
      [
        `${version}/decision`,
        { action: "approve_and_publish", expected_human: "tanim" },
      ],
    ]);
  });

  it("keeps a stale version read-only, displays changed scope, and never forwards consent to the replacement", async () => {
    let latest = 2;
    const newer = {
      ...summary,
      version: 3,
      latest_version: 3,
      scope: null,
      summary: "Now covers sync",
    };
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      ...scopeRoutes(),
      [`GET ${version}`]: () => ({
        body: { ...candidate, summary: { ...summary, latest_version: latest } },
      }),
      [`GET ${plans}/queue/versions/3`]: {
        body: { ...candidate, summary: newer },
      },
      [`POST ${version}/decision`]: () => {
        latest = 3;
        return errorReply(409, "plan_version_stale");
      },
    });
    open();
    await userEvent.click(await enabledApproval());
    await screen.findByText(/Now covers sync/);
    expect(screen.getByText(summary.summary)).toBeTruthy();
    expect(screen.getByText(/v3 · No milestone/)).toBeTruthy();
    expect(
      screen.queryByRole("button", {
        name: /Approve and publish|Request changes/,
      }),
    ).toBeNull();
    await userEvent.click(
      screen.getByRole("link", { name: /View current version/ }),
    );
    await screen.findByRole("button", { name: "Approve and publish v3" });
    expect(
      calls.filter((call) => call.method === "POST").map((call) => call.path),
    ).toEqual([`${version}/decision`]);
  });

  it("allows changes but not publication after a different plan advances the milestone", async () => {
    let revision = 1;
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      ...scopeRoutes(),
      [`GET ${version}`]: { body: candidate },
      [`GET ${base}/milestones/MS-2/plans`]: () => ({
        body: { revision, plans: [summary] },
      }),
    });
    const { client } = open();
    const button = await enabledApproval();
    fireEvent.change(
      screen.getByRole("textbox", { name: "Reason for requesting changes" }),
      { target: { value: "Account for earlier changes" } },
    );
    revision = 2;
    act(() => {
      applyEvent(client, "demo", {
        kind: "event",
        seq: 11,
        type: "milestone.plan_published",
        actor: "human:ana",
        task: null,
        proposal: null,
        workspace: null,
        revision: null,
        created_at: 1700000001000,
        data: {
          plan: "other",
          version: 1,
          goal: "G-7",
          goal_version: 4,
          milestone: "MS-2",
          revision,
        },
      });
    });
    await screen.findByText(/MS-2 is at revision 2/);
    expect(button).toHaveProperty("disabled", true);
    await userEvent.click(button);
    expect(
      screen.getByRole("button", { name: "Request changes" }),
    ).toHaveProperty("disabled", false);
    expect(calls.filter((call) => call.path.endsWith("/decision"))).toEqual([]);
  });

  it("prevents publishing against a superseded goal even if the milestone revision matches", async () => {
    stubFetch({
      ...shellRoutes(["demo"]),
      ...scopeRoutes(),
      [`GET ${version}`]: { body: candidate },
      [`GET ${base}/goals/G-7`]: {
        body: {
          summary: { goal: "G-7", version: 5, review: { active_version: 5 } },
        },
      },
    });
    open();
    await screen.findByText(/G-7 is active at v5/);
    expect(screen.getByRole("button", { name: approve })).toHaveProperty(
      "disabled",
      true,
    );
    fireEvent.change(
      screen.getByRole("textbox", { name: "Reason for requesting changes" }),
      { target: { value: "Update the scope" } },
    );
    expect(
      screen.getByRole("button", { name: "Request changes" }),
    ).toHaveProperty("disabled", false);
  });

  it("distinguishes a literal hold reason from no hold and local keys from canonical task IDs", async () => {
    const local = ["T-0", "T-01", "T-4294967296"];
    stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${version}`]: {
        body: {
          summary: { ...summary, scope: null },
          tasks: [
            ...local.map((key) => ({
              ...task,
              key,
              hold: null,
              parent: null,
              needs: [],
            })),
            {
              ...task,
              parent: local[0],
              needs: [local[1], local[2], "T-1"],
              hold: "None",
            },
          ],
        },
      },
    });
    open();
    const held = await screen.findByText("On hold");
    expect(held.parentElement?.textContent).toContain("None");
    expect(screen.getAllByText("Not held")).toHaveLength(3);
    for (const key of local) {
      expect(screen.getAllByText(key)).toHaveLength(2);
      expect(screen.queryByRole("link", { name: key })).toBeNull();
    }
    expect(screen.getByRole("link", { name: "T-1" }).getAttribute("href")).toBe(
      "/p/demo/t/T-1",
    );
  });

  it("binds a return reason to the signed-in person and locks both decisions while waiting", async () => {
    // The web target is ES2023; Promise.withResolvers needs ES2024.
    let finish!: () => void;
    const gate = new Promise<void>((resolve) => {
      finish = resolve;
    });
    let current = candidate;
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      ...scopeRoutes(),
      [`GET ${version}`]: () => ({ body: current }),
      [`POST ${version}/decision`]: async () => {
        await gate;
        current = {
          ...candidate,
          summary: {
            ...summary,
            decision: {
              action: "request_changes",
              actor: "human:ana",
              at: 1700000001000,
              reason: "Revise the test",
              tasks: [],
              delegation_digest: null,
            },
          },
        };
        return { body: current };
      },
    });
    const { client } = open();
    const reason = "Reason for requesting changes";
    const input = await screen.findByRole("textbox", { name: reason });
    fireEvent.change(input, { target: { value: "Private draft" } });
    act(() => {
      client.setQueryData(keys.session(), {
        human: "ana",
        authenticated: true,
      });
    });
    await waitFor(() => {
      expect(screen.getByRole("textbox", { name: reason })).toHaveProperty(
        "value",
        "",
      );
    });
    expect(
      screen.getByRole("button", { name: "Request changes" }),
    ).toHaveProperty("disabled", true);
    fireEvent.change(screen.getByRole("textbox", { name: reason }), {
      target: { value: " Revise the test " },
    });
    await userEvent.click(
      screen.getByRole("button", { name: "Request changes" }),
    );
    expect(
      await screen.findByRole("button", { name: "Requesting changes…" }),
    ).toHaveProperty("disabled", true);
    expect(screen.getByRole("button", { name: approve })).toHaveProperty(
      "disabled",
      true,
    );
    finish();
    await screen.findByText("No tasks were published.");
    expect(calls.find((call) => call.method === "POST")?.body).toEqual({
      action: "request_changes",
      reason: "Revise the test",
      expected_human: "ana",
    });
  });

  it("never carries the preview or a return reason to a matching plan name in another project", async () => {
    const ledger = "/api/v1/projects/ledger/main/plans/queue/versions/2";
    const calls = stubFetch({
      ...shellRoutes(["demo", "ledger"]),
      ...scopeRoutes(),
      ...scopeRoutes("ledger"),
      [`GET ${version}`]: { body: candidate },
      [`GET ${ledger}`]: {
        body: {
          ...candidate,
          summary: { ...summary, summary: "Check balances" },
        },
      },
    });
    const { router } = open();
    const reason = "Reason for requesting changes";
    fireEvent.change(await screen.findByRole("textbox", { name: reason }), {
      target: { value: "Only for demo" },
    });
    await act(async () => {
      await router.navigate({ href: "/p/ledger/plan-reviews/queue/2" });
    });
    await screen.findByText("Check balances");
    expect(screen.queryByText(summary.summary)).toBeNull();
    expect(await screen.findByRole("textbox", { name: reason })).toHaveProperty(
      "value",
      "",
    );
    expect(calls.filter((call) => call.method === "POST")).toEqual([]);
  });

  it("keeps terminal consent distinct from an authenticated web decision in plan history", async () => {
    const personal = {
      ...summary,
      decision: {
        action: "terminal_consent",
        actor: "main",
        at: 1700000001000,
        reason: "OK to proceed",
        tasks: [{ key: "store", id: "T-11" }],
        delegation_digest: null,
      },
    };
    stubFetch({
      ...shellRoutes(["demo"]),
      ...scopeRoutes(),
      [`GET ${plans}`]: ({ search }) => ({
        body: {
          plans: search.get("pending_only") === "true" ? [] : [personal],
          next: null,
        },
      }),
      [`GET ${version}`]: {
        body: { summary: personal, tasks: [task], escalations: [] },
      },
    });
    open("plan-reviews");
    await screen.findByText("No plans awaiting approval");
    await userEvent.click(screen.getByRole("button", { name: "All plans" }));
    await userEvent.click(
      await screen.findByRole("link", {
        name: /Published with terminal consent/,
      }),
    );
    await screen.findByText(/not a signed-in human decision/);
    expect(screen.getByRole("link", { name: "T-11" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: approve })).toBeNull();
  });

  it("shows a delegated split with no human approver and the old-to-new mapping", async () => {
    const delegated: PlanSummary = {
      ...summary,
      kind: "amendment",
      reason: "The editor is too large for one worker",
      criteria: ["saved"],
      operations: [{ op: "split", task: "T-4", into: ["store", "restore"] }],
      route: "delegated",
      decision: {
        action: "delegated",
        actor: "main",
        at: 1700000001000,
        reason: "The delegation of G-7 v4 covers an amendment of MS-2 (split).",
        tasks: [
          { key: "store", id: "T-52" },
          { key: "restore", id: "T-53" },
        ],
        delegation_digest: "d".repeat(64),
      },
    };
    stubFetch({
      ...shellRoutes(["demo"]),
      ...scopeRoutes(),
      [`GET ${version}`]: { body: { ...candidate, summary: delegated } },
    });
    open();
    expect(await screen.findByText("Delegated under G-7 v4")).toBeTruthy();
    expect(
      screen.getByText("No person approved this revision", { exact: false }),
    ).toBeTruthy();
    expect(screen.getByText("Split T-4 into store, restore")).toBeTruthy();
    const children = screen.getByRole("list", { name: "Children of T-4" });
    expect(within(children).getByRole("link", { name: "T-52" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: approve })).toBeNull();
  });

  it("lists why a staged amendment waits for a person", async () => {
    const staged: PlanSummary = {
      ...summary,
      kind: "amendment",
      reason: "Add a prerequisite",
      operations: [{ op: "add_prerequisite", task: "T-3", needs: "store" }],
    };
    stubFetch({
      ...shellRoutes(["demo"]),
      ...scopeRoutes(),
      [`GET ${version}`]: {
        body: {
          ...candidate,
          summary: staged,
          escalations: [
            { reason: "model_not_permitted", operation: null, task: "store" },
          ],
        },
      },
    });
    open();
    expect(await screen.findByText("Waits for a person")).toBeTruthy();
    const reasons = screen.getByRole("list", { name: "Escalations" });
    expect(
      within(reasons).getByText(
        "The delegation does not permit this model (store)",
      ),
    ).toBeTruthy();
  });

  it("keeps a chat reply unsent and shows another person's receipt inside the open review after a live decision", async () => {
    let decided = false;
    const chat = thread(discussion, {
      participants: ["human:tanim", "main"],
      messages: [
        message(discussion, { sender: "main", body: "Check this scope" }),
      ],
    });
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      ...scopeRoutes(),
      [`GET ${base}/messages`]: {
        body: { items: [chat], next: null, total_awaiting_human: 0 },
      },
      [`GET ${plans}`]: () => ({
        body: { plans: decided ? [] : [summary], next: null },
      }),
      [`GET ${version}`]: () => ({
        body: { ...candidate, summary: decided ? published : summary },
      }),
    });
    const { client } = open(`messages?thread=${discussion}`);
    const reply = await screen.findByLabelText("Reply");
    fireEvent.change(reply, { target: { value: "yes, please explain" } });
    await userEvent.click(
      await screen.findByRole("button", { name: "Inspect complete plan v2" }),
    );
    const dialog = within(screen.getByRole("dialog", { name: "queue v2" }));
    await dialog.findByRole("button", { name: approve });
    for (const name of [/G-7 v4/, "T-8", "T-9"]) {
      expect(dialog.getByRole("link", { name }).getAttribute("target")).toBe(
        "_blank",
      );
    }
    decided = true;
    act(() => {
      applyEvent(client, "demo", {
        kind: "event",
        seq: 10,
        type: "plan.decided",
        actor: "human:ana",
        task: null,
        proposal: null,
        workspace: null,
        revision: null,
        created_at: 1700000001000,
        data: { plan: "queue", version: 2, action: "approve_and_publish" },
      });
    });
    expect(
      (await dialog.findByRole("link", { name: "T-53" })).getAttribute(
        "target",
      ),
    ).toBe("_blank");
    expect(dialog.queryByRole("button", { name: approve })).toBeNull();
    await userEvent.keyboard("{Escape}");
    expect(screen.getByLabelText("Reply")).toHaveProperty(
      "value",
      "yes, please explain",
    );
    expect(calls.filter((call) => call.path.endsWith("/decision"))).toEqual([]);
  });
});
