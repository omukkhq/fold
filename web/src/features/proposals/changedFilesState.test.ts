// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { createElement, type ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ChangeRange } from "@/api/proposals";
import { proposalChangesQuery } from "@/api/queries";
import { comparedFile, comparison } from "@/test/diff";
import { useChangedFiles, useProposalFiles } from "./changedFilesState";

const KEY = "fold.viewed.demo.P-3.base..v1";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  window.localStorage.clear();
});

describe("the reader's state of a change's file tree", () => {
  it("keeps the viewed marks in this browser and starts with every folder open", () => {
    window.localStorage.setItem(KEY, JSON.stringify(["src/a.ts"]));
    const { result } = renderHook(() => useChangedFiles(KEY, null));
    expect([...result.current.viewed]).toEqual(["src/a.ts"]);
    expect(result.current.closed.size).toBe(0);
    expect(result.current.filter).toBe("");

    act(() => {
      result.current.toggleViewed("src/b.ts");
      result.current.setFilter("b");
      result.current.setClosed(() => new Set(["src"]));
    });

    expect([...result.current.viewed].sort()).toEqual(["src/a.ts", "src/b.ts"]);
    expect(window.localStorage.getItem(KEY)).toBe('["src/a.ts","src/b.ts"]');
    expect(result.current.filter).toBe("b");
    expect([...result.current.closed]).toEqual(["src"]);
  });

  it("keeps the marks on screen when the browser gives no storage", () => {
    vi.spyOn(window, "localStorage", "get").mockImplementation(() => {
      throw new Error("blocked");
    });
    const { result } = renderHook(() => useChangedFiles(KEY, null));
    expect(result.current.viewed.size).toBe(0);

    act(() => {
      result.current.toggleViewed("src/a.ts");
    });

    expect([...result.current.viewed]).toEqual(["src/a.ts"]);
  });

  it("marks the file the screen opens, and keeps a file unchecked while it stays open", () => {
    const { result, rerender } = renderHook(
      ({ shown }: { shown: string | null }) => useChangedFiles(KEY, shown),
      { initialProps: { shown: "src/a.ts" } },
    );
    expect([...result.current.viewed]).toEqual(["src/a.ts"]);
    expect(window.localStorage.getItem(KEY)).toBe('["src/a.ts"]');

    act(() => {
      result.current.toggleViewed("src/a.ts");
    });
    rerender({ shown: "src/a.ts" });
    expect(result.current.viewed.size).toBe(0);
    expect(window.localStorage.getItem(KEY)).toBe("[]");

    rerender({ shown: "src/b.ts" });
    expect([...result.current.viewed]).toEqual(["src/b.ts"]);
    rerender({ shown: "src/a.ts" });
    expect([...result.current.viewed].sort()).toEqual(["src/a.ts", "src/b.ts"]);
    expect(window.localStorage.getItem(KEY)).toBe('["src/a.ts","src/b.ts"]');
  });

  it("marks the open file again when the reader selects it", () => {
    const { result } = renderHook(() => useChangedFiles(KEY, "src/a.ts"));
    act(() => {
      result.current.toggleViewed("src/a.ts");
    });
    expect(result.current.viewed.size).toBe(0);
    act(() => {
      result.current.selectFile("src/a.ts");
    });
    expect([...result.current.viewed]).toEqual(["src/a.ts"]);
  });
});

describe("the viewed marks of a proposal", () => {
  const MARKS = "fold.viewed.demo.P-3";
  const stored = (): unknown =>
    JSON.parse(window.localStorage.getItem(MARKS) ?? "null");

  /** A client that already holds the comparisons, which never change for a range. */
  function client(): QueryClient {
    const queries = new QueryClient();
    const put = (
      range: ChangeRange,
      ...files: Parameters<typeof comparison>[0]
    ) => {
      queries.setQueryData(
        proposalChangesQuery("demo", "P-3", range).queryKey,
        comparison([...files]),
      );
    };
    put({ version: 2, since: 1 }, comparedFile("changed.ts", "modified"));
    put({ version: 3, since: 1 }, comparedFile("changed.ts", "modified"));
    put(
      { version: 4, since: 1 },
      comparedFile("gone.ts", "deleted", { new_hash: null }),
    );
    return queries;
  }

  function read(
    range: ChangeRange,
    shown: string | null = null,
    versions = [1, 2, 3],
  ) {
    const queries = client();
    return renderHook(
      () => useProposalFiles("demo", "P-3", versions, range, shown),
      {
        wrapper: ({ children }: { children: ReactNode }) =>
          createElement(QueryClientProvider, { client: queries }, children),
      },
    );
  }

  /** What the reader does on `range`, then leaves. */
  function view(range: ChangeRange, ...paths: string[]): void {
    const { result, unmount } = read(range);
    for (const path of paths) {
      act(() => {
        result.current.toggleViewed(path);
      });
    }
    unmount();
  }

  it("shows a mark of the full v1 view in the change since v1 and in the full view of v2", () => {
    view({ version: 1, since: null }, "same.ts", "changed.ts");
    for (const since of [1, null]) {
      const { result, unmount } = read({ version: 2, since });
      expect([...result.current.viewed]).toEqual(["same.ts"]);
      expect([...result.current.changedSince]).toEqual([["changed.ts", 1]]);
      unmount();
    }
    const v3 = read({ version: 3, since: null });
    expect([...v3.result.current.viewed]).toEqual(["same.ts"]);
    expect(stored()).toEqual({ "same.ts": [1], "changed.ts": [1] });
  });

  it("shows a mark of a change since an earlier version in the full view", () => {
    view({ version: 2, since: 1 }, "changed.ts");
    const { result } = read({ version: 2, since: null });
    expect([...result.current.viewed]).toEqual(["changed.ts"]);
    expect(result.current.changedSince.size).toBe(0);
  });

  it("marks the changed file the screen opens as viewed on the shown version", () => {
    view({ version: 1, since: null }, "changed.ts");
    const { result } = read({ version: 2, since: null }, "changed.ts");
    expect([...result.current.viewed]).toEqual(["changed.ts"]);
    expect(result.current.changedSince.size).toBe(0);
    expect(stored()).toEqual({ "changed.ts": [1, 2] });
  });

  it("drops the stored mark of a file the shown version deleted", () => {
    window.localStorage.setItem(MARKS, '{"gone.ts":[1],"same.ts":[1]}');
    const { result } = read({ version: 4, since: null }, null, [1, 4]);
    expect([...result.current.viewed]).toEqual(["same.ts"]);
    expect(result.current.changedSince.size).toBe(0);
    expect(stored()).toEqual({ "same.ts": [1] });
  });

  it("starts without marks from the old keys", () => {
    window.localStorage.setItem("fold.viewed.demo.P-3.base..v1", '["same.ts"]');
    window.localStorage.setItem(MARKS, '["same.ts"]');
    const { result } = read({ version: 2, since: null });
    expect(result.current.viewed.size).toBe(0);
    expect(result.current.changedSince.size).toBe(0);
  });

  it("shows no mark while a comparison cannot be read", async () => {
    window.localStorage.setItem(MARKS, '{"a.ts":[2]}');
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response("{}", { status: 500 }),
    );
    const queries = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    });
    const { result } = renderHook(
      () =>
        useProposalFiles(
          "demo",
          "P-3",
          [1, 2, 3],
          { version: 3, since: null },
          null,
        ),
      {
        wrapper: ({ children }: { children: ReactNode }) =>
          createElement(QueryClientProvider, { client: queries }, children),
      },
    );
    await waitFor(() => {
      expect(queries.isFetching()).toBe(0);
    });
    expect(result.current.viewed.size).toBe(0);
    expect(stored()).toEqual({ "a.ts": [2] });
  });
});
