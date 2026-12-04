import type { WaitingWorkspace } from "@/api/workspaces";
import { formatAsOfMinute } from "@/format/time";
import { idHref } from "@/routes/paths";
import { actorSegment, seg, type Segments } from "@/people/segments";
import { directIntegrationText } from "./directIntegration";

/** One row of the "Not in main yet" group: an id that opens its page, a title and what it is. */
export interface WaitingRow {
  id: string;
  href: string;
  title: string;
  detail: Segments;
}

/** A workspace's rows: the head row names the workspace, or main's direct change. `warn` marks the direct change that waits for the user's OK; `chip` is its label and `run` the check run of its integration, which only main's direct change has. */
export interface WaitingEntry {
  key: string;
  head: WaitingRow;
  warn: boolean;
  chip: string | null;
  run: { id: string; href: string } | null;
  /** The newest checkpoint, then the recorded changesets newest first. */
  rows: WaitingRow[];
}

function firstLine(message: string): string {
  const end = message.indexOf("\n");
  return (end === -1 ? message : message.slice(0, end)).trim();
}

function changesetTitle(message: string, id: string): string {
  const line = firstLine(message);
  return line === "" ? id : line;
}

function mainEntry(
  slug: string,
  workspace: WaitingWorkspace,
  now: number,
): WaitingEntry | null {
  const change = workspace.changesets[0];
  if (change === undefined) return null;
  const by: Segments =
    workspace.owner === null ? [] : seg` by ${actorSegment(workspace.owner)}`;
  const text = directIntegrationText(workspace.direct_integration);
  const status: Segments = text.status === null ? [] : seg`, ${text.status}`;
  return {
    key: workspace.id,
    head: {
      id: change.id,
      href: idHref(slug, "changeset", change.id),
      title: changesetTitle(change.message, change.id),
      detail: seg`a direct change on main${by}${status} · recorded ${formatAsOfMinute(now, change.created_at)}`,
    },
    warn: text.warn,
    chip: text.chip,
    run:
      text.checkRun === null
        ? null
        : {
            id: text.checkRun,
            href: idHref(slug, "checkrun", text.checkRun),
          },
    rows: [],
  };
}

function workspaceDetail(workspace: WaitingWorkspace): Segments {
  const owner: Segments =
    workspace.owner === null
      ? seg` · no worker`
      : seg` by ${actorSegment(workspace.owner)}`;
  const task = workspace.task ?? "no task";
  const state = workspace.state === "missing" ? " · its folder is missing" : "";
  const checkpoint =
    workspace.checkpoint === null ? " · no checkpoint yet" : "";
  return seg`${task}${owner} · from ${workspace.base}${state}${checkpoint}`;
}

function taskEntry(
  slug: string,
  workspace: WaitingWorkspace,
  now: number,
): WaitingEntry {
  const { checkpoint } = workspace;
  const checkpointRows: WaitingRow[] =
    checkpoint === null
      ? []
      : [
          {
            id: checkpoint.id,
            href: idHref(slug, "checkpoint", checkpoint.id),
            title:
              checkpoint.label ??
              (checkpoint.automatic
                ? "Automatic checkpoint"
                : "Checkpoint without a label"),
            detail: seg`newest checkpoint · ${formatAsOfMinute(now, checkpoint.created_at)}`,
          },
        ];
  return {
    key: workspace.id,
    head: {
      id: workspace.id,
      // A missing workspace has no working files to compare, so its row opens its task.
      href:
        workspace.state === "missing" && workspace.task !== null
          ? idHref(slug, "task", workspace.task)
          : idHref(slug, "workspace", workspace.id),
      title: workspace.task_title ?? workspace.id,
      detail: workspaceDetail(workspace),
    },
    warn: false,
    chip: null,
    run: null,
    rows: [
      ...checkpointRows,
      ...workspace.changesets.map((change) => ({
        id: change.id,
        href: idHref(slug, "changeset", change.id),
        title: changesetTitle(change.message, change.id),
        detail: seg`recorded ${formatAsOfMinute(now, change.created_at)}`,
      })),
    ],
  };
}

/** The entries of the "Not in main yet" group in the route's order: main's direct change when the main workspace has recorded one, then each task workspace. Only the newest changeset of the main workspace is the change the main agent submits next, so it alone shows. */
export function waitingEntries(
  slug: string,
  workspaces: readonly WaitingWorkspace[],
  now: number,
): WaitingEntry[] {
  return workspaces.flatMap((workspace) => {
    const entry =
      workspace.kind === "main"
        ? mainEntry(slug, workspace, now)
        : taskEntry(slug, workspace, now);
    return entry === null ? [] : [entry];
  });
}

/** The project folder's row, such as `3 changed files not recorded`, or null when the folder holds its revision. */
export function folderSummary(changed: number): string | null {
  if (changed === 0) return null;
  return changed === 1
    ? "1 changed file not recorded"
    : `${String(changed)} changed files not recorded`;
}
