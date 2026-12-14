import { api } from "./client";
import type { Comparison, FileDiff } from "./diff";
import { ApiError, isApiError } from "./errors";
import { unwrap } from "./result";
import type { components } from "./schema";

type Schemas = components["schemas"];

export type ProposalState = Schemas["ProposalStateView"];
export type ProposalTurn = Schemas["ProposalTurn"];
export type Verdict = Schemas["ReviewVerdict"];
export type HumanReviewMark = Schemas["HumanReviewMark"];
export type ProposalSummary = Schemas["ProposalSummary"];
export type ProposalVersion = Schemas["ProposalVersion"];
export type Intent = Schemas["Intent"];
export type IntentPart = Schemas["IntentPart"];
export type IntentContracts = Schemas["IntentContracts"];
export type Review = Schemas["ProposalReview"];
export type ReviewScopeRule = Schemas["ReviewScopeRule"];
export type ProposalTask = Schemas["ProposalTask"];
export type CommentSide = Schemas["CommentSide"];
export type ReviewComment = Schemas["ReviewComment"];
export type GateName = Schemas["GateName"];
export type GateStatus = Schemas["GateStatusKind"];
/** One gate as the daemon decided it for the signed-in human integrating the version. */
export type Gate = Schemas["ProposalGate"];
export type ConflictKind = Schemas["ConflictKind"];
/** Why a proposal is `conflicted`: a merge conflict with main, or failed integration checks of a serial lane member. */
export type ConflictedReason = Schemas["ConflictedReason"];
/** Where an open member of a serial lane stands. */
export type ProposalLane = Schemas["ProposalLane"];
export type ListedProposal = Schemas["ListedProposal"];
export type ConflictEntry = Schemas["ConflictEntry"];
export type ConflictHunk = Schemas["ConflictHunk"];
export type ConflictFile = Schemas["ConflictFile"];
export type ConflictReport = Schemas["ConflictReportView"];
export type ProposalDetail = Schemas["ProposalDetail"];
export type ComparisonTotals = Schemas["ComparisonTotals"];
/** A line comment, or a comment on the version as a whole when the four range fields are absent. */
export type NewComment = Schemas["AddCommentBody"];
export type NewQuestion = Schemas["AskAuthorBody"];
export type NewReview = Schemas["ReviewBody"];
export type SubmittedReview = Schemas["SubmittedReview"];
export type IntegrationResult = Schemas["IntegrationResult"];
/** One run of the project's checks by fold, with each command's result. */
export type CheckRun = Schemas["CheckRun"];
export type CheckResult = Schemas["CheckResult"];
export type CheckOutcome = Schemas["CheckOutcome"];
export type CheckRunState = Schemas["CheckRunState"];
export type CheckRunReason = Schemas["CheckRunReason"];
/** One file of a proposal version, as a human edit starts from it. */
export type VersionFile = Schemas["FileContentView"];
/** A human's new content for one text file of the version the human read. */
export type NewEdit = Schemas["EditFileBody"];

function base(slug: string, id: string) {
  return { path: { slug, id } };
}

/** One page of proposals: on the first page every open proposal and the ended ones that ended last, on a later page only older ended ones. `next_cursor` is absent on the last page. `waiting_for_you` covers all open proposals. */
export type ProposalList = Schemas["ProposalList"];

/** `cursor` is the `next_cursor` of the page before; leave it out for the first page. */
export async function listProposals(
  slug: string,
  cursor?: string | null,
  signal?: AbortSignal,
): Promise<ProposalList> {
  return unwrap(
    api.GET("/api/v1/projects/{slug}/proposals", {
      signal,
      params: {
        path: { slug },
        ...(cursor ? { query: { cursor } } : {}),
      },
    }),
  );
}

/** The `cursor` that reads the page after `page`; undefined on the last page, which ends the paging. */
export function nextProposalCursor(page: ProposalList): string | undefined {
  return page.next_cursor ?? undefined;
}

/** The proposal with the gate report for the signed-in human and `version`, else the current version; null for a proposal the project does not have. */
export async function getProposal(
  slug: string,
  id: string,
  version?: number,
  signal?: AbortSignal,
): Promise<ProposalDetail | null> {
  try {
    return await unwrap(
      api.GET("/api/v1/projects/{slug}/proposals/{id}", {
        signal,
        params:
          version === undefined
            ? base(slug, id)
            : { ...base(slug, id), query: { version } },
      }),
    );
  } catch (error) {
    if (isApiError(error, "proposal_not_found")) return null;
    throw error;
  }
}

/** Which change of a proposal to read: `version` against its base, or against the earlier version `since`. Both are numbers, so the answer never changes for the same range. */
export interface ChangeRange {
  version: number;
  since: number | null;
}

function rangeQuery(range: ChangeRange) {
  return range.since === null
    ? { version: range.version }
    : { version: range.version, since: range.since };
}

/** The changed files of a version against its base, or of what changed after `since`. */
export async function getProposalChanges(
  slug: string,
  id: string,
  range: ChangeRange,
  signal?: AbortSignal,
): Promise<Comparison> {
  const view = await unwrap(
    api.GET("/api/v1/projects/{slug}/proposals/{id}/diff", {
      signal,
      params: { ...base(slug, id), query: rangeQuery(range) },
    }),
  );
  if (view.view !== "files") {
    throw new ApiError("internal_error", "the daemon sent one file");
  }
  return view;
}

/** The hunks of one changed file of the range. On a change since an earlier version the new side's line numbers are the version's own. */
export async function getProposalFileDiff(
  slug: string,
  id: string,
  range: ChangeRange,
  path: string,
  signal?: AbortSignal,
): Promise<FileDiff> {
  const view = await unwrap(
    api.GET("/api/v1/projects/{slug}/proposals/{id}/diff", {
      signal,
      params: { ...base(slug, id), query: { ...rangeQuery(range), path } },
    }),
  );
  if (view.view !== "file") {
    throw new ApiError("internal_error", "the daemon sent a file list");
  }
  return view;
}

/** Every comment of every version in number order; the screens place them by the version each was written on. */
export async function listComments(
  slug: string,
  id: string,
  signal?: AbortSignal,
): Promise<ReviewComment[]> {
  const { comments } = await unwrap(
    api.GET("/api/v1/projects/{slug}/proposals/{id}/comments", {
      signal,
      params: base(slug, id),
    }),
  );
  return comments;
}

/** The daemon stores the comment as a `comment` review of its own on `comment.version`, the version the human read; another current version rejects with `stale_version`. */
export async function addComment(
  slug: string,
  id: string,
  comment: NewComment,
): Promise<ReviewComment> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/proposals/{id}/comments", {
      params: base(slug, id),
      body: comment,
    }),
  );
}

/** A question to the proposal's author about lines of `question.version`; answers with the stored message. It writes no review and changes no turn. Rejects with the daemon's codes, such as `invalid_comment_range`. */
export async function askAuthor(
  slug: string,
  id: string,
  question: NewQuestion,
): Promise<Schemas["MessageView"]> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/proposals/{id}/questions", {
      params: base(slug, id),
      body: question,
    }),
  );
}

/** A verdict on `review.version`, the version the human read; rejects with the daemon's codes, such as `stale_version` or `empty_review`. */
export async function submitReview(
  slug: string,
  id: string,
  review: NewReview,
): Promise<SubmittedReview> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/proposals/{id}/reviews", {
      params: base(slug, id),
      body: review,
    }),
  );
}

/**
 * The human approves the version on screen and integrates it in one action. `expectedVersion` is that version: when another one is current the daemon refuses with `stale_version`.
 * A conflicting merge rejects with `integration_conflicted`, and the report is on the proposal.
 */
export async function integrateProposal(
  slug: string,
  id: string,
  expectedVersion: number,
): Promise<IntegrationResult> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/proposals/{id}/integrate", {
      params: base(slug, id),
      body: { expected_version: expectedVersion },
    }),
  );
}

/** A named human cancels one running proposal-stage check run; it answers with the runs the cancel ended. Rejects with `check_run_ended` when the run ended first, `check_run_not_found`, or `invalid_request` for an integration run. */
export async function cancelCheckRun(
  slug: string,
  run: string,
): Promise<string[]> {
  const result = await unwrap(
    api.POST("/api/v1/projects/{slug}/check-runs/cancel", {
      params: { path: { slug } },
      body: { run },
    }),
  );
  return result.cancelled;
}

/** One check run with the stored end of each command's output; a proposal lists its runs without the logs. */
export async function getCheckRun(
  slug: string,
  id: string,
  signal?: AbortSignal,
): Promise<CheckRun> {
  return unwrap(
    api.GET("/api/v1/projects/{slug}/check-runs/{id}", {
      signal,
      params: base(slug, id),
    }),
  );
}

/** One file of `version`, the content the edit box starts from. */
export async function getProposalFile(
  slug: string,
  id: string,
  version: number,
  path: string,
  signal?: AbortSignal,
): Promise<VersionFile> {
  return unwrap(
    api.GET("/api/v1/projects/{slug}/proposals/{id}/file", {
      signal,
      params: { ...base(slug, id), query: { version, path } },
    }),
  );
}

/**
 * A human edit of one file of `edit.version`, the version the human read, in a human review. The daemon answers with the new version; another current version rejects with `stale_version`, and a busy task worker with `worker_busy`.
 */
export async function editProposalFile(
  slug: string,
  id: string,
  edit: NewEdit,
): Promise<ProposalVersion> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/proposals/{id}/edits", {
      params: base(slug, id),
      body: edit,
    }),
  );
}

/** Sends `version`, a human edit, for review again: the approvals it kept stop counting. */
export async function sendForReviewAgain(
  slug: string,
  id: string,
  version: number,
): Promise<ProposalSummary> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/proposals/{id}/review-again", {
      params: base(slug, id),
      body: { version },
    }),
  );
}
