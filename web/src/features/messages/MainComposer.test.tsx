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
import { keys } from "@/api/keys";
import type { MainStatus, ThreadView } from "@/api/messages";
import { message, recipient, thread } from "@/test/messages";
import { shellRoutes, stubFetch } from "@/test/stubFetch";
import { needsItem } from "@/test/workers";
import { MessagesScreen } from "./MessagesScreen";
import { normalizeSearch } from "./search";

const base = "/api/v1/projects/demo";
const first = `m-${String(41)}`;
const second = `m-${String(42)}`;
const third = `m-${String(43)}`;
const ready: MainStatus = {
  state: "running",
  agent: "coordinator",
  reason: null,
  pending: 0,
};

function direct(id: string, name: string, body: string) {
  return thread(id, {
    main: true,
    participants: [name, "coordinator"],
    messages: [
      message(id, {
        sender: name,
        recipients: [recipient("coordinator")],
        body,
      }),
    ],
  });
}

function open(search = "") {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, staleTime: Infinity } },
  });
  const root = createRootRoute();
  const route = createRoute({
    getParentRoute: () => root,
    path: "/p/$slug/messages",
    validateSearch: normalizeSearch,
    component: function MessagesRoute() {
      const { slug } = route.useParams();
      return <MessagesScreen slug={slug} search={route.useSearch()} />;
    },
  });
  const router = createRouter({
    routeTree: root.addChildren([route]),
    history: createMemoryHistory({
      initialEntries: [`/p/demo/messages${search}`],
    }),
  });
  render(
    <QueryClientProvider client={client}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  return { client, router };
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("Messages / Main", () => {
  it("only offers my open asks in shared threads, including when a newer shared copy wins", async () => {
    const mine = direct(first, "human:tanim", "Review limits");
    const shared = {
      ...mine,
      awaiting_human: true,
      closable: true,
      messages: [
        ...mine.messages,
        message(second, {
          thread: first,
          sender: "coordinator",
          body: "Which limit, Ana?",
          recipients: [recipient("human:ana")],
          asks_human: true,
        }),
      ],
    };
    const own = direct(third, "human:ana", "Review timing");
    const ask = `m-${String(44)}`;
    own.messages.push(
      message(ask, {
        thread: third,
        sender: "coordinator",
        recipients: [recipient("human:tanim", { acknowledged_at: 5 })],
        body: "Which interval?",
        asks_human: true,
      }),
    );
    own.awaiting_human = true;
    own.closable = true;
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${base}/main/status`]: { body: ready },
      [`GET ${base}/messages`]: ({ search }) => ({
        body: {
          items: search.has("mine") ? [mine] : [shared, own],
          next: null,
        },
      }),
      [`GET ${base}/needs-you`]: {
        body: {
          items: [
            needsItem({ message: second, thread: first, humans: ["ana"] }),
            needsItem({ message: ask, thread: third, humans: ["tanim"] }),
          ],
        },
      },
      [`POST ${base}/asks/answered`]: { body: { answered: [ask] } },
    });
    open(`?thread=${first}`);
    const panel = await screen.findByRole("region", {
      name: `Main · ${first}`,
    });
    await within(panel).findByText("Which limit, Ana?");
    await screen.findByRole("status", { name: "1 question set waits for you" });
    expect(screen.queryByRole("button", { name: "Mark answered" })).toBeNull();
    await userEvent.click(
      screen.getByRole("button", { name: "Filter: All chats" }),
    );
    await userEvent.click(
      await screen.findByRole("button", { name: /Waits for you/ }),
    );
    await screen.findByRole("region", { name: `Main · ${third}` });
    const list = within(screen.getByRole("list", { name: "Chats" }));
    expect(list.queryByRole("link", { name: /Review limits/ })).toBeNull();
    await userEvent.click(
      screen.getByRole("button", { name: "Mark answered" }),
    );
    await waitFor(() => {
      expect(
        calls.find((call) => call.path.endsWith("/asks/answered"))?.body,
      ).toEqual({ ask });
    });
  });
  it("starts from an empty inbox, validates before sending and recovers a lost receipt while paused", async () => {
    const saved = direct(first, "human:tanim", "What changed?");
    let committed = false;
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${base}/main/status`]: () => ({
        body: { ...ready, state: "paused", pending: committed ? 1 : 0 },
      }),
      [`GET ${base}/messages`]: () => ({
        body: { items: committed ? [saved] : [], next: null },
      }),
      [`GET ${base}/threads/${first}`]: { body: saved },
      [`POST ${base}/main/messages`]: () => {
        if (committed) return { body: saved.messages[0] };
        committed = true;
        throw new TypeError("Lost response");
      },
    });
    const writes = () => calls.filter(({ method }) => method === "POST");
    const { router } = open();
    await userEvent.click(
      await screen.findByRole("link", { name: "Message main" }),
    );
    const input = await screen.findByRole("combobox", { name: "Message main" });
    expect(screen.getByText(/Waiting for project resume/)).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: "Send" }));
    expect(screen.getByText("Write a message first.")).toBeTruthy();
    expect(writes()).toEqual([]);
    await userEvent.type(input, "  What changed?  {Enter}");
    expect(await screen.findByText(/Save not confirmed/)).toBeTruthy();
    expect(input).toHaveProperty("value", "  What changed?  ");
    expect(screen.queryByText(`Saved ${first}`)).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "Send again" }));
    await screen.findByRole("region", { name: `Main · ${first}` });
    expect(screen.getByText(`Saved ${first}`)).toBeTruthy();
    expect(router.state.location.href).toBe(`/p/demo/messages?thread=${first}`);
    expect(await screen.findByText(/1 pending in this project/)).toBeTruthy();
    expect(writes().map(({ path }) => path)).toEqual([
      `${base}/main/messages`,
      `${base}/main/messages`,
    ]);
    const submissionId: unknown = expect.stringMatching(/^[\d-]+$/);
    expect(writes()[0]?.body).toEqual({
      expected_human: "tanim",
      body: "What changed?",
      submission_id: submissionId,
    });
    expect(writes()[1]?.body).toEqual(writes()[0]?.body);
    expect(screen.getAllByRole("article")).toHaveLength(1);
    await userEvent.click(screen.getByRole("link", { name: "Message main" }));
    expect(
      await screen.findByRole("combobox", { name: "Message main" }),
    ).toHaveProperty("value", "");
  });

  it("keeps independent drafts by project, person and thread even if another human posts", async () => {
    const a = direct(first, "human:ana", "Review storage");
    const b = direct(second, "human:tanim", "Review queue");
    const shared: ThreadView[] = [a, b];
    // The web target is ES2023; Promise.withResolvers needs ES2024.
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    const reply = message(third, {
      thread: first,
      sender: "human:tanim",
      reply_to: first,
      recipients: [recipient("coordinator")],
      body: "Keep the index",
    });
    const calls = stubFetch({
      ...shellRoutes(["demo", "other"]),
      [`GET ${base}/main/status`]: { body: ready },
      "GET /api/v1/projects/other/main/status": { body: ready },
      [`GET ${base}/messages`]: ({ search }) => ({
        body: { items: search.has("main") ? shared : [b], next: null },
      }),
      [`GET ${base}/threads/${first}`]: { body: a },
      [`POST ${base}/main/messages`]: async () => {
        await gate;
        shared[0] = { ...a, messages: [...a.messages, reply] };
        return { status: 201, body: reply };
      },
    });
    const { client, router } = open(`?thread=${first}`);
    const panel = await screen.findByRole("region", {
      name: `Main · ${first}`,
    });
    expect(within(panel).queryByText("Review queue")).toBeNull();
    const input = () => screen.getByRole("combobox", { name: "Reply to main" });
    const go = async (id: string) => {
      await userEvent.click(screen.getByRole("link", { name: new RegExp(id) }));
    };
    await userEvent.type(
      await screen.findByLabelText("Reply to main"),
      "Keep the index",
    );
    await go("Main · Review queue");
    await screen.findByRole("region", { name: `Main · ${second}` });
    expect(input()).toHaveProperty("value", "");
    await userEvent.type(input(), "Second draft");
    await go("Main · Review storage");
    await screen.findByRole("region", { name: `Main · ${first}` });
    expect(input()).toHaveProperty("value", "Keep the index");
    act(() => {
      client.setQueryData(keys.session(), {
        human: "ana",
        authenticated: true,
      });
    });
    await waitFor(() => {
      expect(input()).toHaveProperty("value", "");
    });
    await userEvent.type(input(), "Only Ana");
    act(() => {
      client.setQueryData(keys.session(), {
        human: "tanim",
        authenticated: true,
      });
    });
    await waitFor(() => {
      expect(input()).toHaveProperty("value", "Keep the index");
    });
    const later = direct(`m-${String(50)}`, "human:ana", "Review colors");
    act(() => {
      client.setQueryData(keys.mainThreads("demo"), {
        items: [later, ...shared],
        more: false,
      });
    });
    await screen.findByRole("link", { name: /Review colors/ });
    await userEvent.click(screen.getByRole("button", { name: "Send" }));
    expect(
      await screen.findByRole("button", { name: "Sending…" }),
    ).toHaveProperty("disabled", true);
    expect(screen.queryByText(`Saved ${third}`)).toBeNull();
    await go("Main · Review queue");
    await screen.findByRole("region", { name: `Main · ${second}` });
    release();
    await screen.findByRole("link", { name: /Keep the index/ });
    expect(input()).toHaveProperty("value", "Second draft");
    expect(router.state.location.href).toBe(
      `/p/demo/messages?thread=${second}`,
    );
    expect(calls.filter(({ method }) => method === "POST")).toMatchObject([
      {
        path: `${base}/main/messages`,
        body: {
          body: "Keep the index",
          expected_human: "tanim",
          reply_to: first,
        },
      },
    ]);
    await go("Message main");
    await userEvent.type(
      await screen.findByLabelText("Message main"),
      "Demo only",
    );
    await act(() => router.navigate({ href: "/p/other/messages?main=1" }));
    await waitFor(() => {
      expect(screen.getByLabelText("Message main")).toHaveProperty("value", "");
    });
  });

  it("uses a new key for another identical instruction and keeps the same agent's task feedback separate", async () => {
    const conversation = direct(first, "human:tanim", "Plan the cache");
    const task = thread(second, {
      task: "T-7",
      participants: ["human:tanim", "coordinator"],
      messages: [
        message(second, {
          sender: "coordinator",
          body: "Which storage engine?",
          task: "T-7",
        }),
      ],
    });
    let count = 0;
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${base}/main/status`]: {
        body: { ...ready, state: "queued", pending: 1 },
      },
      [`GET ${base}/messages`]: ({ search }) => ({
        body: {
          items: search.has("mine") ? [conversation, task] : [conversation],
          next: null,
        },
      }),
      [`POST ${base}/main/messages`]: () => {
        const saved = message(`m-${String(60 + count++)}`, {
          sender: "human:tanim",
          reply_to: first,
          thread: first,
          body: "Try again",
        });
        conversation.messages = [...conversation.messages, saved];
        return { status: 201, body: saved };
      },
      [`POST ${base}/feedback`]: {
        status: 201,
        body: message(third, { thread: second }),
      },
    });
    open(`?thread=${first}`);
    await screen.findByText(/Queued for main/);
    const input = await screen.findByLabelText("Reply to main");
    for (const id of [60, 61]) {
      await userEvent.type(input, "Try again{Enter}");
      await screen.findByText(`Saved m-${String(id)}`);
      await waitFor(() => {
        expect(input).toHaveProperty("value", "");
      });
    }
    const writes = calls.filter(({ method }) => method === "POST");
    expect(writes).toHaveLength(2);
    expect(writes[1]?.body).not.toEqual(writes[0]?.body);
    const list = within(screen.getByRole("list", { name: "Chats" }));
    await userEvent.click(
      list.getByRole("link", { name: /Which storage engine/ }),
    );
    await userEvent.type(
      await screen.findByLabelText("Reply"),
      "SQLite{Enter}",
    );
    await waitFor(() => {
      expect(
        calls.filter(({ path }) => path.endsWith("/feedback")),
      ).toMatchObject([{ body: { reply_to: second, body: "SQLite" } }]);
    });
  });

  it("explains unavailable main, offers explicit recovery, and never starts or resumes it", async () => {
    const calls = stubFetch({
      ...shellRoutes(["demo"]),
      [`GET ${base}/main/status`]: {
        body: {
          ...ready,
          state: "unavailable",
          agent: null,
          reason: "Personal mode",
        },
      },
    });
    const { client } = open("?main=1");
    await screen.findByText(/Main unavailable.*Personal mode/);
    expect(screen.queryByRole("combobox", { name: "Message main" })).toBeNull();
    for (const [state, reason] of [
      ["stopped", "Stopped by a person"],
      ["failed", "Sign in to your provider"],
    ] as const) {
      act(() => {
        client.setQueryData(keys.mainStatus("demo"), {
          ...ready,
          state,
          reason,
        });
      });
      await screen.findByText(new RegExp(reason));
      expect(
        screen
          .getByRole("link", { name: /new session in Agents/ })
          .getAttribute("href"),
      ).toBe("/p/demo/agents");
      expect(
        screen.getByRole("combobox", { name: "Message main" }),
      ).toBeTruthy();
    }
    act(() => {
      client.setQueryData(keys.session(), {
        human: null,
        authenticated: false,
      });
    });
    await screen.findByText(/Sign in with a human name/);
    expect(screen.queryByRole("button", { name: "Send" })).toBeNull();
    expect(calls.filter(({ method }) => method === "POST")).toEqual([]);
  });
});
