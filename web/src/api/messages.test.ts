import { QueryClient } from "@tanstack/react-query";
import { afterEach, describe, expect, it, vi } from "vitest";
import { errorReply, stubFetch } from "../test/stubFetch";
import { isApiError } from "./errors";
import {
  listProposalThreads,
  listThreads,
  mainThreadsQuery,
  markAnswered,
  markThreadRead,
  reopenAsk,
  sendMainMessage,
  sendMessage,
} from "./messages";

afterEach(() => {
  vi.unstubAllGlobals();
});

const thread = (id: string) => ({ id, messages: [], awaiting_human: false });

describe("listThreads", () => {
  it("follows the cursor of each page to the last", async () => {
    const calls = stubFetch({
      "GET /api/v1/projects/demo/messages": (request) =>
        request.search.get("before") === "m-40"
          ? { body: { items: [thread("m-30")], next: null } }
          : { body: { items: [thread("m-50")], next: "m-40" } },
    });
    const { items, more } = await listThreads("demo");
    expect(items.map((t) => t.id)).toEqual(["m-50", "m-30"]);
    expect(more).toBe(false);
    expect(calls[0]?.search.get("limit")).toBe("200");
    expect(calls[0]?.search.get("mine")).toBe("true");
  });
});

describe("shared main conversations", () => {
  it("includes other people's threads on every page, without changing the personal inbox", async () => {
    const calls = stubFetch({
      "GET /api/v1/projects/demo/messages": ({ search }) => ({
        body: search.has("mine")
          ? { items: [], next: null }
          : search.has("before")
            ? { items: [thread("m-2")], next: null }
            : { items: [thread("m-3")], next: "m-3" },
      }),
    });
    const client = new QueryClient();
    const shared = await client.query(mainThreadsQuery("demo"));
    expect(shared.items.map((t) => t.id)).toEqual(["m-3", "m-2"]);
    expect((await listThreads("demo")).items).toEqual([]);
    expect(
      calls.map(({ search }) => [search.get("main"), search.get("mine")]),
    ).toEqual([
      ["true", null],
      ["true", null],
      [null, "true"],
    ]);
  });

  it("keeps a replay's original receipt and surfaces a conflicting reuse", async () => {
    const request = { submission_id: "one", body: "Ready?", reply_to: "m-2" };
    const calls = stubFetch({
      "POST /api/v1/projects/demo/main/messages": {
        body: { id: "m-5", thread: "m-2" },
      },
    });
    const receipt = await sendMainMessage("demo", request);
    expect(receipt.id).toBe("m-5");
    expect(receipt.thread).toBe("m-2");
    expect(calls[0]?.body).toEqual(request);
    stubFetch({
      "POST /api/v1/projects/demo/main/messages": errorReply(
        409,
        "main_message_conflict",
      ),
    });
    await expect(
      sendMainMessage("demo", { ...request, body: "Changed" }),
    ).rejects.toSatisfy((e: unknown) => isApiError(e, "main_message_conflict"));
  });
});

describe("listProposalThreads", () => {
  it("reads every page of the threads linked to the proposal", async () => {
    const calls = stubFetch({
      "GET /api/v1/projects/demo/messages": (request) =>
        request.search.get("before") === "m-40"
          ? { body: { items: [thread("m-30")], next: null } }
          : { body: { items: [thread("m-50")], next: "m-40" } },
    });
    const { items } = await listProposalThreads("demo", "P-4");
    expect(items.map((t) => t.id)).toEqual(["m-50", "m-30"]);
    expect(calls[0]?.search.get("proposal")).toBe("P-4");
    expect(calls[0]?.search.has("mine")).toBe(false);
  });
});

describe("sendMessage", () => {
  it("posts a reply and answers with the stored message", async () => {
    const calls = stubFetch({
      "POST /api/v1/projects/demo/feedback": {
        status: 201,
        body: { id: "m-32", thread: "m-31" },
      },
    });
    const sent = await sendMessage("demo", { reply_to: "m-31", body: "ok" });
    expect(sent.thread).toBe("m-31");
    expect(calls[0]?.body).toEqual({ reply_to: "m-31", body: "ok" });
  });

  it("posts feedback linked to a task", async () => {
    const calls = stubFetch({
      "POST /api/v1/projects/demo/feedback": {
        status: 201,
        body: { id: "m-33", thread: "m-33" },
      },
    });
    await sendMessage("demo", { task: "T-12", body: "check" });
    expect(calls[0]?.body).toEqual({ task: "T-12", body: "check" });
  });

  it("rejects with the daemon's code for an unknown message", async () => {
    stubFetch({
      "POST /api/v1/projects/demo/feedback": errorReply(
        404,
        "message_not_found",
      ),
    });
    await expect(
      sendMessage("demo", { reply_to: "m-9", body: "x" }),
    ).rejects.toSatisfy((e: unknown) => isApiError(e, "message_not_found"));
  });
});

describe("markAnswered", () => {
  it("posts the thread or the task and answers with the closed asks", async () => {
    const calls = stubFetch({
      "POST /api/v1/projects/demo/asks/answered": {
        body: { answered: ["m-3", "m-4"] },
      },
    });
    await expect(markAnswered("demo", { thread: "m-4" })).resolves.toEqual([
      "m-3",
      "m-4",
    ]);
    await markAnswered("demo", { task: "T-2" });
    expect(calls.map((call) => call.body)).toEqual([
      { thread: "m-4" },
      { task: "T-2" },
    ]);
  });

  it("rejects with the daemon's code for an unknown task", async () => {
    stubFetch({
      "POST /api/v1/projects/demo/asks/answered": errorReply(
        404,
        "task_not_found",
      ),
    });
    await expect(markAnswered("demo", { task: "T-9" })).rejects.toSatisfy(
      (e: unknown) => isApiError(e, "task_not_found"),
    );
  });
});

describe("reopenAsk", () => {
  it("posts to the ask and answers with the reopened id", async () => {
    const calls = stubFetch({
      "POST /api/v1/projects/demo/asks/m-4/reopen": {
        body: { reopened: "m-4" },
      },
    });
    await expect(reopenAsk("demo", "m-4")).resolves.toBe("m-4");
    expect(calls).toHaveLength(1);
  });

  it("rejects with ask_still_open while the ask waits", async () => {
    stubFetch({
      "POST /api/v1/projects/demo/asks/m-4/reopen": errorReply(
        409,
        "ask_still_open",
      ),
    });
    await expect(reopenAsk("demo", "m-4")).rejects.toSatisfy((e: unknown) =>
      isApiError(e, "ask_still_open"),
    );
  });
});

describe("markThreadRead", () => {
  it("posts to the thread and answers with the ids it marked", async () => {
    const calls = stubFetch({
      "POST /api/v1/projects/demo/threads/m-4/read": {
        body: { read: ["m-4", "m-6"] },
      },
    });
    await expect(markThreadRead("demo", "m-4")).resolves.toEqual([
      "m-4",
      "m-6",
    ]);
    expect(calls).toHaveLength(1);
  });

  it("rejects with the daemon's code for an unknown thread", async () => {
    stubFetch({
      "POST /api/v1/projects/demo/threads/m-9/read": errorReply(
        404,
        "message_not_found",
      ),
    });
    await expect(markThreadRead("demo", "m-9")).rejects.toSatisfy(
      (e: unknown) => isApiError(e, "message_not_found"),
    );
  });
});
