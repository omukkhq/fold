import { describe, expect, it } from "vitest";
import type { WaitingWorkspace } from "@/api/workspaces";
import { segmentsText } from "@/people/segments";
import { folderSummary, waitingEntries } from "./waiting";

const NOW = new Date(2026, 11, 4, 15, 0, 0).getTime();
const AT = new Date(2026, 11, 4, 14, 6, 0).getTime();

function workspace(fields: Partial<WaitingWorkspace>): WaitingWorkspace {
  return {
    id: "ws-9",
    base: "r17",
    kind: "task",
    owner: "web-worker",
    state: "active",
    task: "T-12",
    task_title: "Add the board filter",
    checkpoint: null,
    changesets: [],
    direct_integration: null,
    ...fields,
  };
}

const main = (changesets: WaitingWorkspace["changesets"]) =>
  workspace({
    id: "ws-1",
    kind: "main",
    owner: "main",
    task: null,
    task_title: null,
    changesets,
  });

describe("waitingEntries", () => {
  it("shows main's newest changeset as the direct change that waits for the user's OK", () => {
    const [entry, ...rest] = waitingEntries(
      "demo",
      [
        main([
          {
            id: "C-41",
            created_at: AT,
            message: "Fix the README\n\nLonger body.",
          },
          { id: "C-40", created_at: AT, message: "An older record" },
        ]),
      ],
      NOW,
    );
    expect(rest).toEqual([]);
    expect(entry?.warn).toBe(true);
    expect(entry?.rows).toEqual([]);
    expect(entry?.head.id).toBe("C-41");
    expect(entry?.head.href).toBe("/p/demo/diff?to=C-41");
    expect(entry?.head.title).toBe("Fix the README");
    expect(segmentsText(entry?.head.detail ?? [])).toBe(
      "a direct change on main by @main, not submitted yet · recorded 14:06",
    );
  });

  it("leaves out a main workspace without a recorded changeset", () => {
    expect(waitingEntries("demo", [main([])], NOW)).toEqual([]);
  });

  it("names main's change without an owner and titles an empty message by its id", () => {
    const [entry] = waitingEntries(
      "demo",
      [
        {
          ...main([{ id: "C-41", created_at: AT, message: "  \n" }]),
          owner: null,
        },
      ],
      NOW,
    );
    expect(entry?.head.title).toBe("C-41");
    expect(segmentsText(entry?.head.detail ?? [])).toBe(
      "a direct change on main, not submitted yet · recorded 14:06",
    );
  });

  it("lists a workspace with its task, worker and base, then its newest checkpoint and its changesets newest first", () => {
    const [entry] = waitingEntries(
      "demo",
      [
        workspace({
          checkpoint: {
            id: "ck-88",
            automatic: false,
            created_at: AT,
            label: "tests pass",
          },
          changesets: [
            { id: "C-18", created_at: AT, message: "Add the filter\nbody" },
            { id: "C-17", created_at: AT, message: "Start the filter" },
          ],
        }),
      ],
      NOW,
    );
    expect(entry?.warn).toBe(false);
    expect(entry?.head).toMatchObject({
      id: "ws-9",
      href: "/p/demo/diff?to=ws-9",
      title: "Add the board filter",
    });
    expect(segmentsText(entry?.head.detail ?? [])).toBe(
      "T-12 by @web-worker · from r17",
    );
    expect(
      entry?.rows.map((row) => [
        row.id,
        row.href,
        row.title,
        segmentsText(row.detail),
      ]),
    ).toEqual([
      [
        "ck-88",
        "/p/demo/diff?to=ck-88",
        "tests pass",
        "newest checkpoint · 14:06",
      ],
      ["C-18", "/p/demo/diff?to=C-18", "Add the filter", "recorded 14:06"],
      ["C-17", "/p/demo/diff?to=C-17", "Start the filter", "recorded 14:06"],
    ]);
  });

  it("says when a workspace has no checkpoint and no worker", () => {
    const [entry] = waitingEntries("demo", [workspace({ owner: null })], NOW);
    expect(entry?.rows).toEqual([]);
    expect(segmentsText(entry?.head.detail ?? [])).toBe(
      "T-12 · no worker · from r17 · no checkpoint yet",
    );
  });

  it("titles a checkpoint without a label by how it was made", () => {
    const titles = [true, false].map(
      (automatic) =>
        waitingEntries(
          "demo",
          [
            workspace({
              checkpoint: {
                id: "ck-1",
                automatic,
                created_at: AT,
                label: null,
              },
            }),
          ],
          NOW,
        )[0]?.rows[0]?.title,
    );
    expect(titles).toEqual([
      "Automatic checkpoint",
      "Checkpoint without a label",
    ]);
  });

  it("opens a missing workspace's task, as it has no working files to compare", () => {
    const [entry] = waitingEntries(
      "demo",
      [workspace({ state: "missing" })],
      NOW,
    );
    expect(entry?.head.href).toBe("/p/demo/t/T-12");
    expect(segmentsText(entry?.head.detail ?? [])).toBe(
      "T-12 by @web-worker · from r17 · its folder is missing · no checkpoint yet",
    );
  });

  it("opens a missing workspace without a task as its diff and titles a workspace without a task by its id", () => {
    const [entry] = waitingEntries(
      "demo",
      [workspace({ state: "missing", task: null, task_title: null })],
      NOW,
    );
    expect(entry?.head.href).toBe("/p/demo/diff?to=ws-9");
    expect(entry?.head.title).toBe("ws-9");
    expect(segmentsText(entry?.head.detail ?? [])).toMatch(/^no task by/);
  });

  it("keeps the route's order: main first, then the task workspaces", () => {
    const entries = waitingEntries(
      "demo",
      [
        main([{ id: "C-41", created_at: AT, message: "Fix" }]),
        workspace({ id: "ws-9" }),
        workspace({ id: "ws-12" }),
      ],
      NOW,
    );
    expect(entries.map((entry) => entry.key)).toEqual([
      "ws-1",
      "ws-9",
      "ws-12",
    ]);
  });

  it("is empty when no workspace is live", () => {
    expect(waitingEntries("demo", [], NOW)).toEqual([]);
  });
});

describe("waitingEntries for main's direct change by its integration state", () => {
  const change = [{ id: "C-41", created_at: AT, message: "Fix the README" }];
  const entryOf = (
    direct_integration: WaitingWorkspace["direct_integration"],
  ) =>
    waitingEntries("demo", [{ ...main(change), direct_integration }], NOW)[0];

  it("keeps the gold chip and no run link while no integration ran", () => {
    for (const state of [null, { state: "none" as const }]) {
      const entry = entryOf(state);
      expect(entry?.warn).toBe(true);
      expect(entry?.chip).toBe("waits for the user's OK");
      expect(entry?.run).toBeNull();
      expect(segmentsText(entry?.head.detail ?? [])).toContain(
        ", not submitted yet · recorded 14:06",
      );
    }
  });

  it("shows running checks without gold and links to the run", () => {
    const entry = entryOf({ state: "running", check_run: "cr-5" });
    expect(entry?.warn).toBe(false);
    expect(entry?.chip).toBe("integrating, checks run");
    expect(entry?.run).toEqual({ id: "cr-5", href: "/p/demo/runs/cr-5" });
    expect(segmentsText(entry?.head.detail ?? [])).toBe(
      "a direct change on main by @main · recorded 14:06",
    );
  });

  it("shows failed checks that wait for the main agent without gold and links to the run", () => {
    const entry = entryOf({
      state: "failed",
      reason: "checks_failed",
      check_run: "cr-6",
    });
    expect(entry?.warn).toBe(false);
    expect(entry?.chip).toBe("checks failed");
    expect(entry?.run).toEqual({ id: "cr-6", href: "/p/demo/runs/cr-6" });
    expect(segmentsText(entry?.head.detail ?? [])).toBe(
      "a direct change on main by @main, waits for the main agent · recorded 14:06",
    );
  });

  it("gives a task workspace no chip and no run", () => {
    const [entry] = waitingEntries("demo", [workspace({})], NOW);
    expect(entry?.chip).toBeNull();
    expect(entry?.run).toBeNull();
  });
});

describe("folderSummary", () => {
  it("counts the folder's changed files and is null when it holds its revision", () => {
    expect(folderSummary(0)).toBeNull();
    expect(folderSummary(1)).toBe("1 changed file not recorded");
    expect(folderSummary(3)).toBe("3 changed files not recorded");
  });
});
