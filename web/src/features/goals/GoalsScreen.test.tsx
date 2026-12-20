// @vitest-environment jsdom
import { QueryClientProvider, onlineManager } from "@tanstack/react-query";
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
import { useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { GoalProgress, GoalVersion } from "@/api/goals";
import { keys } from "@/api/keys";
import type { PlanSummary } from "@/api/planCandidates";
import { createQueryClient } from "@/app/queryClient";
import { createAppRouter } from "@/app/router";
import { applyEvent } from "@/live/apply";
import { MentionTextarea } from "@/mentions/MentionTextarea";
import { errorReply, shellRoutes, stubFetch } from "@/test/stubFetch";
import { ThemeProvider } from "@/theme/ThemeProvider";

const base = "/api/v1/projects/demo";
const first: GoalVersion = {
  summary: {
    goal: "G-7",
    version: 1,
    outcome: "Save offline",
    owner: "human:tanim",
    created_by: "human:tanim",
    created_at: 1700000000000,
    review: {
      active_version: null,
      submitted_by: null,
      submitted_at: null,
      decision: null,
      decided_by: null,
      decided_at: null,
      reason: null,
    },
  },
  draft: {
    outcome: "Save offline",
    rationale: "Poor connections",
    constraints: ["Use local storage\nKeep data private"],
    exclusions: ["Remote queue"],
    criteria: [
      {
        key: "restart",
        required: false,
        proof: "flow",
        expect: "Persists after restart",
        target: "Phone",
      },
    ],
    milestones: [
      {
        key: "store",
        outcome: "Store edits",
        criteria: ["restart"],
        needs: [],
      },
      {
        key: "sync",
        outcome: "Resume on reconnect",
        criteria: [],
        needs: ["store"],
      },
    ],
  },
  milestone_ids: { store: "MS-2", sync: "MS-3" },
  planning: "plan_by_plan",
  delegation: null,
};
const second: GoalVersion = {
  summary: {
    ...first.summary,
    version: 2,
    outcome: "Save online",
    created_by: "main",
  },
  draft: { ...first.draft, outcome: "Save online", milestones: [] },
  milestone_ids: {},
  planning: "plan_by_plan",
  delegation: null,
};

const ready: GoalVersion = {
  ...first,
  draft: {
    ...first.draft,
    criteria: first.draft.criteria.map((row) => ({ ...row, required: true })),
  },
};
const submitted: GoalVersion = {
  ...ready,
  summary: {
    ...ready.summary,
    review: {
      ...ready.summary.review,
      submitted_at: 1700000001000,
      submitted_by: "human:tanim",
    },
  },
};
const approved: GoalVersion = {
  ...submitted,
  summary: {
    ...submitted.summary,
    review: {
      ...submitted.summary.review,
      active_version: 1,
      decision: "approve",
      decided_by: "human:ana",
      decided_at: 1700000002000,
    },
  },
};
const replacement: GoalVersion = {
  ...ready,
  summary: {
    ...second.summary,
    version: 3,
    review: {
      ...submitted.summary.review,
      active_version: 1,
      submitted_by: "main",
      submitted_at: 1700000003000,
    },
  },
  draft: {
    ...ready.draft,
    outcome: second.draft.outcome,
    rationale: "Fast connections",
    exclusions: [],
    constraints: ["Use a private server"],
    criteria: ready.draft.criteria.map((row) => ({
      ...row,
      proof: "human",
      target: "Tablet",
    })),
    milestones: ready.draft.milestones.map((row) => ({ ...row, needs: [] })),
  },
};

const progress: GoalProgress = {
  goal: "G-7",
  version: 1,
  active: true,
  head: "r14",
  achieved_revision: null,
  achieved_at: null,
  health: "needs_verification",
  required: 1,
  verified: 0,
  next: "Verify restart on the phone.",
  delegation: null,
  obligations: [],
  lifecycle: {
    state: "verifying",
    since: null,
    next_actor: "main",
    control: {
      goal: "G-7",
      control: "runs",
      action: null,
      by: null,
      reason: null,
      at: null,
      version: null,
    },
  },
  criteria: [
    {
      key: "restart",
      required: true,
      ready: true,
      proof: "flow",
      state: "missing",
      scope: "work-1-before-proof",
      history: [],
    },
  ],
  milestones: [
    {
      id: "MS-2",
      key: "store",
      state: "verifying",
      tasks: ["T-24"],
      work: { todo: 0, in_progress: 0, review: 0, done: 1, blocked: 0 },
      missing: ["restart"],
    },
    {
      id: "MS-3",
      key: "sync",
      state: "blocked",
      tasks: [],
      work: { todo: 0, in_progress: 0, review: 0, done: 0, blocked: 0 },
      missing: [],
    },
  ],
};

function open(path: string) {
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
  return queryClient;
}

beforeEach(() => {
  vi.spyOn(window, "scrollTo").mockImplementation(() => undefined);
  Element.prototype.scrollIntoView = () => undefined;
  Element.prototype.scrollTo = () => undefined;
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

async function click(name: string) {
  await userEvent.click(await screen.findByRole("button", { name }));
}

async function tab(name: string) {
  await userEvent.click(await screen.findByRole("tab", { name }));
}

function fill(label: string, value: string, position = 0) {
  const control = screen.getAllByRole("textbox", { name: label })[position];
  if (!control) throw new Error(`Missing ${label}`);
  fireEvent.change(control, { target: { value } });
}

describe("goal list tabs", () => {
  it("opens on Active, asks the daemon for each tab's goals and keeps the tab in the address", async () => {
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${base}/goals`]: ({ search }) => ({
        body:
          search.get("filter") === "awaiting"
            ? { goals: [], next: null }
            : {
                goals: [{ ...first.summary, outcome: "Listed goal" }],
                next: null,
              },
      }),
    });
    open("goals");
    await screen.findByText("Listed goal");
    expect(
      screen.getByRole("tab", { name: "Active" }).getAttribute("aria-selected"),
    ).toBe("true");
    await tab("Awaiting decision");
    await screen.findByText("No goals wait for a decision");
    expect(screen.queryByText("No goals yet")).toBeNull();
    expect(
      calls
        .filter((call) => call.path === `${base}/goals`)
        .map((call) => call.search.get("filter")),
    ).toEqual(["active", "awaiting"]);
    cleanup();
    open("goals?filter=awaiting");
    await screen.findByText("No goals wait for a decision");
    expect(
      screen
        .getByRole("tab", { name: "Awaiting decision" })
        .getAttribute("aria-selected"),
    ).toBe("true");
  });
});

describe("goal drafts", () => {
  it("creates a linked draft, retrying a lost response with the same key and no task writes", async () => {
    let saved = false;
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${base}/goals`]: { body: { goals: [], next: null } },
      [`POST ${base}/goals`]: () => {
        if (saved) return { body: first };
        saved = true;
        throw new TypeError("Connection lost");
      },
      [`GET ${base}/goals/G-7`]: { body: first },
    });
    open("goals?filter=all");
    await screen.findByText("No goals yet");
    await click("New goal");
    fill("Outcome", first.draft.outcome);
    fill("Rationale", first.draft.rationale);
    await click("Add constraint");
    fill("Constraint 1", first.draft.constraints.join(""));
    await click("Add exclusion");
    fill("Exclusion 1", "Remote queue");
    await click("Add criterion");
    fill("Criterion key", "restart");
    fill("Expected result", "Persists after restart");
    fill("Target", "Phone");
    await userEvent.selectOptions(
      screen.getByRole("combobox", { name: "Proof" }),
      "flow",
    );
    await userEvent.click(screen.getByRole("checkbox", { name: "Required" }));
    await click("Add milestone");
    fill("Milestone key", "store");
    fill("Milestone outcome", "Store edits");
    await userEvent.click(screen.getByRole("checkbox", { name: "restart" }));
    await click("Add milestone");
    fill("Milestone key", "sync", 1);
    fill("Milestone outcome", "Resume on reconnect", 1);
    await userEvent.click(screen.getByRole("checkbox", { name: "store" }));
    const online = onlineManager.isOnline();
    try {
      onlineManager.setOnline(false);
      await click("Save draft");
      await screen.findByText("Save not confirmed");
      expect(screen.getByRole("button", { name: "Cancel" })).toHaveProperty(
        "disabled",
        false,
      );
    } finally {
      onlineManager.setOnline(online);
    }
    await click("Retry save");
    await screen.findByRole("heading", { name: "Save offline" });
    const writes = calls.filter((call) => call.method !== "GET");
    expect(writes.map((call) => call.path)).toEqual([
      `${base}/goals`,
      `${base}/goals`,
    ]);
    expect(writes[0]?.body).toHaveProperty(
      "request_key",
      expect.stringMatching(/\S/),
    );
    expect(writes[0]?.body).toMatchObject({
      expected_goal_version: 0,
      expected_human: "tanim",
      draft: first.draft,
    });
    expect(writes[1]?.body).toEqual(writes[0]?.body);
    expect(screen.getByText("Optional")).toBeTruthy();
  });

  it.each(["session", "cookie"])(
    "never retries another human’s draft after a %s change",
    async (source) => {
      let human = "tanim";
      const calls = stubFetch({
        ...shellRoutes(["demo"]),
        "GET /api/v1/session": () => ({ body: { authenticated: true, human } }),
        [`GET ${base}/goals`]: { body: { goals: [], next: null } },
        [`POST ${base}/goals`]: () => {
          if (human === "tanim") throw new TypeError("Connection lost");
          return errorReply(401, "auth_required");
        },
      });
      const client = open("goals");
      await click("New goal");
      fill("Outcome", "Private edits");
      await click("Save draft");
      await screen.findByText("Save not confirmed");
      human = "sasha";
      if (source === "session") {
        act(() => {
          client.setQueryData(keys.session(), { human, authenticated: true });
        });
      } else {
        await click("Retry save");
      }
      await waitFor(() => {
        expect(screen.queryByRole("dialog")).toBeNull();
      });
      const writes = calls.filter((call) => call.method === "POST");
      expect(writes).toHaveLength(source === "session" ? 1 : 2);
      expect(writes[0]?.body).toMatchObject({ expected_human: "tanim" });
      if (source === "cookie") expect(writes[1]?.body).toEqual(writes[0]?.body);
      await click("New goal");
      expect(screen.getByRole("textbox", { name: "Outcome" })).toHaveProperty(
        "value",
        "",
      );
    },
  );

  it("prefers the refreshed goal summary to an inactive detail in mention suggestions", async () => {
    const client = createQueryClient();
    client.setQueryData(keys.goal("demo", "G-7"), first);
    stubFetch({
      [`GET ${base}/goals`]: { body: { goals: [second.summary], next: null } },
    });
    function Composer() {
      const [value, setValue] = useState("");
      return (
        <MentionTextarea slug="demo" value={value} onValueChange={setValue} />
      );
    }
    render(
      <QueryClientProvider client={client}>
        <Composer />
      </QueryClientProvider>,
    );
    await userEvent.type(screen.getByRole("combobox"), "#G-7");
    expect(
      await screen.findByRole("option", { name: /#G-7.*Save online/ }),
    ).toBeTruthy();
    expect(screen.queryByText("Save offline")).toBeNull();
  });

  it("shows the saved revision without rewriting v1 or losing multiline and empty boundaries", async () => {
    const constraints = [...first.draft.constraints, ""];
    const exclusions = ["", ...first.draft.exclusions];
    const original = {
      ...first,
      draft: { ...first.draft, constraints, exclusions },
    };
    let current = original;
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${base}/goals/G-7`]: ({ search }) => ({
        body: search.has("version") ? original : current,
      }),
      [`GET ${base}/milestones/MS-2/plans`]: {
        body: { revision: 0, plans: [] },
      },
      [`GET ${base}/milestones/MS-3/plans`]: {
        body: { revision: 0, plans: [] },
      },
      [`POST ${base}/goals/G-7/versions`]: () => {
        current = {
          ...second,
          draft: { ...second.draft, constraints, exclusions },
        };
        return { body: current };
      },
    });
    open("goals/G-7");
    await click("Revise goal");
    fill("Outcome", "Save online");
    await click("Remove milestone 2");
    await click("Remove milestone 1");
    await click("Save draft");
    await screen.findByRole("heading", { name: "Save online" });
    const writes = calls.filter((call) => call.method !== "GET");
    expect(writes).toMatchObject([
      {
        path: `${base}/goals/G-7/versions`,
        body: {
          expected_goal_version: 1,
          expected_human: "tanim",
          draft: { ...second.draft, constraints, exclusions },
        },
      },
    ]);
    await tab("History");
    await userEvent.click(screen.getByRole("link", { name: "v1" }));
    await screen.findByRole("heading", { name: "Save offline" });
    expect(screen.queryByRole("button", { name: "Revise goal" })).toBeNull();
    await tab("Milestones and plans");
    await userEvent.click(screen.getByRole("link", { name: "MS-3" }));
    await screen.findByRole("heading", { name: "Resume on reconnect" });
    const dependency = screen.getByRole("link", { name: /MS-2 store/ });
    expect(dependency.getAttribute("href")).toBe(
      "/p/demo/goals/G-7?version=1&milestone=MS-2",
    );
    await userEvent.click(dependency);
    await screen.findByRole("heading", { name: "Store edits" });
    expect(screen.getByText("Persists after restart")).toBeTruthy();
  });

  it.each(["event", "refusal"])(
    "keeps edits on a stale base reported by %s",
    async (source) => {
      let current = first;
      const calls = stubFetch({
        ...shellRoutes(["demo"]),
        [`GET ${base}/goals/G-7`]: () => ({ body: current }),
        [`POST ${base}/goals/G-7/versions`]: errorReply(
          409,
          "goal_version_stale",
        ),
      });
      const client = open("goals/G-7");
      await click("Revise goal");
      fill("Outcome", "My unsent outcome");
      current = second;
      if (source === "event") {
        act(() => {
          applyEvent(client, "demo", {
            kind: "event",
            type: "goal.drafted",
            seq: 2,
            actor: "main",
            task: null,
            proposal: null,
            workspace: null,
            revision: null,
            created_at: 1700000000010,
            data: { goal: "G-7", version: 2 },
          });
        });
      } else {
        await click("Save draft");
      }
      const dialog = within(screen.getByRole("dialog"));
      const review = await dialog.findByRole("link", { name: /Review v2/ });
      expect(review.getAttribute("href")).toBe("/p/demo/goals/G-7?version=2");
      expect(dialog.getByDisplayValue("My unsent outcome")).toBeTruthy();
      expect(dialog.queryByRole("button", { name: "Save draft" })).toBeNull();
      const writes = calls.filter((call) => call.method !== "GET");
      if (source === "event") expect(writes).toEqual([]);
      else
        expect(writes).toMatchObject([
          {
            body: {
              expected_goal_version: 1,
              draft: { outcome: "My unsent outcome" },
            },
          },
        ]);
    },
  );

  it("opens a retired milestone at the version that still contained it", async () => {
    stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${base}/milestones/MS-3`]: { body: first },
      [`GET ${base}/milestones/MS-3/plans`]: {
        body: { revision: 0, plans: [] },
      },
      [`GET ${base}/goals/G-7`]: { body: second },
    });
    open("milestones/MS-3");
    await screen.findByRole("heading", { name: "Resume on reconnect" });
    expect(
      screen.getByRole("link", { name: "Back to G-7 v1" }).getAttribute("href"),
    ).toBe("/p/demo/goals/G-7?version=1&tab=milestones");
    expect(screen.queryByText("Save online")).toBeNull();
  });

  it("loads the next page without dropping earlier goals or duplicating the cursor", async () => {
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${base}/goals`]: ({ search }) => ({
        body: search.has("after")
          ? { goals: [{ ...second.summary, goal: "G-8" }], next: null }
          : { goals: [first.summary], next: "G-7" },
      }),
    });
    open("goals");
    await click("More goals");
    await screen.findByRole("link", { name: /Save online/ });
    expect(
      screen.getByRole("link", { name: /Save offline/ }).getAttribute("href"),
    ).toBe("/p/demo/goals/G-7");
    expect(
      calls
        // The Inbox reads every page for the approvals that wait, 100 at a time.
        .filter(
          (call) => call.path === `${base}/goals` && !call.search.has("limit"),
        )
        .map((call) => call.search.get("after")),
    ).toEqual([null, "G-7"]);
    expect(screen.queryByRole("button", { name: "More goals" })).toBeNull();
  });

  it.each(["version=0", "version=-1", "version=bad", "milestone=MS-0"])(
    "rejects malformed links (%s) before reading a draft",
    async (query) => {
      const calls = stubFetch(shellRoutes(["demo"]));
      open(`goals/G-7?${query}`);
      await screen.findByText("Goal G-7 not found");
      expect(calls.some((call) => call.path === `${base}/goals/G-7`)).toBe(
        false,
      );
    },
  );

  it("does not fall back to the latest draft for an unknown numbered version", async () => {
    stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${base}/goals/G-7`]: ({ search }) =>
        search.get("version") === "4"
          ? errorReply(404, "not_found")
          : { body: second },
    });
    open("goals/G-7?version=4");
    await screen.findByText("Goal G-7 v4 not found");
    expect(screen.queryByText("Save online")).toBeNull();
  });
});

describe("goal review", () => {
  const subject = `${base}/goals/G-7`;
  const version = `${subject}/versions/1`;

  it("reads a numbered decision even when it arrived before the draft receipt", async () => {
    const draft: GoalVersion = {
      ...ready,
      summary: { ...ready.summary, version: 2, outcome: "Keep private edits" },
      draft: { ...ready.draft, outcome: "Keep private edits" },
    };
    let current = ready;
    stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${subject}`]: () => ({ body: current }),
      [`GET ${subject}/progress`]: { body: { ...progress, version: 2 } },
      [`POST ${subject}/versions`]: () => {
        current = {
          ...draft,
          summary: {
            ...draft.summary,
            review: { ...approved.summary.review, active_version: 2 },
          },
        };
        applyEvent(client, "demo", {
          kind: "event",
          type: "goal.decided",
          seq: 4,
          actor: "human:ana",
          task: null,
          proposal: null,
          workspace: null,
          revision: null,
          created_at: 1700000002000,
          data: { goal: "G-7", version: 2, action: "approve" },
        });
        return { body: draft };
      },
    });
    const client = open("goals/G-7");
    await click("Revise goal");
    fill("Outcome", draft.draft.outcome);
    await click("Save draft");
    await screen.findByText(/Active v2/);
    await tab("History");
    await userEvent.click(await screen.findByRole("link", { name: "v2" }));
    await screen.findByRole("link", { name: "Latest version" });
    expect(
      within(await screen.findByText(/Approved by/)).getByText("@ana"),
    ).toBeTruthy();
    expect(
      screen.queryByRole("button", { name: "Submit v2 for approval" }),
    ).toBeNull();
  });

  it("explains incomplete drafts without offering a submit or decision", async () => {
    stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${subject}`]: { body: first },
    });
    open("goals/G-7");
    await screen.findByText(
      /add at least one required criterion and one milestone/,
    );
    expect(
      screen.queryByRole("button", { name: /Submit v|Approve goal/ }),
    ).toBeNull();
    expect(screen.getByRole("button", { name: "Revise goal" })).toBeTruthy();
  });

  it("submits and approves the exact version, recovering each lost reply without creating tasks or changing the recorded actor", async () => {
    let current = ready;
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${subject}`]: () => ({ body: current }),
      [`GET ${subject}/progress`]: { body: progress },
      [`POST ${version}/submit`]: () => {
        if (current === submitted) return { body: submitted };
        current = submitted;
        throw new TypeError("Connection lost");
      },
      [`POST ${version}/decision`]: () => {
        if (current === approved) return { body: approved };
        current = approved;
        throw new TypeError("Connection lost");
      },
    });
    open("goals/G-7?version=1");
    await click("Submit v1 for approval");
    await click("Submit for approval · v1");
    await click("Retry with same request");
    await screen.findByText(/Awaiting approval · v1/);
    await click("Approve goal v1");
    await click("Approve goal · v1");
    await click("Retry with same request");
    await screen.findByText(/Active v1/);
    expect(
      within(await screen.findByText(/Approved by/)).getByText("@ana"),
    ).toBeTruthy();
    expect(
      screen.queryByRole("button", {
        name: /Approve goal|Return v1|Submit v1/,
      }),
    ).toBeNull();
    const writes = calls.filter((call) => call.method !== "GET");
    expect(writes.map((request) => request.path)).toEqual([
      `${version}/submit`,
      `${version}/submit`,
      `${version}/decision`,
      `${version}/decision`,
    ]);
    for (const index of [0, 2]) {
      expect(writes[index]?.body).toHaveProperty(
        "request_key",
        expect.stringMatching(/\S/),
      );
    }
    expect(writes[0]?.body).toMatchObject({ expected_human: "tanim" });
    expect(writes[0]?.body).not.toHaveProperty("action");
    expect(writes[1]?.body).toEqual(writes[0]?.body);
    expect(writes[2]?.body).toMatchObject({
      expected_human: "tanim",
      action: "approve",
    });
    expect(writes[3]?.body).toEqual(writes[2]?.body);
  });

  it("compares against the active version first, allows another base and keeps the original approval after return", async () => {
    let current = replacement;
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${base}/goals`]: { body: { goals: [current.summary], next: null } },
      [`GET ${subject}/progress`]: { body: progress },
      [`GET ${subject}`]: ({ search }) => ({
        body:
          search.get("version") === "1"
            ? approved
            : search.get("version") === "2"
              ? second
              : current,
      }),
      [`POST ${subject}/versions/3/decision`]: () => {
        current = {
          ...current,
          summary: {
            ...current.summary,
            review: {
              ...current.summary.review,
              decision: "return",
              reason: "Keep storage local",
              decided_by: "human:tanim",
              decided_at: 1700000004000,
            },
          },
        };
        return { body: current };
      },
    });
    open("goals");
    const goal = await screen.findByRole("link", { name: /Save online/ });
    expect(within(goal).getByText("Awaiting approval · v3")).toBeTruthy();
    expect(within(goal).getByText("Active v1")).toBeTruthy();
    expect(
      screen.getByRole("link", { name: "Plan reviews" }).getAttribute("href"),
    ).toBe("/p/demo/plan-reviews");
    await userEvent.click(goal);
    const diff = within(
      await screen.findByRole("region", { name: "Version comparison" }),
    );
    await diff.findByText("Criterion restart · Proof");
    expect(diff.getByText("Changes from v1 to v3")).toBeTruthy();
    const text = diff.getByRole("heading", {
      name: "Milestone sync · Prerequisites",
    }).parentElement?.textContent;
    expect(text).toContain("v1 − store");
    expect(text).toContain("v3 + (empty)");
    expect(diff.getByText("Remote queue")).toBeTruthy();
    expect(diff.getByText("Use a private server")).toBeTruthy();
    expect(diff.getByText("Tablet")).toBeTruthy();
    fireEvent.change(
      diff.getByRole("spinbutton", { name: "Compare with version" }),
      { target: { value: "2" } },
    );
    await click("Compare");
    await diff.findByText("Criterion restart · Requirement");
    expect(diff.queryByText("Outcome")).toBeNull();
    await click("Return v3 for changes");
    const confirm = screen.getByRole("button", {
      name: "Return for changes · v3",
    });
    fill("Reason for return", "   ");
    expect(confirm).toHaveProperty("disabled", true);
    fill("Reason for return", "  Keep storage local  ");
    await userEvent.click(confirm);
    await screen.findByText(/Returned v3/);
    expect(screen.getByText("Keep storage local")).toBeTruthy();
    expect(calls.filter((call) => call.method !== "GET")).toMatchObject([
      {
        path: `${subject}/versions/3/decision`,
        body: {
          action: "return",
          reason: "Keep storage local",
          expected_human: "tanim",
        },
      },
    ]);
    await userEvent.click(screen.getByRole("link", { name: "Active v1" }));
    await screen.findByRole("heading", { name: "Save offline" });
    expect(
      within(screen.getByText(/Approved by/)).getByText("@ana"),
    ).toBeTruthy();
    expect(
      screen.queryByRole("button", { name: /Approve goal|Return v1/ }),
    ).toBeNull();
  });

  it.each(["event", "refusal"])(
    "does not apply an open decision to a replacement after a stale %s",
    async (source) => {
      let current = submitted;
      const calls = stubFetch({
        ...shellRoutes(["demo"]),
        [`GET ${subject}`]: ({ search }) => ({
          body: search.has("version") ? submitted : current,
        }),
        [`POST ${version}/decision`]: errorReply(409, "goal_version_stale"),
      });
      const client = open("goals/G-7?version=1");
      await click("Return v1 for changes");
      fill("Reason for return", "Check the data policy");
      current = second;
      if (source === "event") {
        act(() => {
          applyEvent(client, "demo", {
            kind: "event",
            type: "goal.drafted",
            seq: 2,
            actor: "main",
            task: null,
            proposal: null,
            workspace: null,
            revision: null,
            created_at: 1700000000020,
            data: { goal: "G-7", version: 2 },
          });
        });
      } else {
        await click("Return for changes · v1");
      }
      await screen.findByText(/no longer waiting for this action/);
      expect(screen.getByDisplayValue("Check the data policy")).toBeTruthy();
      expect(
        screen.queryByRole("button", { name: "Return for changes · v1" }),
      ).toBeNull();
      await click("Dismiss");
      await screen.findByText(/This is a past version/);
      expect(
        screen.queryByRole("button", { name: /Approve goal|Return v1/ }),
      ).toBeNull();
      expect(calls.filter((call) => call.method !== "GET")).toHaveLength(
        source === "event" ? 0 : 1,
      );
    },
  );

  it.each(["numbered", "latest"])(
    "preserves a return reason and lets the reviewer retry a failed %s refresh inside the dialog",
    async (source) => {
      let fail = false;
      let current = submitted;
      const calls = stubFetch({
        ...shellRoutes(["demo"]),
        [`GET ${subject}`]: () =>
          fail ? errorReply(503, "daemon_unavailable") : { body: current },
        [`POST ${version}/decision`]: () => {
          current = {
            ...submitted,
            summary: {
              ...submitted.summary,
              review: {
                ...submitted.summary.review,
                decision: "return",
                decided_by: "human:tanim",
                decided_at: 1700000002000,
                reason: "Keep storage local",
              },
            },
          };
          return { body: current };
        },
      });
      const client = open("goals/G-7?version=1");
      await click("Return v1 for changes");
      fill("Reason for return", "Keep storage local");
      const dialog = within(screen.getByRole("dialog"));
      const confirm = dialog.getByRole("button", {
        name: "Return for changes · v1",
      });
      fail = true;
      await act(async () => {
        await client.invalidateQueries({
          queryKey:
            source === "numbered"
              ? keys.goalVersion("demo", "G-7", 1)
              : keys.goal("demo", "G-7"),
        });
      });
      const retry = await dialog.findByRole("button", { name: "Retry" });
      expect(confirm).toHaveProperty("disabled", true);
      expect(dialog.getByDisplayValue("Keep storage local")).toHaveProperty(
        "disabled",
        false,
      );
      expect(calls.some((call) => call.method === "POST")).toBe(false);
      fail = false;
      await userEvent.click(retry);
      await waitFor(() => {
        expect(confirm).toHaveProperty("disabled", false);
      });
      await userEvent.click(confirm);
      await screen.findByText(/Returned v1/);
      expect(calls.filter((call) => call.method === "POST")).toMatchObject([
        {
          path: `${version}/decision`,
          body: { action: "return", reason: "Keep storage local" },
        },
      ]);
    },
  );

  it("drops an unconfirmed decision when the signed-in person changes", async () => {
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${subject}`]: { body: submitted },
      [`POST ${version}/decision`]: () => {
        throw new TypeError("Lost");
      },
    });
    const client = open("goals/G-7");
    await click("Approve goal v1");
    fill("Reason (optional)", "Personal note");
    await click("Approve goal · v1");
    await screen.findByText("Action not confirmed");
    act(() => {
      client.setQueryData(keys.session(), {
        human: "sasha",
        authenticated: true,
      });
    });
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull();
    });
    await click("Approve goal v1");
    expect(
      screen.getByRole("textbox", { name: "Reason (optional)" }),
    ).toHaveProperty("value", "");
    expect(calls.filter((call) => call.method !== "GET")).toMatchObject([
      {
        body: { expected_human: "tanim", reason: "Personal note" },
      },
    ]);
  });

  it("refreshes the decision on an open numbered version and links to the milestone's exact plan review", async () => {
    let current = submitted;
    const plan: PlanSummary = {
      name: "store",
      version: 2,
      latest_version: 2,
      summary: "Persist after restart",
      author: "main",
      created_at: 1700000005000,
      source_draft: null,
      thread: null,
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
      scope: {
        goal: "G-7",
        goal_version: 1,
        milestone: "MS-2",
        expected_plan_revision: 1,
      },
    };
    stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${subject}`]: () => ({ body: current }),
      [`GET ${subject}/progress`]: { body: progress },
      [`GET ${base}/milestones/MS-2/plans`]: {
        body: { revision: 1, plans: [plan] },
      },
    });
    const client = open("goals/G-7?version=1");
    await screen.findByRole("button", { name: "Approve goal v1" });
    current = approved;
    act(() => {
      applyEvent(client, "demo", {
        kind: "event",
        type: "goal.decided",
        seq: 3,
        actor: "human:ana",
        task: null,
        proposal: null,
        workspace: null,
        revision: null,
        created_at: 1700000002000,
        data: { goal: "G-7", version: 1, action: "approve" },
      });
    });
    await screen.findByText(/Approved by/);
    expect(screen.queryByRole("button", { name: /Approve goal/ })).toBeNull();
    await tab("Milestones and plans");
    await userEvent.click(screen.getByRole("link", { name: "MS-2" }));
    const history = within(
      await screen.findByRole("region", { name: "Plans for MS-2" }),
    );
    await history.findByRole("heading", {
      name: /Milestone plans .*revision 1$/,
    });
    expect(
      history.getByRole("link", { name: /store v2/ }).getAttribute("href"),
    ).toBe("/p/demo/plan-reviews/store/2");
  });
});

describe("goal delegation", () => {
  const subject = `${base}/goals/G-7`;
  const version = `${subject}/versions/1`;
  const digest = "a".repeat(64);
  const terms = {
    operations: ["publish", "split"] as ("publish" | "split")[],
    areas: ["web"],
    kinds: ["proposal"] as "proposal"[],
    models: [],
    human_review_areas: [],
    allow_main_approves: false,
    limits: { max_tasks_per_revision: 5, max_revisions: 2, max_retries: 1 },
  };
  const state = {
    standing: "proposed" as const,
    digest,
    expires_at: null,
    granted_by: null,
    granted_at: null,
    revoked_by: null,
    revoked_at: null,
    revoke_reason: null,
  };
  const bounded: GoalVersion = {
    ...submitted,
    draft: { ...submitted.draft, delegation: terms },
    planning: "bounded",
    delegation: state,
  };
  const granted: GoalVersion = {
    ...approved,
    draft: bounded.draft,
    planning: "bounded",
    delegation: {
      ...state,
      standing: "granted",
      granted_by: "human:tanim",
      granted_at: 1700000002000,
    },
  };

  it("grants only the terms on screen, waits for the reply and withdraws with a reason", async () => {
    let finish: (() => void) | undefined;
    const pending = new Promise<void>((resolve) => {
      finish = resolve;
    });
    let current = bounded;
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${subject}`]: () => ({ body: current }),
      [`GET ${subject}/progress`]: { body: progress },
      [`POST ${version}/decision`]: async () => {
        await pending;
        current = granted;
        return { body: granted };
      },
      [`POST ${version}/delegation`]: () => {
        current = {
          ...granted,
          delegation: {
            ...state,
            granted_by: "human:tanim",
            granted_at: 1700000002000,
            standing: "revoked",
            revoked_by: "human:tanim",
            revoked_at: 1700000003000,
            revoke_reason: "Review each plan",
          },
        };
        return { body: current };
      },
    });
    open("goals/G-7?version=1");
    expect(
      await screen.findByRole("button", { name: "Approve goal, plan by plan" }),
    ).toBeTruthy();
    expect(
      screen.queryByRole("button", { name: "Approve goal v1" }),
    ).toBeNull();
    await click("Approve goal and delegation");
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText(digest)).toBeTruthy();
    const pairs = within(dialog).getByText(digest).closest("dl")?.children;
    expect(
      Array.from(pairs ?? []).map((pair) => [
        pair.tagName,
        pair.querySelector("dt")?.textContent,
      ]),
    ).toContainEqual(["DIV", "Digest"]);
    expect(
      Array.from(pairs ?? []).every((pair) => pair.tagName === "DIV"),
    ).toBe(true);
    expect(within(dialog).getAllByRole("term")).toHaveLength(
      within(dialog).getAllByRole("definition").length,
    );
    expect(within(dialog).getByText("web")).toBeTruthy();
    await userEvent.click(
      within(dialog).getByRole("button", {
        name: "Approve goal and delegation · v1",
      }),
    );
    expect(
      await within(dialog).findByRole("button", { name: /Saving/ }),
    ).toBeTruthy();
    expect(
      screen.queryByRole("button", { name: "Withdraw delegation" }),
    ).toBeNull();
    finish?.();
    await tab("Delegation");
    await click("Withdraw delegation");
    const withdraw = await screen.findByRole("dialog");
    const confirm = within(withdraw).getByRole("button", {
      name: "Withdraw delegation · v1",
    });
    expect(confirm.hasAttribute("disabled")).toBe(true);
    fill("Reason for withdrawal", "Review each plan");
    await userEvent.click(confirm);
    await waitFor(() => {
      expect(
        screen.queryByRole("button", { name: "Withdraw delegation" }),
      ).toBeNull();
    });
    const writes = calls.filter((call) => call.method !== "GET");
    expect(writes.map((call) => call.path)).toEqual([
      `${version}/decision`,
      `${version}/delegation`,
    ]);
    expect(writes[0]?.body).toMatchObject({
      action: "approve_with_delegation",
      delegation_digest: digest,
      expected_human: "tanim",
    });
    expect(writes[1]?.body).toEqual({
      action: "revoke",
      reason: "Review each plan",
      expected_human: "tanim",
    });
  });

  it("shows the standing of the terms and what main used of them beside the progress", async () => {
    stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${subject}`]: { body: granted },
      [`GET ${subject}/progress`]: {
        body: {
          ...progress,
          delegation: {
            state: granted.delegation,
            terms,
            usage: {
              revisions: 1,
              retries: [{ criterion: "restart", feature: null, count: 1 }],
            },
          },
        },
      },
    });
    open("goals/G-7?version=1&tab=delegation");
    const usage = within(
      await screen.findByRole("list", { name: "Delegation usage" }),
    );
    expect(
      usage.getByText("Revisions published under the delegation: 1 of 2"),
    ).toBeTruthy();
    expect(usage.getByText("Retries of restart: 1 of 1")).toBeTruthy();
    expect(screen.getByText(/Delegation granted/)).toBeTruthy();
    expect(screen.queryByText(/Plan by plan$/)).toBeNull();
  });

  it("grants the terms of a version approved plan by plan, showing the digest and waiting for the reply", async () => {
    let finish: (() => void) | undefined;
    const pending = new Promise<void>((resolve) => {
      finish = resolve;
    });
    let current: GoalVersion = { ...granted, delegation: { ...state } };
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${subject}`]: () => ({ body: current }),
      [`GET ${subject}/progress`]: { body: progress },
      [`POST ${version}/delegation`]: async () => {
        await pending;
        current = granted;
        return { body: granted };
      },
    });
    open("goals/G-7?version=1&tab=delegation");
    await click("Grant delegation");
    expect(
      screen.queryByRole("button", { name: "Withdraw delegation" }),
    ).toBeNull();
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText(digest)).toBeTruthy();
    expect(within(dialog).getByText("web")).toBeTruthy();
    expect(within(dialog).queryByRole("textbox")).toBeNull();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Grant delegation · v1" }),
    );
    expect(
      await within(dialog).findByRole("button", { name: /Saving/ }),
    ).toBeTruthy();
    expect(screen.getByText(/Proposed, not granted/)).toBeTruthy();
    expect(
      screen.queryByRole("button", { name: "Withdraw delegation" }),
    ).toBeNull();
    finish?.();
    expect(
      await screen.findByRole("button", { name: "Withdraw delegation" }),
    ).toBeTruthy();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(
      screen.queryByRole("button", { name: "Grant delegation" }),
    ).toBeNull();
    const writes = calls.filter((call) => call.method !== "GET");
    expect(writes).toHaveLength(1);
    expect(writes[0]?.path).toBe(`${version}/delegation`);
    expect(writes[0]?.body).toEqual({
      action: "grant",
      delegation_digest: digest,
      expected_human: "tanim",
    });
  });

  it("keeps a refused grant open to retry and ends it when the terms can no longer be granted", async () => {
    let current: GoalVersion = { ...granted, delegation: { ...state } };
    let attempts = 0;
    stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${subject}`]: () => ({ body: current }),
      [`GET ${subject}/progress`]: { body: progress },
      [`POST ${version}/delegation`]: () => {
        attempts += 1;
        if (attempts === 1) return errorReply(400, "invalid_request");
        current = {
          ...current,
          delegation: { ...state, standing: "expired" },
        };
        return errorReply(409, "delegation_inactive");
      },
    });
    open("goals/G-7?version=1&tab=delegation");
    await click("Grant delegation");
    const dialog = await screen.findByRole("dialog");
    const confirm = within(dialog).getByRole("button", {
      name: "Grant delegation · v1",
    });
    await userEvent.click(confirm);
    expect(
      await within(dialog).findByText("Could not save this action"),
    ).toBeTruthy();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Grant delegation · v1" }),
    );
    expect(
      await within(dialog).findByText("These terms can no longer be granted."),
    ).toBeTruthy();
    expect(
      within(dialog).queryByRole("button", { name: "Grant delegation · v1" }),
    ).toBeNull();
    await click("Dismiss");
    await waitFor(() => {
      expect(
        screen.queryByRole("button", { name: "Grant delegation" }),
      ).toBeNull();
    });
    expect(screen.getByText(/Expired/)).toBeTruthy();
    expect(attempts).toBe(2);
  });

  it("approves plan by plan without naming the terms", async () => {
    let current = bounded;
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${subject}`]: () => ({ body: current }),
      [`GET ${subject}/progress`]: { body: progress },
      [`POST ${version}/decision`]: () => {
        current = { ...granted, delegation: { ...state } };
        return { body: current };
      },
    });
    open("goals/G-7?version=1");
    await click("Approve goal, plan by plan");
    await click("Approve goal, plan by plan · v1");
    await screen.findByText(/Active v1/);
    await tab("Delegation");
    expect(
      screen.queryByRole("button", { name: "Withdraw delegation" }),
    ).toBeNull();
    expect(
      await screen.findByRole("button", { name: "Grant delegation" }),
      "the terms can still be granted later",
    ).toBeTruthy();
    const writes = calls.filter((call) => call.method !== "GET");
    expect(writes[0]?.body).toMatchObject({
      action: "approve_without_delegation",
    });
    expect(writes[0]?.body).not.toHaveProperty("delegation_digest");
  });
});

describe("goal verification", () => {
  const subject = `${base}/goals/G-7`;
  const proof = `${subject}/criteria/restart/evidence`;
  const requestKey: unknown = expect.stringMatching(/\S/);
  const entry: GoalProgress["criteria"][number]["history"][number] = {
    number: 1,
    actor: "main",
    created_at: 1700000010000,
    revision: "r12",
    passed: true,
    task: "T-24",
    check: null,
    origin: "origin-87",
    regression: null,
    invalidates: null,
    note: "The phone recovered after restarting.",
    used_for_achievement: true,
  };
  const passed: GoalProgress = {
    ...progress,
    achieved_revision: "r13",
    achieved_at: 1700000020000,
    health: "verified",
    verified: 1,
    next: "No further action.",
    criteria: progress.criteria.map((row) => ({
      ...row,
      scope: "work-1-after-proof",
      state: "passed",
      history: [entry],
    })),
    milestones: progress.milestones.map((row) => ({
      ...row,
      state: "verified",
      missing: [],
    })),
  };
  function withProof(proof: "check" | "human" | "flow") {
    return {
      ...approved,
      draft: {
        ...approved.draft,
        criteria: approved.draft.criteria.map((row) => ({ ...row, proof })),
      },
    };
  }

  it("keeps a replacement milestone separate from the active version's work and proof", async () => {
    stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${subject}`]: { body: replacement },
      [`GET ${subject}/progress`]: { body: passed },
      [`GET ${base}/milestones/MS-2/plans`]: {
        body: { revision: 0, plans: [] },
      },
    });
    open("goals/G-7?version=3&milestone=MS-2");
    await screen.findByRole("heading", { name: "Store edits" });
    expect(
      screen
        .getByRole("link", { name: /Open filtered board for G-7 v3 · MS-2/ })
        .getAttribute("href"),
    ).toBe("/p/demo/board?goal=G-7&goalVersion=3&milestone=MS-2");
    expect(
      screen.getByRole("link", { name: "Back to G-7 v3" }).getAttribute("href"),
    ).toBe("/p/demo/goals/G-7?version=3&tab=milestones");
    expect(screen.getByText(/no owned tasks or proof/)).toBeTruthy();
    expect(screen.getByText(/Target: Tablet/)).toBeTruthy();
    expect(
      screen.queryByRole("region", { name: "Goal verification" }),
    ).toBeNull();
    expect(screen.queryByRole("link", { name: "T-24" })).toBeNull();
    expect(screen.queryByRole("button", { name: /Inspect proof/ })).toBeNull();
  });

  it("links to a blocked milestone's prerequisite without attributing its work or proof to the blocked milestone", async () => {
    stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${subject}`]: { body: approved },
      [`GET ${subject}/progress`]: { body: progress },
      [`GET ${base}/milestones/MS-3/plans`]: {
        body: { revision: 0, plans: [] },
      },
    });
    open("goals/G-7?version=1&milestone=MS-3");
    await screen.findByText("No owned tasks");
    expect(screen.getByText("Blocked")).toBeTruthy();
    expect(screen.queryByRole("link", { name: "T-24" })).toBeNull();
    expect(screen.queryByText("Missing proof")).toBeNull();
    expect(
      screen.getByRole("link", { name: "MS-2 store" }).getAttribute("href"),
    ).toBe("/p/demo/goals/G-7?version=1&milestone=MS-2");
  });

  it("shows the active contract's regression beside its achievement, not the replacement's criteria", async () => {
    const regression = {
      ...entry,
      number: 2,
      actor: "human:ana",
      passed: false,
      task: null,
      origin: null,
      revision: "r14",
      regression: "RQ-9",
      note: "Lost after sync.",
      used_for_achievement: false,
    };
    const regressed: GoalProgress = {
      ...passed,
      health: "regressed",
      verified: 0,
      next: "Review the corrective request.",
      criteria: passed.criteria.map((row) => ({
        ...row,
        state: "regressed",
        history: [regression, entry],
      })),
      obligations: [
        {
          criterion: "restart",
          responsible: "human",
          target: "Tablet",
          cause: "plan_published",
          milestone: "MS-2",
          status: "open",
          evidence: 2,
          created_at: 1700000010000,
        },
      ],
    };
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${base}/goals`]: {
        body: { goals: [replacement.summary], next: null },
      },
      [`GET ${subject}`]: ({ search }) => ({
        body: search.get("version") === "1" ? approved : replacement,
      }),
      [`GET ${subject}/progress`]: { body: regressed },
    });
    open("goals");
    await screen.findByText("Regressed");
    expect(screen.getByText("0 of 1 required criteria verified")).toBeTruthy();
    expect(screen.getByText(/Review the corrective request/)).toBeTruthy();
    expect(screen.getByRole("link", { name: "r13" }).getAttribute("href")).toBe(
      "/p/demo/repository?revision=r13",
    );
    await userEvent.click(screen.getByRole("link", { name: /Save online/ }));
    await screen.findByRole("heading", { name: "Save online" });
    expect(
      screen.queryByRole("button", {
        name: /Inspect proof|Record attestation/,
      }),
    ).toBeNull();
    await userEvent.click(screen.getByRole("link", { name: "G-7 v1" }));
    expect(
      await within(
        await screen.findByRole("group", { name: "Proof status for restart" }),
      ).findByText(
        "Verification job: Open · a person attests · opened by the plan of MS-2 · evidence #2 · target: Tablet",
      ),
    ).toBeTruthy();
    await click("Inspect proof for restart");
    const history = within(
      screen.getByRole("list", { name: "Proof for restart" }),
    );
    expect(history.getByText("Used for achievement")).toBeTruthy();
    expect(history.getByText("@ana")).toBeTruthy();
    expect(
      history.getByRole("link", { name: "RQ-9" }).getAttribute("href"),
    ).toBe("/p/demo/requests/RQ-9");
    expect(history.getByText("Flow origin: origin-87")).toBeTruthy();
    expect(
      history.getByRole("link", { name: "r12" }).getAttribute("href"),
    ).toBe("/p/demo/repository?revision=r12");
    expect(
      history.getByRole("link", { name: "T-24" }).getAttribute("href"),
    ).toBe("/p/demo/t/T-24");
    const versions = calls
      .filter((call) => call.path === `${subject}/progress`)
      .map((call) => call.search.get("version"));
    expect(new Set(versions)).toEqual(new Set(["1"]));
  });

  it.each(["flow", "check"] as const)(
    "links only the %s result from the exact milestone and recovers a lost receipt",
    async (kind) => {
      const check = kind === "check";
      const source = check ? { check: "cr-7" } : { origin: "origin-87" };
      const result = {
        ...entry,
        ...(check ? { origin: null, check: "cr-7" } : {}),
      };
      let current = {
        ...progress,
        criteria: progress.criteria.map((row) => ({ ...row, proof: kind })),
      };
      let attempts = 0;
      const calls = stubFetch({
        ...shellRoutes(["demo"]),
        [`GET ${base}/milestones/MS-2`]: { body: withProof(kind) },
        [`GET ${base}/milestones/MS-2/plans`]: {
          body: { revision: 0, plans: [] },
        },
        [`GET ${subject}/progress`]: () => ({ body: current }),
        [`POST ${proof}`]: () => {
          current = {
            ...passed,
            criteria: passed.criteria.map((row) => ({
              ...row,
              proof: kind,
              history: [result],
            })),
          };
          if (++attempts === 1) throw new TypeError("Connection lost");
          return { body: current };
        },
      });
      const client = open("milestones/MS-2");
      await screen.findByText("Missing proof");
      expect(screen.getByText("Verifying")).toBeTruthy();
      expect(
        screen.getByText("0 of 1 required milestone criteria verified"),
      ).toBeTruthy();
      expect(screen.getByText("Missing: restart")).toBeTruthy();
      expect(
        screen.getByRole("link", { name: "T-24" }).getAttribute("href"),
      ).toBe("/p/demo/t/T-24");
      const label = check ? "Link check" : "Link flow test";
      await click(`${label} for restart`);
      fill("Task ID", "T-24");
      fill(
        check ? "Check run ID" : "Flow origin",
        check ? "cr-7" : "origin-87",
      );
      fill("Justification", ` ${entry.note} `);
      await click(label);
      await screen.findByText("Evidence not confirmed");
      // A stream refresh can reveal the committed proof before the receipt arrives.
      await act(async () => {
        await client.invalidateQueries({
          queryKey: keys.goalProgress("demo", "G-7"),
        });
      });
      expect(
        screen.getByRole("textbox", { name: "Justification" }),
      ).toHaveProperty("disabled", true);
      await click("Retry with same request");
      await screen.findByText("1 of 1 required criteria verified");
      await click("Inspect proof for restart");
      if (check) {
        expect(
          screen.getByRole("link", { name: "cr-7" }).getAttribute("href"),
        ).toBe("/p/demo/runs/cr-7");
      } else {
        expect(screen.getByText("Flow origin: origin-87")).toBeTruthy();
      }
      const writes = calls.filter((call) => call.method === "POST");
      expect(writes).toHaveLength(2);
      expect(writes[0]?.body).toEqual({
        task: "T-24",
        ...source,
        note: entry.note,
        expected_human: "tanim",
        expected_goal_version: 1,
        expected_scope: "work-1-before-proof",
        request_key: requestKey,
      });
      expect(writes[1]?.body).toEqual(writes[0]?.body);
    },
  );

  it("blocks an open attestation when non-code work changes at the same head without new evidence", async () => {
    let current: GoalProgress = {
      ...progress,
      criteria: progress.criteria.map((row) => ({ ...row, proof: "human" })),
    };
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${subject}`]: { body: withProof("human") },
      [`GET ${subject}/progress`]: () => ({ body: current }),
      [`POST ${proof}`]: errorReply(409, "goal_evidence_stale"),
    });
    const client = open("goals/G-7");
    await click("Record attestation for restart");
    await userEvent.selectOptions(
      screen.getByRole("combobox", { name: "Result" }),
      "pass",
    );
    fill("Justification", "Verified before the scope change.");
    expect(
      screen.getByRole("button", { name: "Record attestation" }),
    ).toHaveProperty("disabled", false);
    current = {
      ...current,
      criteria: current.criteria.map((row) => ({
        ...row,
        scope: "work-2-before-proof",
      })),
    };
    await act(async () => {
      await client.invalidateQueries({
        queryKey: keys.goalProgress("demo", "G-7"),
      });
    });
    await screen.findByText(/no longer be submitted/);
    expect(
      screen.queryByRole("button", { name: "Record attestation" }),
    ).toBeNull();
    expect(
      screen.getByDisplayValue("Verified before the scope change."),
    ).toBeTruthy();
    expect(calls.some((call) => call.method === "POST")).toBe(false);
    await click("Dismiss");
    await click("Record attestation for restart");
    await userEvent.selectOptions(
      screen.getByRole("combobox", { name: "Result" }),
      "pass",
    );
    fill("Justification", "Verified the additional work.");
    await click("Record attestation");
    await screen.findByText("Could not save evidence");
    expect(calls.find((call) => call.method === "POST")?.body).toMatchObject({
      revision: "r14",
      expected_scope: "work-2-before-proof",
    });
  });

  it("requires a deliberate human verdict and pins the tested revision across a refresh or stale refusal", async () => {
    let current: GoalProgress = {
      ...progress,
      criteria: progress.criteria.map((row) => ({ ...row, proof: "human" })),
    };
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${subject}`]: { body: withProof("human") },
      [`GET ${subject}/progress`]: () => ({ body: current }),
      [`POST ${proof}`]: errorReply(409, "goal_evidence_stale"),
    });
    const client = open("goals/G-7");
    await click("Record attestation for restart");
    const dialog = within(screen.getByRole("dialog"));
    expect(dialog.getByRole("link", { name: "r14" }).getAttribute("href")).toBe(
      "/p/demo/repository?revision=r14",
    );
    fill("Justification", "No edits after restart.");
    expect(
      dialog.getByRole("button", { name: "Record attestation" }),
    ).toHaveProperty("disabled", true);
    await userEvent.selectOptions(
      dialog.getByRole("combobox", { name: "Result" }),
      "fail",
    );
    current = { ...current, head: "r15" };
    await act(async () => {
      await client.invalidateQueries({
        queryKey: keys.goalProgress("demo", "G-7"),
      });
    });
    await dialog.findByText(/no longer be submitted/);
    expect(
      dialog.queryByRole("button", { name: "Record attestation" }),
    ).toBeNull();
    expect(dialog.getByDisplayValue("No edits after restart.")).toBeTruthy();
    expect(calls.some((call) => call.method === "POST")).toBe(false);
    await click("Dismiss");
    await click("Record attestation for restart");
    await userEvent.selectOptions(
      screen.getByRole("combobox", { name: "Result" }),
      "fail",
    );
    fill("Justification", "No edits on r15.");
    await click("Record attestation");
    await screen.findByText("Could not save evidence");
    expect(screen.getByDisplayValue("No edits on r15.")).toBeTruthy();
    expect(calls.filter((call) => call.method === "POST")).toMatchObject([
      {
        body: {
          revision: "r15",
          passed: false,
          note: "No edits on r15.",
          expected_human: "tanim",
          expected_scope: "work-1-before-proof",
          expected_goal_version: 1,
        },
      },
    ]);
  });

  it("does not transfer unsent attestations across accounts or show a pass before confirmation", async () => {
    let finish: (() => void) | undefined;
    const pending = new Promise<void>((resolve) => {
      finish = resolve;
    });
    let current: GoalProgress = {
      ...progress,
      criteria: progress.criteria.map((row) => ({ ...row, proof: "human" })),
    };
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${subject}`]: { body: withProof("human") },
      [`GET ${subject}/progress`]: () => ({ body: current }),
      [`POST ${proof}`]: async () => {
        await pending;
        const attestation = {
          ...entry,
          revision: "r14",
          actor: "human:ana",
          note: "The phone recovered.",
          origin: null,
          task: null,
        };
        current = {
          ...passed,
          achieved_revision: "r14",
          criteria: passed.criteria.map((row) => ({
            ...row,
            proof: "human",
            history: [attestation],
          })),
        };
        return { body: current };
      },
    });
    const client = open("goals/G-7");
    await click("Record attestation for restart");
    fill("Justification", "Private draft.");
    act(() => {
      client.setQueryData(keys.session(), {
        authenticated: true,
        human: "ana",
      });
    });
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull();
    });
    await click("Record attestation for restart");
    expect(
      screen.getByRole("textbox", { name: "Justification" }),
    ).toHaveProperty("value", "");
    await userEvent.selectOptions(
      screen.getByRole("combobox", { name: "Result" }),
      "pass",
    );
    fill("Justification", "The phone recovered.");
    await click("Record attestation");
    expect(
      await screen.findByRole("button", { name: "Saving evidence…" }),
    ).toHaveProperty("disabled", true);
    expect(screen.queryByText("1 of 1 required criteria verified")).toBeNull();
    finish?.();
    await screen.findByText("1 of 1 required criteria verified");
    await click("Inspect proof for restart");
    expect(screen.getByText("Human attestation")).toBeTruthy();
    expect(calls.filter((call) => call.method === "POST")).toMatchObject([
      {
        body: {
          expected_human: "ana",
          revision: "r14",
          expected_scope: "work-1-before-proof",
          passed: true,
          note: "The phone recovered.",
        },
      },
    ]);
  });

  it.each(["failed", "stale"])(
    "permits a corrective request after an achieved proof becomes %s",
    async (state) => {
      const retest = {
        ...entry,
        number: 2,
        passed: false,
        note: "The phone lost its data.",
        origin: "origin-88",
        used_for_achievement: false,
      };
      const criteria = passed.criteria.map((row) => ({
        ...row,
        state,
        scope: "scope-after-retest",
        ready: state !== "stale",
        history: state === "failed" ? [retest, entry] : [entry],
      }));
      const current: GoalProgress = {
        ...passed,
        verified: 0,
        health: "needs_verification",
        criteria,
      };
      const calls = stubFetch({
        ...shellRoutes(["demo"]),
        [`GET ${subject}`]: { body: approved },
        [`GET ${subject}/progress`]: { body: current },
        [`POST ${proof}`]: errorReply(409, "goal_evidence_stale"),
      });
      open("goals/G-7");
      await click("Report regression for restart");
      fill("Corrective request ID", "RQ-9");
      fill("Justification", "Restart failed after the update.");
      await click("Report regression");
      await screen.findByText("Could not save evidence");
      expect(calls.find((call) => call.method === "POST")?.body).toMatchObject({
        regression: "RQ-9",
        revision: "r14",
        expected_scope: "scope-after-retest",
      });
    },
  );

  it.each(["invalidate", "regression"])(
    "keeps the original success when a human records a %s",
    async (action) => {
      const invalidate = action === "invalidate";
      let current = passed;
      const calls = stubFetch({
        ...shellRoutes(["demo"]),
        [`GET ${subject}`]: { body: approved },
        [`GET ${subject}/progress`]: () => ({ body: current }),
        [`GET ${base}/milestones/MS-2/plans`]: {
          body: { revision: 0, plans: [] },
        },
        [`POST ${proof}`]: () => {
          const correction = {
            ...entry,
            number: 2,
            revision: "r14",
            actor: "human:tanim",
            passed: false,
            note: "Restart fails.",
            task: null,
            origin: null,
            invalidates: invalidate ? 1 : null,
            regression: invalidate ? null : "RQ-8",
            used_for_achievement: false,
          };
          current = {
            ...passed,
            health: invalidate ? "needs_verification" : "regressed",
            verified: 0,
            criteria: passed.criteria.map((row) => ({
              ...row,
              state: invalidate ? "invalidated" : "regressed",
              history: [correction, entry],
            })),
          };
          return { body: current };
        },
      });
      open("goals/G-7");
      const label = invalidate ? "Invalidate evidence" : "Report regression";
      await click(`${label} for restart`);
      if (!invalidate) fill("Corrective request ID", "RQ-8");
      const button = screen.getByRole("button", { name: label });
      fill("Justification", "   ");
      expect(button).toHaveProperty("disabled", true);
      fill("Justification", "x".repeat(1001));
      expect(button).toHaveProperty("disabled", true);
      fill("Justification", " x".padEnd(1001, "x"));
      expect(button).toHaveProperty("disabled", false);
      fill("Justification", "Restart fails.");
      await userEvent.click(button);
      await screen.findByText("0 of 1 required criteria verified");
      expect(screen.getByRole("link", { name: "r13" })).toBeTruthy();
      if (invalidate) {
        expect(
          screen.getByRole("button", { name: "Report regression for restart" }),
        ).toBeTruthy();
        expect(screen.getByText("Invalidated")).toBeTruthy();
        expect(
          screen.queryByRole("button", { name: /Invalidate evidence/ }),
        ).toBeNull();
      } else {
        expect(
          screen.queryByRole("button", { name: /Report regression/ }),
        ).toBeNull();
      }
      await click("Inspect proof for restart");
      expect(screen.getByText(entry.note)).toBeTruthy();
      expect(screen.getByText("Restart fails.")).toBeTruthy();
      await tab("Milestones and plans");
      await userEvent.click(screen.getByRole("link", { name: "MS-2" }));
      await screen.findByRole("heading", { name: "Store edits" });
      const verdict = within(
        screen.getByRole("group", { name: "Proof status for restart" }),
      );
      expect(
        verdict.getByText(invalidate ? "Invalidated" : "Regressed"),
      ).toBeTruthy();
      expect(verdict.getByText("@tanim")).toBeTruthy();
      expect(verdict.getByRole("link", { name: "r14" })).toBeTruthy();
      if (invalidate) expect(verdict.getByText("Invalidates #1")).toBeTruthy();
      else expect(verdict.getByRole("link", { name: "RQ-8" })).toBeTruthy();
      await click("Inspect proof for restart");
      const history = within(
        screen.getByRole("list", { name: "Proof for restart" }),
      );
      expect(history.getByText("Restart fails.")).toBeTruthy();
      expect(history.getByText(entry.note)).toBeTruthy();
      expect(calls.find((call) => call.method === "POST")?.body).toEqual({
        ...(invalidate
          ? { invalidate: 1 }
          : { regression: "RQ-8", revision: "r14" }),
        note: "Restart fails.",
        request_key: requestKey,
        expected_scope: "work-1-after-proof",
        expected_human: "tanim",
        expected_goal_version: 1,
      });
    },
  );

  it("keeps superseded evidence inspectable after a failed read without offering writes", async () => {
    let fail = true;
    const current: GoalProgress = {
      ...passed,
      active: false,
      health: "inactive",
      criteria: passed.criteria.map((row) => ({
        ...row,
        state: "stale",
        ready: false,
      })),
    };
    const previous = {
      ...approved,
      summary: {
        ...approved.summary,
        review: { ...approved.summary.review, active_version: 3 },
      },
    };
    stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${subject}`]: ({ search }) => ({
        body: search.has("version") ? previous : replacement,
      }),
      [`GET ${subject}/progress`]: ({ search }) =>
        fail || search.get("version") !== "1"
          ? errorReply(503, "daemon_unavailable")
          : { body: current },
      [`GET ${base}/milestones/MS-2/plans`]: {
        body: { revision: 0, plans: [] },
      },
    });
    open("goals/G-7?version=1");
    await screen.findByText("Could not load goal data");
    expect(screen.getByText("Persists after restart")).toBeTruthy();
    fail = false;
    await click("Retry");
    await screen.findByText(/Stale proof/);
    expect(
      screen
        .getByRole("link", { name: "Open filtered board for G-7 v1" })
        .getAttribute("href"),
    ).toBe("/p/demo/board?goal=G-7&goalVersion=1");
    await click("Inspect proof for restart");
    expect(screen.getByText(entry.note)).toBeTruthy();
    expect(
      screen.queryByRole("button", {
        name: /Invalidate evidence|Link flow test|Report regression/,
      }),
    ).toBeNull();

    await tab("Milestones and plans");
    await userEvent.click(screen.getByRole("link", { name: "MS-2" }));
    await screen.findByRole("heading", { name: "Store edits" });
    expect(
      screen
        .getByRole("link", { name: /Open filtered board for G-7 v1 · MS-2/ })
        .getAttribute("href"),
    ).toBe("/p/demo/board?goal=G-7&goalVersion=1&milestone=MS-2");
    const tasks = within(
      screen.getByRole("group", { name: "Owned tasks for MS-2" }),
    );
    expect(tasks.getByRole("link", { name: "T-24" }).getAttribute("href")).toBe(
      "/p/demo/t/T-24",
    );
    expect(screen.getByText("Tasks: 1 done")).toBeTruthy();
    const verdict = within(
      screen.getByRole("group", { name: "Proof status for restart" }),
    );
    expect(verdict.getByText(/Stale proof/)).toBeTruthy();
    expect(verdict.getByText("@main")).toBeTruthy();
    expect(
      verdict.getByRole("link", { name: "r12" }).getAttribute("href"),
    ).toBe("/p/demo/repository?revision=r12");
    await click("Inspect proof for restart");
    const history = within(
      screen.getByRole("list", { name: "Proof for restart" }),
    );
    expect(history.getByText(/#1 · Passed/)).toBeTruthy();
    expect(history.getByText(entry.note)).toBeTruthy();
    expect(verdict.getByText(/Stale proof/)).toBeTruthy();
    expect(
      screen.getByRole("link", { name: "Back to G-7 v1" }).getAttribute("href"),
    ).toBe("/p/demo/goals/G-7?version=1&tab=milestones");
    expect(
      screen.queryByRole("button", {
        name: /Invalidate evidence|Link flow test|Report regression/,
      }),
    ).toBeNull();
  });
});

describe("goal tabs", () => {
  const subject = `${base}/goals/G-7`;
  const history = {
    goal: "G-7",
    entries: [
      {
        kind: "submitted",
        at: 1700000001000,
        actor: "human:tanim",
        version: 1,
        criterion: null,
        digest: null,
        plan: null,
        reason: null,
        request: null,
        revision: null,
        transfer: null,
      },
      {
        kind: "approved",
        at: 1700000002000,
        actor: "human:ana",
        version: 1,
        criterion: null,
        digest: null,
        plan: null,
        reason: null,
        request: null,
        revision: null,
        transfer: null,
      },
    ],
    next: 2,
  };
  const later = {
    goal: "G-7",
    entries: [
      {
        kind: "plan_published",
        at: 1700000003000,
        actor: "human:ana",
        version: 1,
        criterion: null,
        digest: null,
        plan: {
          kind: "plan",
          name: "store",
          version: 2,
          milestone: "MS-2",
          revision: 1,
          route: "human",
        },
        reason: null,
        request: null,
        revision: null,
        transfer: null,
      },
    ],
    next: null,
  };

  function stub() {
    return stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${subject}`]: { body: approved },
      [`GET ${subject}/progress`]: { body: progress },
      [`GET ${subject}/history`]: ({ search }) => ({
        body: search.get("after") === "2" ? later : history,
      }),
      [`GET ${base}/milestones/MS-2/replans`]: {
        body: { milestone: "MS-2", revision: 0, replans: [] },
      },
      [`GET ${base}/milestones/MS-3/replans`]: errorReply(500, "internal"),
    });
  }

  it("reads the history only on its tab, page by page, with exact links", async () => {
    const calls = stub();
    open("goals/G-7");
    await screen.findByRole("heading", { name: "Save offline" });
    expect(
      screen
        .getByRole("tab", { name: "Overview" })
        .getAttribute("aria-selected"),
    ).toBe("true");
    expect(calls.some((call) => call.path === `${subject}/history`)).toBe(
      false,
    );
    await tab("History");
    const region = within(
      await screen.findByRole("region", { name: "Goal history" }),
    );
    await region.findByText("v1 approved");
    expect(region.getByText("v1 submitted for approval")).toBeTruthy();
    await userEvent.click(region.getByRole("button", { name: "More history" }));
    await region.findByText(
      "Plan store v2 published for MS-2 as revision 1 by a person",
    );
    expect(
      region.getByRole("link", { name: "store v2" }).getAttribute("href"),
    ).toBe("/p/demo/plan-reviews/store/2");
    expect(region.queryByRole("button", { name: "More history" })).toBeNull();
    const revisions = within(
      screen.getByRole("region", { name: "Milestone revisions" }),
    );
    expect(await revisions.findByText(/no published plan/)).toBeTruthy();
    expect(await revisions.findByText("Could not load goal data")).toBeTruthy();
  });

  it("gives an active goal's card its state, controls and shortcuts", async () => {
    stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${base}/goals`]: {
        body: { goals: [approved.summary], next: null },
      },
      [`GET ${subject}/progress`]: { body: progress },
    });
    open("goals");
    const shortcuts = within(
      await screen.findByRole("navigation", { name: "Shortcuts for G-7" }),
    );
    expect(
      shortcuts
        .getAllByRole("link")
        .map((link) => [link.textContent, link.getAttribute("href")]),
    ).toEqual([
      ["View board", "/p/demo/board?goal=G-7&goalVersion=1"],
      ["Cost", "/p/demo/goals/G-7?tab=cost"],
    ]);
    expect(
      await screen.findByText("0 of 1 required criteria verified"),
    ).toBeTruthy();
    expect(screen.getByRole("heading", { name: "Verifying" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Pause goal" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Cancel goal" })).toBeTruthy();
  });

  it("opens the overview for a tab the page does not have", async () => {
    stub();
    open("goals/G-7?tab=nowhere");
    await screen.findByRole("heading", { name: "Save offline" });
    expect(
      screen
        .getByRole("tab", { name: "Overview" })
        .getAttribute("aria-selected"),
    ).toBe("true");
    expect(
      await screen.findByText("0 of 1 required criteria verified"),
    ).toBeTruthy();
  });
});

describe("task transfer", () => {
  const subject = `${base}/goals/G-7`;

  it("moves a task another milestone owns after reading its owner, and waits for the reply", async () => {
    let finish: (() => void) | undefined;
    const pending = new Promise<void>((resolve) => {
      finish = resolve;
    });
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${subject}`]: { body: approved },
      [`GET ${subject}/progress`]: { body: progress },
      [`GET ${base}/milestones/MS-2/plans`]: {
        body: { revision: 0, plans: [] },
      },
      [`GET ${base}/tasks/T-4/ownership`]: {
        body: { task: "T-4", milestone: "MS-1", goal: "G-3", records: [] },
      },
      [`POST ${base}/milestones/MS-2/transfers`]: async () => {
        await pending;
        return { body: {} };
      },
    });
    open("goals/G-7?version=1&milestone=MS-2");
    await click("Move a task here");
    const dialog = await screen.findByRole("dialog");
    fill("Task", "t-4");
    expect(
      await within(dialog).findByText(
        "T-4 belongs to MS-1 of G-3 now. It moves to MS-2.",
      ),
    ).toBeTruthy();
    fill("Reason", "It serves the store.");
    const move = within(dialog).getByRole("button", { name: "Move T-4 here" });
    await waitFor(() => {
      expect(move.hasAttribute("disabled")).toBe(false);
    });
    await userEvent.click(move);
    expect(
      await within(dialog).findByRole("button", { name: "Moving task…" }),
    ).toBeTruthy();
    finish?.();
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull();
    });
    const sent = calls.filter(
      (call) => call.method === "POST" && call.path.endsWith("/transfers"),
    );
    expect(sent.map((call) => call.body)).toEqual([
      {
        task: "T-4",
        reason: "It serves the store.",
        request_key: expect.stringMatching(/\S/) as unknown,
        expected_human: "tanim",
      },
    ]);
  });
});

describe("goal adoption", () => {
  const subject = `${base}/goals/G-7`;
  const row = {
    title: "Write the export",
    status: "todo" as const,
    area: "web",
    parent: null,
    feature: false,
    archived: false,
    owned: false,
    milestone: null,
    open_proposal: false,
    live_claim: false,
    unowned_cost_micro_usd: 0,
  };

  it("adopts exactly the previewed tasks, reads a new preview after a conflict and waits for the reply", async () => {
    let finish: (() => void) | undefined;
    const pending = new Promise<void>((resolve) => {
      finish = resolve;
    });
    let reads = 0;
    let posts = 0;
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${subject}`]: { body: approved },
      [`GET ${subject}/progress`]: { body: progress },
      [`GET ${base}/milestones/MS-2/plans`]: {
        body: { revision: 0, plans: [] },
      },
      [`GET ${subject}/adoption-preview`]: (request) => {
        const selected = request.search.get("tasks");
        if (selected) reads++;
        return {
          body: {
            goal: "G-7",
            goal_version: 1,
            milestone: "MS-2",
            revision: 0,
            groups: [
              {
                anchor: null,
                tasks: ["T-4"],
                mixed_areas: false,
                open_proposals: [],
              },
            ],
            tasks: [{ ...row, id: "T-4", live_claim: reads > 1 }],
            digest: `digest-${String(reads)}`,
          },
        };
      },
      [`POST ${base}/milestones/MS-2/adoptions`]: async () => {
        posts++;
        if (posts === 1) return errorReply(409, "adoption_conflict");
        await pending;
        return { body: {} };
      },
    });
    open("goals/G-7?version=1&milestone=MS-2");
    await click("Preview adoption");
    const dialog = await screen.findByRole("dialog");
    await userEvent.click(
      await within(dialog).findByRole("checkbox", {
        name: "T-4 Write the export",
      }),
    );
    await within(dialog).findByText(/Joins/);
    fill("Reason", "It serves the store.");
    const adopt = await within(dialog).findByRole("button", {
      name: "Adopt 1 task",
    });
    await waitFor(() => {
      expect(adopt.hasAttribute("disabled")).toBe(false);
    });
    await userEvent.click(adopt);
    expect(
      await within(dialog).findByText(
        "A task belongs to a milestone or changed after the preview. Review the new preview and choose again.",
      ),
    ).toBeTruthy();
    expect(
      await within(dialog).findByText(/Claimed; the claim stays/),
    ).toBeTruthy();
    await waitFor(() => {
      expect(
        within(dialog)
          .getByRole("button", { name: "Adopt 1 task" })
          .hasAttribute("disabled"),
      ).toBe(false);
    });
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Adopt 1 task" }),
    );
    expect(
      await within(dialog).findByRole("button", { name: "Adopting tasks…" }),
    ).toBeTruthy();
    finish?.();
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull();
    });
    const sent = calls.filter(
      (call) => call.method === "POST" && call.path.endsWith("/adoptions"),
    );
    expect(sent.map((call) => call.body)).toEqual([
      {
        tasks: ["T-4"],
        expected_plan_revision: 0,
        preview_digest: "digest-1",
        reason: "It serves the store.",
        request_key: expect.stringMatching(/\S/) as unknown,
        expected_human: "tanim",
      },
      {
        tasks: ["T-4"],
        expected_plan_revision: 0,
        preview_digest: "digest-2",
        reason: "It serves the store.",
        request_key: expect.stringMatching(/\S/) as unknown,
        expected_human: "tanim",
      },
    ]);
  });
});
