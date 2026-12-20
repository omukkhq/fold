import type { ProjectGit } from "@/api/git";
import type { RepositoryState } from "@/api/repository";
import type { NeedsYouItem } from "@/api/workers";
import { folderWaits } from "./describe";
import { folderActions } from "./folderReset";

/** The panels the repository header opens, in the order of their buttons. */
export type HeaderPanel = "folder" | "shared" | "git" | "stash" | "conflicts";

export interface HeaderButton {
  panel: HeaderPanel;
  label: string;
  /** The panel shows a state that waits for a person, so its button carries the warn mark. */
  warn: boolean;
}

export interface HeaderInput {
  repository: RepositoryState | undefined;
  /** The shared paths' note has lines, or their read failed. */
  shared: boolean;
  git: ProjectGit | undefined;
  needsYou: readonly NeedsYouItem[] | undefined;
  /** The stash holds an entry, or its read failed. */
  stash: boolean;
  /** The conflict report names a conflicted file or live tasks that touch the same paths, or its read failed. */
  conflicts: boolean;
}

/** The Git branch shows a change fold did not make, or the last push to a remote failed: both wait for a person. */
export function gitNeedsPerson(
  git: ProjectGit | undefined,
  needsYou: readonly NeedsYouItem[] | undefined,
): boolean {
  const moved = (needsYou ?? []).some((item) => item.kind === "head_moved");
  const failed = (git?.remotes ?? []).some((remote) => remote.failed !== null);
  return moved || failed;
}

/** The project folder holds an older revision than main's head, or Needs you holds a change of the folder that a reset or a restore ends. */
export function folderNeedsPerson(
  repository: RepositoryState | undefined,
  needsYou: readonly NeedsYouItem[] | undefined,
): boolean {
  return folderWaits(repository) || folderActions(needsYou ?? []) !== null;
}

/** The buttons with something to show: the folder once main has a head, the shared paths when the note has lines or failed, Git once its read arrived, the stash while it holds an entry or failed, and the conflict report while it names something or failed. A button never opens an empty panel. */
export function headerButtons(input: HeaderInput): HeaderButton[] {
  const buttons: HeaderButton[] = [];
  if (input.repository?.head != null) {
    buttons.push({
      panel: "folder",
      label: "Project folder",
      warn: folderNeedsPerson(input.repository, input.needsYou),
    });
  }
  if (input.shared) {
    buttons.push({ panel: "shared", label: "Shared paths", warn: false });
  }
  if (input.git !== undefined) {
    buttons.push({
      panel: "git",
      label: "Git",
      warn: gitNeedsPerson(input.git, input.needsYou),
    });
  }
  if (input.stash) {
    buttons.push({ panel: "stash", label: "Stash", warn: false });
  }
  if (input.conflicts) {
    buttons.push({ panel: "conflicts", label: "Conflicts", warn: false });
  }
  return buttons;
}
