import { afterEach, describe, expect, it, vi } from "vitest";
import { errorReply, stubFetch } from "../test/stubFetch";
import { isApiError } from "./errors";
import {
  listProposalThreads,
  listThreads,
  markAnswered,
  markThreadRead,
  reopenAsk,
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
