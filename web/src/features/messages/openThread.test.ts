import { describe, expect, it } from "vitest";
import { ApiError } from "@/api/errors";
import { message, recipient, thread } from "@/test/messages";
import { groupChats } from "./chats";
import {
  chatAnchor,
  isMissingThread,
  missingChatTitle,
  openChat,
  pinChat,
  pinnedKey,
  visibleChats,
} from "./openThread";

const a = thread("m-1", {
  participants: ["frontend"],
  last_at: 30,
  messages: [message("m-1", { sender: "frontend", sent_at: 30 })],
});
const b = thread("m-2", {
  participants: ["frontend"],
  last_at: 20,
  messages: [
    message("m-2", { sender: "frontend", sent_at: 10 }),
    message("m-5", { sender: "frontend", sent_at: 20 }),
  ],
});
const c = thread("m-3", {
  participants: ["backend"],
  last_at: 10,
  messages: [message("m-3", { sender: "backend", sent_at: 5 })],
});
const all = [a, b, c];
const chats = groupChats(all);

describe("visibleChats", () => {
  it("keeps every chat with a kept thread, with all of its threads", () => {
    const kept = visibleChats(chats, [b]);
    expect(kept.map((chat) => chat.key)).toEqual(["frontend"]);
    expect(kept[0]?.threads).toHaveLength(2);
  });
});

describe("openChat", () => {
  it("opens the newest visible chat when the address names none", () => {
    expect(openChat(all, chats, chats, {})).toEqual({
      kind: "listed",
      chat: chats[0],
    });
    expect(openChat([], [], [], {})).toEqual({ kind: "listed", chat: null });
  });

  it("opens a chat by its key, or the chat that holds a linked thread or message", () => {
    const open = (requested: { chat?: string; thread?: string }) => {
      const target = openChat(all, chats, chats, requested);
      return target.kind === "listed" ? target.chat?.key : target.kind;
    };
    expect(open({ chat: "backend" })).toBe("backend");
    expect(open({ thread: "m-3" })).toBe("backend");
    expect(open({ thread: "m-5" })).toBe("frontend");
    expect(open({ chat: "backend", thread: "m-5" })).toBe("frontend");
  });

  it("shows a chat key that no listed chat has as missing, never another chat", () => {
    expect(openChat(all, chats, chats, { chat: "nobody" })).toEqual({
      kind: "missing",
      key: "nobody",
    });
    expect(openChat([], [], [], { chat: "nobody" }).kind).toBe("missing");
    expect(missingChatTitle("nobody")).toBe("No chat with @nobody");
  });

  it("falls back to the first visible chat when the filters hide the requested one", () => {
    const shown = visibleChats(chats, [a]);
    const target = openChat(all, chats, shown, { thread: "m-3" });
    expect(target.kind === "listed" ? target.chat?.key : null).toBe("frontend");
  });

  it("reads a requested thread the listing does not hold on its own", () => {
    expect(openChat(all, chats, chats, { thread: "m-900" })).toEqual({
      kind: "unlisted",
      id: "m-900",
    });
  });
});

describe("chatAnchor", () => {
  const ask = thread("m-10", {
    awaiting_human: true,
    participants: ["frontend", "human:tanim"],
    last_at: 40,
    messages: [
      message("m-10", { sender: "frontend", sent_at: 35 }),
      message("m-11", {
        sender: "frontend",
        recipients: [recipient("human:tanim")],
        choices: [{ label: "Yes", description: null }],
        sent_at: 38,
      }),
      message("m-12", { sender: "frontend", sent_at: 40 }),
    ],
  });
  const [chat] = groupChats([a, b, ask]);
  if (!chat) throw new Error("no chat");
  const open = new Set(["m-11"]);
  const none = new Set<string>();

  it("opens at the newest message without a link or with a link outside the chat", () => {
    expect(chatAnchor(chat, undefined, open)).toBe("m-12");
    expect(chatAnchor(chat, "m-3", open)).toBe("m-12");
    expect(chatAnchor({ ...chat, threads: [] }, undefined, none)).toBeNull();
  });

  it("opens at a linked message", () => {
    expect(chatAnchor(chat, "m-5", open)).toBe("m-5");
  });

  it("opens a linked thread at its set that waits for you, else at its newest message", () => {
    expect(chatAnchor(chat, "m-10", open)).toBe("m-11");
    expect(chatAnchor(chat, "m-10", none)).toBe("m-12");
    expect(chatAnchor(chat, "m-2", open)).toBe("m-5");
    const empty = thread("m-20", { participants: ["frontend"] });
    const [lone] = groupChats([empty]);
    if (!lone) throw new Error("no chat");
    expect(chatAnchor(lone, "m-20", none)).toBeNull();
  });
});

describe("isMissingThread", () => {
  it("reads an unknown and a malformed message id as missing, and nothing else", () => {
    expect(isMissingThread(new ApiError("message_not_found", ""))).toBe(true);
    expect(isMissingThread(new ApiError("invalid_id", ""))).toBe(true);
    expect(isMissingThread(new ApiError("project_unavailable", ""))).toBe(
      false,
    );
    expect(isMissingThread(null)).toBe(false);
  });
});

describe("pinChat, pinnedKey and the held chat of openChat", () => {
  const docs = thread("m-9", {
    participants: ["docs"],
    last_at: 99,
    messages: [message("m-9", { sender: "docs", sent_at: 99 })],
  });
  const newer = groupChats([docs, ...all]);
  const keyOf = (target: ReturnType<typeof openChat>) =>
    target.kind === "listed" ? target.chat?.key : target.kind;

  it("pins the chat that opened, and returns the same pin while it stays", () => {
    expect(pinChat(null, "s", null)).toBeNull();
    const pin = pinChat(null, "s", chats[0] ?? null);
    expect(pin).toEqual({ scope: "s", key: "frontend" });
    expect(pinChat(pin, "s", chats[0] ?? null)).toBe(pin);
    expect(pinChat(pin, "s", chats[1] ?? null)).toEqual({
      scope: "s",
      key: "backend",
    });
    expect(pinChat(pin, "other", chats[0] ?? null)).toEqual({
      scope: "other",
      key: "frontend",
    });
  });

  it("reads the pin only in its own scope", () => {
    const pin = pinChat(null, "s", chats[0] ?? null);
    expect(pinnedKey(pin, "s")).toBe("frontend");
    expect(pinnedKey(pin, "other")).toBeNull();
    expect(pinnedKey(null, "s")).toBeNull();
  });

  it("falls back to the held chat, not the newest, while the address names no visible chat", () => {
    expect(keyOf(openChat(all, newer, newer, {}, "frontend"))).toBe("frontend");
    expect(keyOf(openChat(all, newer, newer, {}, null))).toBe("docs");
    expect(
      keyOf(openChat(all, newer, newer, { chat: "backend" }, "frontend")),
    ).toBe("backend");
    expect(
      keyOf(
        openChat(
          all,
          newer,
          newer.filter((c) => c.key !== "backend"),
          { chat: "backend" },
          "frontend",
        ),
      ),
    ).toBe("frontend");
  });

  it("falls back to the newest visible chat when the held chat is hidden or unknown", () => {
    const visible = newer.filter((c) => c.key !== "frontend");
    expect(keyOf(openChat(all, newer, visible, {}, "frontend"))).toBe("docs");
    expect(keyOf(openChat(all, newer, visible, {}, "nobody"))).toBe("docs");
  });
});
