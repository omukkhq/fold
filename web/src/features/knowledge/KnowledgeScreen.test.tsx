// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRouter,
} from "@tanstack/react-router";
import {
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { knowledgeEntry } from "@/test/knowledge";
import { errorReply, stubFetch } from "@/test/stubFetch";
import { KnowledgeScreen } from "./KnowledgeScreen";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const LIST = "GET /api/v1/projects/demo/knowledge";
const SESSION = "GET /api/v1/session";
const SIGNED_IN = { body: { human: "ana", authenticated: true } };

function show() {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  const root = createRootRoute({
    component: () => <KnowledgeScreen slug="demo" />,
  });
  const router = createRouter({
    routeTree: root,
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });
  render(
    <QueryClientProvider client={client}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
}

const rule = knowledgeEntry({
  id: "K-2",
  kind: "rule",
  title: "Name every migration by its table",
  sources: { task: null, proposal: "P-1", comment: "rc-1", check_run: null },
  recorded_by: "review",
});

describe("KnowledgeScreen", () => {
  it("shows the empty state", async () => {
    stubFetch({
      [LIST]: { body: { entries: [], matched: 0 } },
      [SESSION]: SIGNED_IN,
    });
    show();
    expect(
      await screen.findByRole("region", { name: "No knowledge yet" }),
    ).toBeTruthy();
  });

  it("makes a proposed rule a rule with a pending state and shows it only after the daemon answers", async () => {
    let answer!: () => void;
    const response = new Promise<void>((resolve) => {
      answer = resolve;
    });
    const decided = {
      ...rule,
      status: "verified" as const,
      rule: true,
      decisions: [
        {
          action: "verify" as const,
          superseded_by: null,
          decided_by: "human:ana",
          reason: "Reviews agree.",
          at: 1_760_000_000_000,
        },
      ],
    };
    let listed = { entries: [rule, knowledgeEntry()], matched: 2 };
    const calls = stubFetch({
      [LIST]: () => ({ body: listed }),
      [SESSION]: SIGNED_IN,
      "POST /api/v1/projects/demo/knowledge/K-2/decision": async () => {
        await response;
        listed = { entries: [decided, knowledgeEntry()], matched: 2 };
        return { body: decided };
      },
    });
    show();
    const waiting = await screen.findByRole("region", {
      name: "Waiting for a person",
    });
    expect(within(waiting).getByText("Proposed rule")).toBeTruthy();
    expect(within(waiting).getByText(/From P-1 · rc-1/)).toBeTruthy();
    const cards = within(waiting).getAllByRole("listitem");
    expect(cards[0]?.textContent).toContain("K-2");
    const card = within(cards[0] as HTMLElement);
    await userEvent.type(card.getByLabelText(/Reason/), "Reviews agree.");
    expect(
      card.getByRole<HTMLButtonElement>("button", { name: "Supersede" })
        .disabled,
    ).toBe(true);
    await userEvent.click(card.getByRole("button", { name: "Make it a rule" }));
    expect(
      (
        await card.findByRole<HTMLButtonElement>("button", {
          name: "Saving the decision…",
        })
      ).disabled,
    ).toBe(true);
    expect(card.getByText("Proposed rule")).toBeTruthy();
    answer();
    const verified = await screen.findByRole("region", { name: "Verified" });
    await waitFor(() => {
      expect(within(verified).getByText("Project rule")).toBeTruthy();
    });
    expect(
      within(verified).getByText("Verified by ana: Reviews agree."),
    ).toBeTruthy();
    expect(
      calls.filter((call) => call.method === "POST").map((call) => call.body),
    ).toEqual([
      { action: "verify", superseded_by: null, reason: "Reviews agree." },
    ]);
  });

  it("supersedes with the typed replacement and words a refusal", async () => {
    const calls = stubFetch({
      [LIST]: { body: { entries: [knowledgeEntry()], matched: 1 } },
      [SESSION]: SIGNED_IN,
      "POST /api/v1/projects/demo/knowledge/K-1/decision": errorReply(
        409,
        "knowledge_closed",
      ),
    });
    show();
    const waiting = await screen.findByRole("region", {
      name: "Waiting for a person",
    });
    await userEvent.type(within(waiting).getByLabelText(/Replaced by/), "k3");
    await userEvent.click(
      within(waiting).getByRole("button", { name: "Supersede" }),
    );
    expect((await screen.findByRole("alert")).textContent).toContain(
      "has ended",
    );
    expect(
      calls.filter((call) => call.method === "POST").map((call) => call.body),
    ).toEqual([{ action: "supersede", superseded_by: "K-3", reason: null }]);
  });

  it("writes a correction in place of an entry and keeps the form until the daemon answers", async () => {
    let answer!: () => void;
    const response = new Promise<void>((resolve) => {
      answer = resolve;
    });
    const corrected = knowledgeEntry({
      id: "K-3",
      title: "Cache warms after the first read",
      status: "verified",
      supersedes: ["K-1"],
      recorded_by: "human:ana",
    });
    let listed = { entries: [knowledgeEntry()], matched: 1 };
    const calls = stubFetch({
      [LIST]: () => ({ body: listed }),
      [SESSION]: SIGNED_IN,
      "POST /api/v1/projects/demo/knowledge/K-1/correction": async () => {
        await response;
        listed = { entries: [corrected], matched: 1 };
        return { body: corrected };
      },
    });
    show();
    const waiting = await screen.findByRole("region", {
      name: "Waiting for a person",
    });
    await userEvent.click(
      within(waiting).getByRole("button", { name: "Correct" }),
    );
    const form = within(screen.getByRole("form", { name: "Correct K-1" }));
    const title = form.getByLabelText<HTMLInputElement>(/Title/);
    await userEvent.clear(title);
    expect(
      form.getByRole<HTMLButtonElement>("button", {
        name: "Save the correction",
      }).disabled,
    ).toBe(true);
    await userEvent.type(title, "Cache warms after the first read");
    await userEvent.type(
      form.getByLabelText(/Why/),
      "It never warmed on start.",
    );
    await userEvent.click(
      form.getByRole("button", { name: "Save the correction" }),
    );
    expect(
      (
        await form.findByRole<HTMLButtonElement>("button", {
          name: "Saving the correction…",
        })
      ).disabled,
    ).toBe(true);
    answer();
    const verified = await screen.findByRole("region", { name: "Verified" });
    await waitFor(() => {
      expect(within(verified).getByText("Replaces K-1")).toBeTruthy();
    });
    expect(screen.queryByRole("form", { name: "Correct K-1" })).toBeNull();
    const sent = calls.filter((call) => call.method === "POST");
    expect(sent.map((call) => call.body)).toEqual([
      {
        title: "Cache warms after the first read",
        body: knowledgeEntry().body,
        reason: "It never warmed on start.",
      },
    ]);
  });

  it("offers no decision without a signed-in person or on an ended entry", async () => {
    stubFetch({
      [LIST]: {
        body: {
          entries: [
            knowledgeEntry(),
            knowledgeEntry({
              id: "K-0",
              status: "superseded",
              supersedes: [],
              decisions: [
                {
                  action: "supersede",
                  superseded_by: "K-1",
                  decided_by: "web-worker",
                  reason: null,
                  at: 1_760_000_000_000,
                },
              ],
            }),
          ],
          matched: 2,
        },
      },
      [SESSION]: { body: { human: null, authenticated: true } },
    });
    show();
    expect(
      await screen.findByText("Sign in as a person to decide entries."),
    ).toBeTruthy();
    const ended = await screen.findByRole("region", { name: "Ended" });
    expect(screen.queryByRole("button", { name: "Verify" })).toBeNull();
    expect(
      within(ended).getByText("Superseded by K-1 (web-worker)"),
    ).toBeTruthy();
  });

  it("offers to load the list again after a failure", async () => {
    stubFetch({
      [LIST]: errorReply(503, "project_unavailable"),
      [SESSION]: SIGNED_IN,
    });
    show();
    expect(
      await screen.findByText("Could not load the knowledge"),
    ).toBeTruthy();
    expect(screen.getByRole("button", { name: "Try again" })).toBeTruthy();
  });
});
