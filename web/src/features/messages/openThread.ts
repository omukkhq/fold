import { isApiError } from "@/api/errors";
import type { ThreadView } from "@/api/messages";
import {
  chatByKey,
  chatHolding,
  newestMessage,
  threadIn,
  type AgentChat,
} from "./chats";
import { atName } from "@/people/names";
import { findThread } from "./filters";
import { chatSets } from "./sets";

/** The chat pane's content: a chat of the listing, a thread read on its own because the listing did not reach it, or a chat key that no listed chat has. */
export type OpenChat =
  | { kind: "listed"; chat: AgentChat | null }
  | { kind: "unlisted"; id: string }
  | { kind: "missing"; key: string };

/** The visible chats: every chat with a thread that the filters and the search keep, with all of its threads. */
export function visibleChats(
  chats: readonly AgentChat[],
  visible: readonly ThreadView[],
): AgentChat[] {
  const ids = new Set(visible.map((t) => t.id));
  return chats.filter((c) => c.threads.some((t) => ids.has(t.id)));
}

/** The chat the pane showed, kept while the address and the filters stay the same. `scope` is that address, so a new one starts again. */
export interface ChatPin {
  scope: string;
  key: string;
}

/** The key of the chat a pane falls back to when the address names no visible chat: the pinned chat of this `scope`. */
export function pinnedKey(pin: ChatPin | null, scope: string): string | null {
  return pin?.scope === scope ? pin.key : null;
}

/** The pin after the pane showed `opened`: the same pin while it names that chat in that scope, so a render that changes nothing changes no state. */
export function pinChat(
  pin: ChatPin | null,
  scope: string,
  opened: AgentChat | null,
): ChatPin | null {
  if (opened === null) return null;
  return pin?.scope === scope && pin.key === opened.key
    ? pin
    : { scope, key: opened.key };
}

/**
 * A linked thread or message opens the chat that holds it; a chat key opens that chat; with neither, the newest visible chat opens.
 * A requested thread that no listed thread holds is read directly, and a requested chat that no listed chat has is missing: opening another chat instead would show another conversation under the requested address.
 * A chat that the filters hide, or an address with no chat, falls back to `held`, the chat the pane showed before, while it is visible, else to the newest visible chat. A message in another chat so never moves the pane.
 */
export function openChat(
  all: ThreadView[],
  chats: readonly AgentChat[],
  visible: readonly AgentChat[],
  requested: { chat?: string; thread?: string },
  held: string | null = null,
): OpenChat {
  const { chat, thread } = requested;
  if (thread !== undefined && findThread(all, thread) === null) {
    return { kind: "unlisted", id: thread };
  }
  const wanted =
    thread === undefined ? chatByKey(chats, chat) : chatHolding(chats, thread);
  if (chat !== undefined && thread === undefined && wanted === null) {
    return { kind: "missing", key: chat };
  }
  const shown =
    visible.find((c) => c.key === wanted?.key) ??
    visible.find((c) => c.key === held);
  return { kind: "listed", chat: shown ?? visible[0] ?? null };
}

/**
 * The message the chat opens at. A link to a message opens at it; a link to a thread opens at its oldest set that waits for the signed-in human, else at its newest message; otherwise the chat opens at its newest message. `open` holds the asks that wait for them.
 * A thread's id is also the id of its first message, so such a link reads as a link to the thread.
 */
export function chatAnchor(
  chat: AgentChat,
  link: string | undefined,
  open: ReadonlySet<string>,
): string | null {
  const thread = threadIn(chat, link);
  if (thread === null || link === undefined) {
    return newestMessage(chat)?.id ?? null;
  }
  if (thread.id !== link) return link;
  const own: AgentChat = { ...chat, threads: [thread] };
  return (
    chatSets(own, open)[0]?.message.id ?? thread.messages.at(-1)?.id ?? null
  );
}

/** A malformed id names no message either, so it reads as missing rather than as a daemon failure. */
export function isMissingThread(error: unknown): boolean {
  return (
    isApiError(error, "message_not_found") || isApiError(error, "invalid_id")
  );
}

/** The title of the missing state of a chat key that no listed chat has: `No chat with @frontend`. */
export function missingChatTitle(key: string): string {
  return `No chat with ${atName(key)}`;
}
