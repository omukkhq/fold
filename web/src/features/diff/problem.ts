import { ApiError, isApiError } from "@/api/errors";

/** The codes with which the diff route says that a state of the comparison does not exist. */
const MISSING_CODES = [
  "revision_not_found",
  "workspace_not_found",
  "not_found",
];

/** What a failed comparison means for the screen: a state it names does not exist, or a checkpoint has no recorded base to compare with. Any other failure is null and stays a load error. */
export type DiffProblem = "missing" | "no_recorded_base";

/** Branches on the error code and `details.reason`, never on the message. */
export function diffProblem(error: unknown): DiffProblem | null {
  if (MISSING_CODES.some((code) => isApiError(error, code))) {
    return "missing";
  }
  if (
    error instanceof ApiError &&
    error.code === "invalid_request" &&
    error.details.reason === "no_recorded_base"
  ) {
    return "no_recorded_base";
  }
  return null;
}

/** The data of the diff route's not-found for a comparison with a missing state, so its address that names no comparison keeps the page state. */
export const COMPARISON_MISSING = { diff: "missing" } as const;

export function isComparisonMissing(data: unknown): boolean {
  return (
    typeof data === "object" &&
    data !== null &&
    "diff" in data &&
    data.diff === COMPARISON_MISSING.diff
  );
}
