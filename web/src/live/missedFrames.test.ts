import { QueryClient, QueryObserver } from "@tanstack/react-query";
import { describe, expect, it, vi } from "vitest";
import { keys } from "../api/keys";
import { applyEvent } from "./apply";
import { invalidateMissedReads } from "./missedFrames";

const slug = "demo";

/** Applies a snapshot to a cache that holds `reads` for the project and for another one, and tells which of each were marked to read again. */
function afterSnapshot(
  reads: (slug: string) => readonly (readonly unknown[])[],
) {
  const client = new QueryClient();
  for (const key of [...reads(slug), ...reads("other")]) {
    client.setQueryData(key, []);
  }
  applyEvent(client, slug, { kind: "snapshot", seq: 3, workspaces: [] });
  const stale = (project: string) =>
    reads(project).map((key) => client.getQueryState(key)?.isInvalidated);
  return { here: stale(slug), elsewhere: stale("other") };
}

describe("a snapshot after a reconnect", () => {
  it.each([
    ["needs_you_changed", (s: string) => [keys.needsYou(s)]],
    ["worker_queue_changed", (s: string) => [keys.workers(s)]],
    ["direct_change_queue_changed", (s: string) => [keys.waitingChanges(s)]],
    [
      "workspace_changed, for a stall",
      (s: string) => [keys.needsYou(s), keys.board(s), keys.agents(s)],
    ],
    [
      "agent_presence_changed",
      (s: string) => [
        keys.agents(s),
        keys.agentBar(s),
        keys.taskReaders(s, "T-1"),
      ],
    ],
    [
      "worker_output",
      (s: string) => [
        keys.agents(s),
        keys.workers(s),
        keys.needsYou(s),
        keys.projectCost(s, "week", 1),
        keys.taskCost(s, "T-1"),
      ],
    ],
    [
      "message_pushed",
      (s: string) => [
        keys.messages(s),
        keys.messagesThread(s, "m-1"),
        keys.messagesThread(s, "m-2"),
      ],
    ],
  ])("reads again what a lost %s frame leaves stale", (_kind, reads) => {
    const { here, elsewhere } = afterSnapshot(reads);
    expect(here).toEqual(reads(slug).map(() => true));
    expect(elsewhere).toEqual(reads(slug).map(() => false));
  });

  it("leaves alone the reads that only stored events change, and the host's lists", () => {
    const reads = (s: string) => [
      keys.proposals(s),
      keys.task(s, "T-1"),
      keys.requestThread(s, "RQ-4", "m-1"),
      keys.proposalThreads(s, "P-3"),
      keys.taskMessages(s, "T-1"),
      keys.workerQuestions(s),
      keys.workspaces(s),
    ];
    expect(afterSnapshot(reads).here).toEqual(reads(slug).map(() => false));
    const client = new QueryClient();
    client.setQueryData(keys.projects(), []);
    invalidateMissedReads(client, slug);
    expect(client.getQueryState(keys.projects())?.isInvalidated).toBe(false);
  });

  it("reads again the same message reads as a message_pushed frame, for every thread", () => {
    // An answer without threads proves nothing, so the frame reads it again.
    const reads = [
      keys.messages(slug),
      keys.messagesThread(slug, "m-1"),
      keys.requestThread(slug, "RQ-4", "m-1"),
      keys.proposalThreads(slug, "P-3"),
      keys.taskMessages(slug, "T-1"),
    ];
    const marked = (apply: (client: QueryClient) => void) => {
      const client = new QueryClient();
      for (const key of reads) client.setQueryData(key, []);
      apply(client);
      return reads.map((key) => client.getQueryState(key)?.isInvalidated);
    };
    const pushed = marked((client) => {
      applyEvent(client, slug, {
        kind: "message_pushed",
        message: "m-1",
        thread: "m-1",
        agent: "backend",
      });
    });
    expect(pushed).toEqual([true, true, false, false, false]);
    expect(
      marked((client) => {
        invalidateMissedReads(client, slug);
      }),
    ).toEqual(pushed);
  });

  it("reads once a query that several frame kinds name", async () => {
    const client = new QueryClient();
    let reads = 0;
    const off = new QueryObserver(client, {
      queryKey: keys.needsYou(slug),
      queryFn: () => Promise.resolve((reads += 1)),
      staleTime: Infinity,
    }).subscribe(() => undefined);
    await vi.waitFor(() => {
      expect(client.isFetching()).toBe(0);
    });
    invalidateMissedReads(client, slug);
    await vi.waitFor(() => {
      expect(reads).toBe(2);
      expect(client.isFetching()).toBe(0);
    });
    expect(client.getQueryState(keys.needsYou(slug))?.isInvalidated).toBe(
      false,
    );
    off();
  });
});
