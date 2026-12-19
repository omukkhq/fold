import type { GoalHistoryEntry, Replan } from "@/api/goals";
import { kindLabel, routeChip } from "@/features/plan-reviews/amendments";
import { goalPath, idHref, planReviewPath } from "@/routes/paths";

export interface HistoryLink {
  label: string;
  href: string;
}

export interface HistoryLine {
  key: string;
  at: number;
  /** Null for what fold recorded itself, such as an achievement. */
  actor: string | null;
  text: string;
  reason: string | null;
  links: HistoryLink[];
}

type Plan = NonNullable<GoalHistoryEntry["plan"]>;

const PUBLISHED_BY: Record<NonNullable<Plan["route"]>, string> = {
  delegated: "under the goal's delegation",
  terminal: "with the user's words in the terminal",
  human: "by a person",
};

function planText(plan: Plan, returned: boolean): string {
  const name = `${kindLabel(plan.kind)} ${plan.name} v${String(plan.version)}`;
  if (returned) return `${name} for ${plan.milestone} returned for changes`;
  const revision =
    plan.revision === null ? "" : ` as revision ${String(plan.revision)}`;
  const route = plan.route === null ? "" : ` ${PUBLISHED_BY[plan.route]}`;
  return `${name} published for ${plan.milestone}${revision}${route}`;
}

function text(entry: GoalHistoryEntry): string {
  const v = `v${String(entry.version)}`;
  switch (entry.kind) {
    case "version":
      return `Version ${v} saved`;
    case "submitted":
      return `${v} submitted for approval`;
    case "approved":
      return `${v} approved`;
    case "returned":
      return `${v} returned for changes`;
    case "delegation_granted":
      return `Delegation of ${v} granted`;
    case "delegation_revoked":
      return `Delegation of ${v} withdrawn`;
    case "plan_published":
    case "plan_returned":
      return entry.plan
        ? planText(entry.plan, entry.kind === "plan_returned")
        : entry.kind === "plan_published"
          ? "A plan was published"
          : "A plan was returned for changes";
    case "achieved":
      return `Goal achieved under ${v}`;
    case "regression":
      return entry.criterion
        ? `Regression of ${entry.criterion} reported`
        : "Regression reported";
    case "task_transferred":
      return entry.transfer
        ? `${entry.transfer.task} moved from ${entry.transfer.from} to ${entry.transfer.to}`
        : "A task was moved to another milestone";
  }
}

/** One line for each entry of a goal's history, each linked to the exact version, plan, revision, request, moved task or milestone it names, never to the latest one. */
export function historyLines(
  slug: string,
  goal: string,
  entries: readonly GoalHistoryEntry[],
): HistoryLine[] {
  return entries.map((entry, index) => {
    const links: HistoryLink[] = [
      {
        label: `${goal} v${String(entry.version)}`,
        href: goalPath(slug, goal, entry.version),
      },
    ];
    if (entry.plan) {
      links.push({
        label: `${entry.plan.name} v${String(entry.plan.version)}`,
        href: planReviewPath(slug, entry.plan.name, entry.plan.version),
      });
    }
    if (entry.transfer) {
      const { task, from, to } = entry.transfer;
      links.push(
        { label: task, href: idHref(slug, "task", task) },
        { label: from, href: idHref(slug, "milestone", from) },
        { label: to, href: idHref(slug, "milestone", to) },
      );
    }
    if (entry.revision) {
      links.push({
        label: entry.revision,
        href: idHref(slug, "revision", entry.revision),
      });
    }
    if (entry.request) {
      links.push({
        label: entry.request,
        href: idHref(slug, "request", entry.request),
      });
    }
    return {
      key: `${String(index)}:${entry.kind}:${String(entry.at)}`,
      at: entry.at,
      actor: entry.actor,
      text: text(entry),
      reason: entry.reason,
      links,
    };
  });
}

export interface ReplanLine {
  revision: number;
  text: string;
  route: string | null;
  reason: string | null;
  href: string;
  decider: string | null;
  at: number | null;
}

/** One published revision of a milestone: what changed it and how it reached the board, linked to the exact plan version. */
export function replanLine(
  slug: string,
  { revision, plan }: Replan,
): ReplanLine {
  return {
    revision,
    text: `Revision ${String(revision)} · ${kindLabel(plan.kind)} ${plan.name} v${String(plan.version)}`,
    route: routeChip(plan)?.label ?? null,
    reason: plan.reason ?? plan.decision?.reason ?? null,
    href: planReviewPath(slug, plan.name, plan.version),
    decider: plan.decision?.actor ?? null,
    at: plan.decision?.at ?? null,
  };
}
