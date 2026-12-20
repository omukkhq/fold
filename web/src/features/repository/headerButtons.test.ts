import { describe, expect, it } from "vitest";
import type { GitRemote, ProjectGit } from "@/api/git";
import type { RepositoryState } from "@/api/repository";
import { needsItem } from "@/test/workers";
import {
  folderNeedsPerson,
  gitNeedsPerson,
  headerButtons,
  type HeaderInput,
} from "./headerButtons";

const remote = (extra: Partial<GitRemote> = {}): GitRemote => ({
  name: "origin",
  location: "git@example.com:ana/ledger.git",
  branch: "main",
  push_on_integrate: true,
  pushed: null,
  failed: null,
  ...extra,
});

const git = (remotes: GitRemote[] = []): ProjectGit => ({
  repository: "/home/ana/ledger",
  branch: "main",
  remotes,
});

const repository = (
  head: string | null,
  folder: string | null = head,
): RepositoryState => ({ head, folder, main_path: "/srv/demo", recent: [] });

const input = (fields: Partial<HeaderInput> = {}): HeaderInput => ({
  repository: repository("r5"),
  shared: false,
  git: undefined,
  needsYou: [],
  stash: false,
  conflicts: false,
  ...fields,
});

describe("gitNeedsPerson", () => {
  it("is true while the Git branch moved under fold or a push failed", () => {
    expect(gitNeedsPerson(git(), [needsItem({ kind: "head_moved" })])).toBe(
      true,
    );
    expect(
      gitNeedsPerson(
        git([remote(), remote({ failed: { code: "remote_ahead", at: 2 } })]),
        [],
      ),
    ).toBe(true);
  });

  it("is false while every push went through and nothing waits", () => {
    expect(
      gitNeedsPerson(
        git([remote({ pushed: { revision: "r5", commit: "abc", at: 1 } })]),
        [needsItem({ kind: "folder_held" })],
      ),
    ).toBe(false);
    expect(gitNeedsPerson(undefined, undefined)).toBe(false);
  });
});

describe("folderNeedsPerson", () => {
  it("is true while the folder waits before the head or Needs you holds its change", () => {
    expect(folderNeedsPerson(repository("r5", "r4"), [])).toBe(true);
    expect(
      folderNeedsPerson(repository("r5"), [
        needsItem({ kind: "unstash_conflicted", paths: ["a.txt"] }),
      ]),
    ).toBe(true);
  });

  it("is false while the folder follows main", () => {
    expect(folderNeedsPerson(repository("r5"), undefined)).toBe(false);
    expect(folderNeedsPerson(undefined, [])).toBe(false);
  });
});

describe("headerButtons", () => {
  it("shows each button that has something to show, in a fixed order", () => {
    expect(
      headerButtons(
        input({ shared: true, git: git(), stash: true, conflicts: true }),
      ).map((b) => b.panel),
    ).toEqual(["folder", "shared", "git", "stash", "conflicts"]);
  });

  it("leaves out a button whose panel would be empty", () => {
    expect(headerButtons(input({ repository: repository(null) }))).toEqual([]);
    expect(headerButtons(input({ repository: undefined }))).toEqual([]);
    expect(headerButtons(input()).map((b) => b.label)).toEqual([
      "Project folder",
    ]);
  });

  it("marks the folder button while the folder waits, and only that one", () => {
    expect(
      headerButtons(
        input({ repository: repository("r5", "r4"), git: git(), stash: true }),
      ).map((b) => [b.panel, b.warn]),
    ).toEqual([
      ["folder", true],
      ["git", false],
      ["stash", false],
    ]);
  });

  it("marks the folder button for each Needs you item that a reset or a restore ends", () => {
    for (const kind of [
      "human_change",
      "folder_held",
      "unstash_conflicted",
    ] as const) {
      const [folder] = headerButtons(
        input({ needsYou: [needsItem({ kind, paths: ["plan.md"] })] }),
      );
      expect([kind, folder?.panel, folder?.warn]).toEqual([
        kind,
        "folder",
        true,
      ]);
    }
  });

  it("marks the Git button while the branch moved under fold", () => {
    const buttons = headerButtons(
      input({ git: git(), needsYou: [needsItem({ kind: "head_moved" })] }),
    );
    expect(buttons.map((b) => [b.panel, b.warn])).toEqual([
      ["folder", false],
      ["git", true],
    ]);
  });
});
