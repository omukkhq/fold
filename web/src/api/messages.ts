import { queryOptions } from "@tanstack/react-query";
import { api } from "./client";
import { keys } from "./keys";
import { unwrap } from "./result";
import { readPages, type Pages } from "./pages";
import type { components } from "./schema";

type Schemas = components["schemas"];

export type RecipientView = Schemas["RecipientView"];
export type MessageView = Schemas["MessageView"];
export type MessageAsk = Schemas["MessageAsk"];
export type MessageChoice = Schemas["MessageChoice"];
export type ThreadView = Schemas["ThreadView"];
export type MessageLines = Schemas["MessageLines"];
export type MainStatus = Schemas["MainStatus"];
export type MainMessageRequest = Schemas["MainMessageRequest"];

/** A human reply (`reply_to`) or feedback linked to a task. The daemon picks the recipients. */
export type NewMessage = { body: string } & (
  | { reply_to: string; task?: undefined }
  | { task: string; reply_to?: undefined }
);

const PAGE_SIZE = 200;
const MAX_PAGES = 5;

function readThreadPages(
  slug: string,
  filter: { mine: true } | { main: true } | { proposal: string },
  signal?: AbortSignal,
): Promise<Pages<ThreadView>> {
  return readPages(async (before) => {
    const page = await unwrap(
      api.GET("/api/v1/projects/{slug}/messages", {
        signal,
        params: {
          path: { slug },
          query: { ...filter, before, limit: PAGE_SIZE },
        },
      }),
    );
    return { items: page.items, next: page.next };
  }, MAX_PAGES);
}

/** Only threads concerning the signed-in human. The project shell uses this list for personal counts. */
export function listThreads(slug: string, signal?: AbortSignal) {
  return readThreadPages(slug, { mine: true }, signal);
}

/** Threads with a message linked to this proposal. */
export function listProposalThreads(
  slug: string,
  proposal: string,
  signal?: AbortSignal,
) {
  return readThreadPages(slug, { proposal }, signal);
}

/** Shared project conversations include threads started by another human. */
export const mainThreadsQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.mainThreads(slug),
    queryFn: ({ signal }) => readThreadPages(slug, { main: true }, signal),
    staleTime: Infinity,
  });

export const mainStatusQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.mainStatus(slug),
    queryFn: ({ signal }) =>
      unwrap<MainStatus>(
        api.GET("/api/v1/projects/{slug}/main/status", {
          signal,
          params: { path: { slug } },
        }),
      ),
    staleTime: Infinity,
  });

/** A receipt confirms storage, not that main started or answered. */
export function sendMainMessage(slug: string, body: MainMessageRequest) {
  return unwrap<MessageView>(
    api.POST("/api/v1/projects/{slug}/main/messages", {
      params: { path: { slug } },
      body,
    }),
  );
}

/**
 * Sends a human reply or feedback and answers with the stored message. The message changes no task state.
 * Rejects with the daemon's codes, such as `message_not_found` or `human_name_required`.
 */
export async function sendMessage(
  slug: string,
  input: NewMessage,
): Promise<MessageView> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/feedback", {
      params: { path: { slug } },
      body: input,
    }),
  );
}

/** What a human marks answered: the open asks of the thread that holds a message, every open ask linked to a task, or one ask, so another ask of its thread keeps waiting. */
export type AnsweredScope =
  | { thread: string; task?: undefined; ask?: undefined }
  | { task: string; thread?: undefined; ask?: undefined }
  | { ask: string; thread?: undefined; task?: undefined };

/**
 * Marks the open asks of a thread or a task answered without a reply, and answers with the ids it closed, none when nothing waited.
 * A worker's `AskUserQuestion` stays open, because its worker waits for a reply in the thread.
 */
export async function markAnswered(
  slug: string,
  scope: AnsweredScope,
): Promise<string[]> {
  const result = await unwrap(
    api.POST("/api/v1/projects/{slug}/asks/answered", {
      params: { path: { slug } },
      body: scope,
    }),
  );
  return result.answered;
}

/** Answers every question of the open ask `ask` in one reply, one answer per question in order; resolves with the reply once the daemon stored it. */
export async function answerAsk(
  slug: string,
  ask: string,
  answers: string[],
): Promise<MessageView> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/asks/{id}/answer", {
      params: { path: { slug, id: ask } },
      body: { answers },
    }),
  );
}

/**
 * Reopens an answered or closed ask, so it waits for a human again, and answers with its id.
 * Rejects with `ask_still_open` while the ask waits.
 */
export async function reopenAsk(slug: string, ask: string): Promise<string> {
  const result = await unwrap(
    api.POST("/api/v1/projects/{slug}/asks/{id}/reopen", {
      params: { path: { slug, id: ask } },
    }),
  );
  return result.reopened;
}

/** Marks the thread read for the signed-in human, their own recipient rows only, and answers with the ids it marked, none on a repeat. */
export async function markThreadRead(
  slug: string,
  thread: string,
): Promise<string[]> {
  const result = await unwrap(
    api.POST("/api/v1/projects/{slug}/threads/{id}/read", {
      params: { path: { slug, id: thread } },
    }),
  );
  return result.read;
}
