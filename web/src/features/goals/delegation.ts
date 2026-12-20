import type {
  ChangeDelegation,
  DecideGoal,
  Delegation,
  DelegationOperation,
  DelegationStanding,
  DelegationTaskKind,
  GoalVersion,
} from "@/api/goals";

export const OPERATIONS: { value: DelegationOperation; label: string }[] = [
  { value: "publish", label: "Publish the first plan of a milestone" },
  { value: "split", label: "Split an unstarted task" },
  { value: "order", label: "Order two unstarted tasks" },
  {
    value: "add_prerequisite",
    label: "Add a prerequisite to an unstarted task",
  },
  { value: "retry", label: "Retry a failed criterion or flow test" },
];

export const KINDS: { value: DelegationTaskKind; label: string }[] = [
  { value: "proposal", label: "Proposal" },
  { value: "no_proposal", label: "No proposal" },
  { value: "human", label: "Human" },
];

/** The form keeps every field as the person typed it; lists are comma separated so a name is never split across rows. */
export interface DelegationFields {
  enabled: boolean;
  operations: DelegationOperation[];
  areas: string;
  kinds: DelegationTaskKind[];
  models: string;
  humanReviewAreas: string;
  allowMainApproves: boolean;
  maxTasks: string;
  maxRevisions: string;
  maxRetries: string;
  /** A `datetime-local` value in the person's time zone; empty for no expiry. */
  expires: string;
  /** The saved expiry to the millisecond, kept while `expires` still shows it, so a revision that leaves it alone keeps the terms and their digest. */
  savedExpiry: number | null;
  providers: string;
  payers: string;
  /** Dollars as the person typed them; empty for no spending ceiling. */
  spendCeiling: string;
  externalResources: string;
}

function list(text: string): string[] {
  return Array.from(
    new Set(
      text
        .split(",")
        .map((item) => item.trim())
        .filter(Boolean),
    ),
  );
}

function pad(n: number): string {
  return String(n).padStart(2, "0");
}

export function expiryInput(at: number): string {
  const d = new Date(at);
  return `${String(d.getFullYear())}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

export function expiryMillis(text: string): number | null {
  if (!text.trim()) return null;
  const at = new Date(text).getTime();
  return Number.isFinite(at) ? at : null;
}

export function delegationFields(terms?: Delegation | null): DelegationFields {
  return {
    enabled: !!terms,
    operations: terms?.operations ?? ["publish"],
    areas: terms?.areas.join(", ") ?? "",
    kinds: terms?.kinds ?? ["proposal"],
    models: terms?.models?.join(", ") ?? "",
    humanReviewAreas: terms?.human_review_areas?.join(", ") ?? "",
    allowMainApproves: terms?.allow_main_approves ?? false,
    maxTasks: String(terms?.limits.max_tasks_per_revision ?? 10),
    maxRevisions: String(terms?.limits.max_revisions ?? 5),
    maxRetries: String(terms?.limits.max_retries ?? 1),
    expires:
      terms?.expires_at === undefined || terms.expires_at === null
        ? ""
        : expiryInput(terms.expires_at),
    savedExpiry: terms?.expires_at ?? null,
    providers: terms?.providers?.join(", ") ?? "",
    payers: terms?.payers?.join(", ") ?? "",
    spendCeiling:
      terms?.max_spend_micro_usd === undefined ||
      terms.max_spend_micro_usd === null
        ? ""
        : dollars(terms.max_spend_micro_usd),
    externalResources: terms?.external_resources?.join(", ") ?? "",
  };
}

/** Micro-dollars as a dollar amount with cents, without the sign. */
export function dollars(microUsd: number): string {
  return (microUsd / 1_000_000).toFixed(2);
}

/** A dollar amount as micro-dollars; null for an empty field, and 0, which the daemon refuses with the field's name, for text that is no amount. */
export function microDollars(text: string): number | null {
  if (!text.trim()) return null;
  const value = Number(text.trim().replace(/^\$/, ""));
  return Number.isFinite(value) && value > 0
    ? Math.round(value * 1_000_000)
    : 0;
}

/** The terms of a draft, or null for a goal planned plan by plan. The daemon checks the ranges and the area names; a limit that is not a whole number is sent as 0, which the daemon refuses with the field's name. */
export function delegationTerms(fields: DelegationFields): Delegation | null {
  if (!fields.enabled) return null;
  const number = (text: string) => {
    const value = Number(text);
    return Number.isInteger(value) ? value : 0;
  };
  const expires =
    fields.savedExpiry !== null &&
    fields.expires === expiryInput(fields.savedExpiry)
      ? fields.savedExpiry
      : expiryMillis(fields.expires);
  const spend = microDollars(fields.spendCeiling);
  return {
    operations: OPERATIONS.map((op) => op.value).filter((op) =>
      fields.operations.includes(op),
    ),
    areas: list(fields.areas),
    kinds: KINDS.map((kind) => kind.value).filter((kind) =>
      fields.kinds.includes(kind),
    ),
    models: list(fields.models),
    human_review_areas: list(fields.humanReviewAreas),
    allow_main_approves: fields.allowMainApproves,
    limits: {
      max_tasks_per_revision: number(fields.maxTasks),
      max_revisions: number(fields.maxRevisions),
      max_retries: number(fields.maxRetries),
    },
    ...(expires === null ? {} : { expires_at: expires }),
    ...nonEmpty("providers", list(fields.providers)),
    ...nonEmpty("payers", list(fields.payers)),
    ...(spend === null ? {} : { max_spend_micro_usd: spend }),
    ...nonEmpty("external_resources", list(fields.externalResources)),
  };
}

/** A boundary list goes out only when it names something, as the daemon reads a missing list as empty. */
function nonEmpty<K extends string>(
  key: K,
  items: string[],
): Partial<Record<K, string[]>> {
  return items.length ? ({ [key]: items } as Record<K, string[]>) : {};
}

function names(items?: string[]): string {
  return items?.length ? items.join(", ") : "none";
}

/** One line per term, in the order a person reads them before a grant. */
export function termLines(
  terms: Delegation,
  formatTime: (at: number) => string,
): { name: string; value: string }[] {
  return [
    {
      name: "Operations",
      value: names(
        terms.operations.map(
          (op) => OPERATIONS.find((item) => item.value === op)?.label ?? op,
        ),
      ),
    },
    { name: "Areas", value: names(terms.areas) },
    {
      name: "Task kinds",
      value: names(
        terms.kinds.map(
          (kind) => KINDS.find((item) => item.value === kind)?.label ?? kind,
        ),
      ),
    },
    { name: "Models", value: names(terms.models) },
    { name: "Human review mark in", value: names(terms.human_review_areas) },
    {
      name: "Main approves proposals",
      value: terms.allow_main_approves ? "Allowed" : "Not allowed",
    },
    {
      name: "Limits",
      value: `${String(terms.limits.max_tasks_per_revision)} tasks per revision · ${String(terms.limits.max_revisions)} revisions · ${String(terms.limits.max_retries)} retries per failure`,
    },
    {
      name: "Expires",
      value:
        terms.expires_at === undefined || terms.expires_at === null
          ? "Never"
          : formatTime(terms.expires_at),
    },
    { name: "Providers", value: names(terms.providers) },
    { name: "Payers", value: names(terms.payers) },
    {
      name: "Spending ceiling",
      value:
        terms.max_spend_micro_usd === undefined ||
        terms.max_spend_micro_usd === null
          ? "None: any spending needs a person"
          : `$${dollars(terms.max_spend_micro_usd)}`,
    },
    { name: "External resources", value: names(terms.external_resources) },
  ];
}

/** The delegation part of a version comparison: one row per term that differs, and one row when only one side proposes terms. */
export function delegationChanges(
  before: Delegation | null | undefined,
  after: Delegation | null | undefined,
  formatTime: (at: number) => string,
): { name: string; before: string | undefined; after: string | undefined }[] {
  const planning = {
    name: "Delegation",
    before: before ? "Bounded planning" : "Plan by plan",
    after: after ? "Bounded planning" : "Plan by plan",
  };
  if (!before)
    return after
      ? [
          planning,
          ...termLines(after, formatTime).map((line) => ({
            name: `Delegation · ${line.name}`,
            before: undefined,
            after: line.value,
          })),
        ]
      : [];
  if (!after)
    return [
      planning,
      ...termLines(before, formatTime).map((line) => ({
        name: `Delegation · ${line.name}`,
        before: line.value,
        after: undefined,
      })),
    ];
  const old = termLines(before, formatTime);
  return termLines(after, formatTime).flatMap((line, i) =>
    old[i]?.value === line.value
      ? []
      : [
          {
            name: `Delegation · ${line.name}`,
            before: old[i]?.value,
            after: line.value,
          },
        ],
  );
}

export type GoalChoice =
  | "approve"
  | "approve_with_delegation"
  | "approve_without_delegation"
  | "return";

/** A version with terms takes an explicit choice about them; one without keeps the single approval. Terms that can no longer be granted, such as expired ones, leave only the approval plan by plan. */
export function decisionChoices(value: GoalVersion): GoalChoice[] {
  if (!value.delegation) return ["approve", "return"];
  return value.delegation.standing === "proposed"
    ? ["approve_with_delegation", "approve_without_delegation", "return"]
    : ["approve_without_delegation", "return"];
}

/** The decision body names the digest of the terms on screen, so a grant can only be of what the person read. */
export function decisionBody(
  choice: GoalChoice,
  value: GoalVersion,
  request: { request_key: string; expected_human: string },
  reason: string,
): DecideGoal {
  const body: DecideGoal = {
    ...request,
    action: choice,
    reason: reason.trim() || null,
  };
  if (choice === "approve_with_delegation") {
    if (!value.delegation)
      throw new Error("this version proposes no delegation");
    body.delegation_digest = value.delegation.digest;
  }
  return body;
}

/** Terms that a person left out of an approval plan by plan can still be granted while that version is the active one and they are still proposed: not expired, and not ended by a newer approved version. */
export function canGrant(value: GoalVersion): boolean {
  const { version, review } = value.summary;
  return (
    review.decision === "approve" &&
    review.active_version === version &&
    value.delegation?.standing === "proposed"
  );
}

/** The grant names the digest of the terms on screen, so it can only be of what the person read. */
export function grantBody(
  value: GoalVersion,
  expectedHuman: string,
): ChangeDelegation {
  if (!value.delegation) throw new Error("this version proposes no delegation");
  return {
    action: "grant",
    delegation_digest: value.delegation.digest,
    expected_human: expectedHuman,
  };
}

/** Only a delegation that holds can be withdrawn; an ended one stays ended. */
export function canWithdraw(value: GoalVersion): boolean {
  return value.delegation?.standing === "granted";
}

export const STANDING: Record<DelegationStanding, string> = {
  none: "Plan by plan",
  proposed: "Proposed, not granted",
  granted: "Granted",
  revoked: "Withdrawn",
  expired: "Expired",
  superseded: "Ended by a newer approved version",
};
