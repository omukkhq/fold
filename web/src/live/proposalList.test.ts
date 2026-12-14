import {
  InfiniteQueryObserver,
  QueryClient,
  type InfiniteData,
} from "@tanstack/react-query";
import { afterEach, describe, expect, it, vi } from "vitest";
import { keys } from "@/api/keys";
import type { ProposalList } from "@/api/proposals";
import { proposalListQuery } from "@/api/queries";
import { mergePages } from "@/features/proposals/pages";
import { stubFetch } from "@/test/stubFetch";
import { proposalSummary } from "@/test/proposals";
import { applyEvent } from "./apply";
import { isEventEnvelope, type EventEnvelope } from "./envelope";

const slug = "demo";
const P = `/api/v1/projects/${slug}/proposals`;

function event(type: string, proposal: string): EventEnvelope {
  const frame: unknown = {
    kind: "event",
    seq: 9,
    type,
    actor: "review/quality",
    task: "T-3",
    proposal,
    workspace: null,
    revision: null,
    data: {},
    created_at: 1_760_000_000_000,
  };
  if (!isEventEnvelope(frame)) throw new Error("not a frame");
  return frame;
}

function listed(id: string, title: string) {
  return {
    ...proposalSummary(id, { title }),
    conflicted_reason: null,
    lane: null,
    queue: null,
    waits_for: null,
  };
}

let stop: (() => void) | undefined;

afterEach(() => {
  vi.unstubAllGlobals();
  stop?.();
  stop = undefined;
});

describe("the paged proposal list and the event stream", () => {
  it("sits under the proposals prefix that the stream refreshes", () => {
    const client = new QueryClient();
    client.setQueryData(keys.proposalList(slug), { pages: [], pageParams: [] });
    applyEvent(client, slug, event("proposal.opened", "P-4"));
    expect(client.getQueryState(keys.proposalList(slug))?.isInvalidated).toBe(
      true,
    );
  });

  it("reads every loaded page again after an event, through the live read rule, without polling", async () => {
    const client = new QueryClient();
    let title = "before";
    const calls = stubFetch({
      [`GET ${P}`]: () => ({
        body: {
          proposals: [listed("P-9", title)],
          waiting_for_you: [],
          next_cursor: "P-9",
        },
      }),
    });
    const observer = new InfiniteQueryObserver(client, proposalListQuery(slug));
    stop = observer.subscribe(() => undefined);
    await expect
      .poll(() => client.getQueryData(keys.proposalList(slug)))
      .toBeDefined();

    title = "after";
    applyEvent(client, slug, event("proposal.version_added", "P-9"));
    await expect
      .poll(() => {
        const data = client.getQueryData<InfiniteData<ProposalList>>(
          keys.proposalList(slug),
        );
        return data === undefined
          ? null
          : mergePages(data.pages).map((p) => p.title);
      })
      .toEqual(["after"]);
    expect(calls.length).toBeGreaterThanOrEqual(2);
  });

  it("reads each loaded page again with the cursor of the page read just before it, so a proposal that ended meanwhile leaves no gap and no second row", async () => {
    const client = new QueryClient();
    const limit = 2;
    let open = ["P-10"];
    // Ended proposals, the one that ended last first.
    let ended = ["P-8", "P-3", "P-7", "P-2", "P-1"];
    const byNumber = (ids: string[]) =>
      ids
        .map((id) => listed(id, id))
        .sort((a, b) => Number(a.id.slice(2)) - Number(b.id.slice(2)));
    const calls = stubFetch({
      [`GET ${P}`]: ({ search }) => {
        const cursor = search.get("cursor");
        const start = cursor === null ? 0 : ended.indexOf(cursor) + 1;
        const page = ended.slice(start, start + limit);
        const more = start + limit < ended.length;
        return {
          body: {
            proposals: byNumber([...(cursor === null ? open : []), ...page]),
            waiting_for_you: [],
            ...(more ? { next_cursor: page.at(-1) } : {}),
          },
        };
      },
    });
    const cursors = () => calls.map((call) => call.search.get("cursor"));
    const observer = new InfiniteQueryObserver(client, proposalListQuery(slug));
    stop = observer.subscribe(() => undefined);
    const ids = () => {
      const data = client.getQueryData<InfiniteData<ProposalList>>(
        keys.proposalList(slug),
      );
      return data === undefined
        ? null
        : mergePages(data.pages).map((p) => p.id);
    };
    await expect.poll(ids).toEqual(["P-10", "P-8", "P-3"]);
    await observer.fetchNextPage();
    expect(ids()).toEqual(["P-10", "P-8", "P-7", "P-3", "P-2"]);
    expect(cursors()).toEqual([null, "P-3"]);

    open = [];
    ended = ["P-10", ...ended];
    applyEvent(client, slug, event("proposal.closed", "P-10"));
    await expect.poll(() => calls.length).toBe(4);
    await expect.poll(ids).toEqual(["P-10", "P-8", "P-7", "P-3"]);
    expect(cursors().slice(2)).toEqual([null, "P-8"]);
    expect(observer.getCurrentResult().hasNextPage).toBe(true);
  });
});
