import { ApiError, apiErrorCode } from "@/api/errors";
import type { DraftGoal, GoalDraft } from "@/api/goals";
import { failureText } from "@/format/failure";

// A separate text area per item preserves line breaks in drafts written by other clients.
export type GoalFields = Omit<GoalDraft, "constraints" | "exclusions"> & {
  constraints: { text: string }[];
  exclusions: { text: string }[];
};

export function fieldsOf(draft?: GoalDraft): GoalFields {
  return {
    outcome: draft?.outcome ?? "",
    rationale: draft?.rationale ?? "",
    constraints: draft?.constraints.map((text) => ({ text })) ?? [],
    exclusions: draft?.exclusions.map((text) => ({ text })) ?? [],
    criteria: draft?.criteria ?? [],
    milestones: draft?.milestones ?? [],
  };
}

/** getRandomValues is also available on local network origins without TLS. */
export function goalRequestKey(): string {
  return crypto.getRandomValues(new Uint32Array(4)).join("-");
}

/** One key per submitted draft, not per click. A replay must also keep the original base version. */
export function submission(
  fields: GoalFields,
  version: number,
  human: string,
  previous: DraftGoal | undefined,
): DraftGoal {
  const draft: GoalDraft = {
    ...fields,
    constraints: fields.constraints.map((entry) => entry.text),
    exclusions: fields.exclusions.map((entry) => entry.text),
  };
  if (
    previous?.expected_goal_version === version &&
    previous.expected_human === human &&
    JSON.stringify(previous.draft) === JSON.stringify(draft)
  ) {
    return previous;
  }
  return {
    request_key: goalRequestKey(),
    expected_goal_version: version,
    expected_human: human,
    draft,
  };
}

const PARTS = [
  "outcome",
  "rationale",
  "constraints",
  "exclusions",
  "criteria",
  "milestones",
] as const;

export function changedParts(base: GoalDraft, latest: GoalDraft): string {
  const changes = PARTS.filter(
    (key) => JSON.stringify(base[key]) !== JSON.stringify(latest[key]),
  );
  return changes.length
    ? `Changed: ${changes.join(", ")}.`
    : "The draft content is unchanged.";
}

export function unconfirmed(error: unknown): boolean {
  const code = apiErrorCode(error);
  return (
    code === null || code === "daemon_unavailable" || code === "internal_error"
  );
}

export function saveFailure(error: unknown): string {
  if (unconfirmed(error)) {
    return "No confirmation arrived. Retry with the same request key to find out whether the draft was saved.";
  }
  if (apiErrorCode(error) === "auth_required") {
    return "Sign in again as the person who started the draft, then try again.";
  }
  if (apiErrorCode(error) === "goal_request_conflict") {
    return "This request key was already used for a different draft. Review the saved goals before submitting new edits.";
  }
  if (error instanceof ApiError && error.message) return error.message;
  return failureText(error);
}
