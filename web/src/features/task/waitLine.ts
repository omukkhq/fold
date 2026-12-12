import type { TaskDetail } from "@/api/tasks";
import type { components } from "@/api/schema";
import { parseId } from "@/format/ids";
import { formatSince } from "@/format/time";
import { isHumanName } from "@/people/names";
import { actorSegment, type Segment } from "@/people/segments";
import { idHref } from "@/routes/paths";

type TaskWaitKind = components["schemas"]["TaskWaitKind"];

/** A run of the line: plain words, a worker or human drawn as `@name`, or a public id that opens its page. */
export type WaitPart = Segment | { id: string; href: string };

export interface WaitLine {
  parts: WaitPart[];
  /** A human acts next, which the line marks in gold. */
  gold: boolean;
}

/** The words before the item; the words of `queue_position` depend on its place. */
const LEADS: Record<Exclude<TaskWaitKind, "queue_position">, string> = {
  hold: "Waits for the hold on ",
  dependency: "Waits for task ",
  permission_question: "Waits for an answer to permission question ",
  ask: "Waits for an answer to ",
  worker_parked: "Waits for parked worker ",
  human_mark: "Waits for the human approval of ",
  main_approval: "Waits for the main agent's approval of ",
  review_turn: "Waits for the review of ",
  integration: "Waits for the integration of ",
  flow_test: "Waits for the flow test of ",
};

/** `queue_position` names the task itself: a task worker start for it waits in the worker start queue, or, without a place, fold owes the task's worker a resume. */
function queueLead(position: number | null): string {
  return position === null
    ? "Waits for the resume of the worker of "
    : "Waits for a worker start for ";
}

/** The item of `worker_parked` is a worker, whose name can read as an id, such as `r2`; every other kind names a public id. */
function itemPart(slug: string, kind: TaskWaitKind, item: string): WaitPart {
  if (kind === "worker_parked") {
    return actorSegment(item);
  }
  const id = parseId(item);
  return id === null
    ? item
    : { id: id.text, href: idHref(slug, id.kind, id.text) };
}

/** `humans` and `fold` are words, not names. */
function nextPart(next: string): WaitPart {
  return next === "humans" || next === "fold" ? next : actorSegment(next);
}

/** `Waits for task T-12 since 5 min ago; next: @web-lead`, or null while the task waits for nothing. */
export function waitLine(
  slug: string,
  task: Pick<TaskDetail, "waits_for">,
  now: number,
): WaitLine | null {
  const wait = task.waits_for;
  if (wait === null) {
    return null;
  }
  const { kind, item, next, position, since } = wait;
  const lead = kind === "queue_position" ? queueLead(position) : LEADS[kind];
  const place = position === null ? "" : `, place ${String(position)},`;
  return {
    parts: [
      lead,
      itemPart(slug, kind, item),
      `${place} since ${formatSince(now, since)}; next: `,
      nextPart(next),
    ],
    gold: next === "humans" || isHumanName(next),
  };
}
