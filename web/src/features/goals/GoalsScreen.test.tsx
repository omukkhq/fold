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
import type { GoalVersion } from "@/api/goals";
import { keys } from "@/api/keys";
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

function fill(label: string, value: string, position = 0) {
  const control = screen.getAllByRole("textbox", { name: label })[position];
  if (!control) throw new Error(`Missing ${label}`);
  fireEvent.change(control, { target: { value } });
}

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
    open("goals");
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
    await userEvent.click(screen.getByRole("link", { name: "v1" }));
    await screen.findByRole("heading", { name: "Save offline" });
    expect(screen.queryByRole("button", { name: "Revise goal" })).toBeNull();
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
      [`GET ${base}/goals/G-7`]: { body: second },
    });
    open("milestones/MS-3");
    await screen.findByRole("heading", { name: "Resume on reconnect" });
    expect(
      screen.getByRole("link", { name: "Back to G-7 v1" }).getAttribute("href"),
    ).toBe("/p/demo/goals/G-7?version=1");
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
        .filter((call) => call.path === `${base}/goals`)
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
