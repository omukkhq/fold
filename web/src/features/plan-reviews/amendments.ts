import type { ChipTone } from "@/components/badge/chips";
import type { components } from "@/api/schema";

type Schemas = components["schemas"];
type Summary = Schemas["PlanCandidateSummary"];
type Operation = Schemas["PlanOperationView"];
type Escalation = Schemas["EscalationView"];

const KINDS: Record<Summary["kind"], string> = {
  plan: "Plan",
  amendment: "Amendment",
  adoption: "Adoption",
};

export function kindLabel(kind: Summary["kind"]): string {
  return KINDS[kind];
}

/** The route of milestone work, or null for a stand-alone plan. A delegated revision names the goal version whose delegation published it, because no person approved it; gold marks only a revision that waits for a person. */
export function routeChip(
  plan: Pick<
    Summary,
    "route" | "scope" | "decision" | "version" | "latest_version"
  >,
): { label: string; tone: ChipTone } | null {
  const scope = plan.scope;
  if (!scope) return null;
  switch (plan.route) {
    case "delegated":
      return {
        label: `Delegated under ${scope.goal} v${String(scope.goal_version)}`,
        tone: "ok",
      };
    case "terminal":
      return { label: "User's words in the terminal", tone: "neutral" };
    case "human":
      if (plan.decision)
        return { label: "Decided by a person", tone: "neutral" };
      return plan.version !== plan.latest_version
        ? { label: "Replaced by a newer version", tone: "neutral" }
        : { label: "Waits for a person", tone: "warn" };
  }
}

/** One line of a named change, in the words of the plan. */
export function operationText(operation: Operation): string {
  switch (operation.op) {
    case "split":
      return `Split ${operation.task} into ${operation.into.join(", ")}`;
    case "order":
      return `${operation.task} waits for ${operation.after}`;
    case "add_prerequisite":
      return `${operation.task} needs ${operation.needs}`;
    case "retry": {
      const failure =
        operation.criterion !== null && operation.evidence !== null
          ? `evidence ${String(operation.evidence)} of ${operation.criterion}`
          : operation.feature !== null
            ? `the flow test of ${operation.feature}`
            : "a failure";
      return `Retry ${failure} with ${operation.task}`;
    }
    case "adopt":
      return `Adopt ${operation.task}`;
  }
}

export interface SplitChild {
  key: string;
  /** The task the child became, once the revision is published. */
  id: string | null;
}

export interface SplitMapping {
  source: string;
  children: SplitChild[];
}

/** For each split: the source task and its new children, with the id each child got when the revision was published. */
export function splitMappings(
  plan: Pick<Summary, "operations" | "decision">,
): SplitMapping[] {
  const published = new Map(
    (plan.decision?.tasks ?? []).map(({ key, id }) => [key, id]),
  );
  return plan.operations.flatMap((operation) =>
    operation.op === "split"
      ? [
          {
            source: operation.task,
            children: operation.into.map((key) => ({
              key,
              id: published.get(key) ?? null,
            })),
          },
        ]
      : [],
  );
}

const REASONS: Record<string, string> = {
  operation_not_permitted: "The delegation does not permit this operation",
  additional_plan:
    "The delegation publishes only the first plan of a milestone",
  area_not_permitted: "The task is outside the delegated areas",
  kind_not_permitted: "The delegation does not permit this kind of task",
  model_not_permitted: "The delegation does not permit this model",
  main_approves_not_permitted:
    "The delegation does not let main approve the task's proposal",
  review_obligation_missing: "The task needs a human review mark in its area",
  task_limit: "The change has more tasks than the delegation allows",
  revision_limit: "The delegation allows no more revisions",
  retry_limit: "The delegation allows no more retries of this failure",
  criterion_outside_milestone:
    "The change serves a criterion outside this milestone",
  target_outside_milestone: "The change names a task outside this milestone",
  standalone_plan: "A delegation covers only milestone work",
  unclassified: "A new task is not named by an operation",
  parent_not_permitted:
    "A new task goes under an existing task that no split or retry names",
  provider_not_permitted:
    "The change names a provider the delegation does not list",
  payer_not_permitted: "The change names a payer the delegation does not list",
  spend_ceiling:
    "The declared spending goes past the delegation's spending ceiling",
  external_resource_not_permitted:
    "The change names an external resource the delegation does not list",
  goal_paused:
    "A person paused the goal, so the delegation publishes nothing until a person decides",
};

/** What a revision brings in beyond the project's own work, one line for each kind it names; empty when it brings in nothing. */
export function exposureLines(exposure: Summary["exposure"]): string[] {
  const lines: string[] = [];
  if (exposure.providers.length)
    lines.push(`Providers: ${exposure.providers.join(", ")}`);
  if (exposure.payers.length)
    lines.push(`Payers: ${exposure.payers.join(", ")}`);
  if (exposure.spend_micro_usd !== null)
    lines.push(
      `Spending: $${(exposure.spend_micro_usd / 1_000_000).toFixed(2)}`,
    );
  if (exposure.external_resources.length)
    lines.push(`External resources: ${exposure.external_resources.join(", ")}`);
  return lines;
}

/** Why a person decides a staged revision, with the operation or new task at fault. */
export function escalationText(escalation: Escalation): string {
  const reason =
    REASONS[escalation.reason] ?? escalation.reason.replaceAll("_", " ");
  const at =
    escalation.operation !== null
      ? ` (operation ${String(escalation.operation)})`
      : escalation.task !== null
        ? ` (${escalation.task})`
        : "";
  return `${reason}${at}`;
}
