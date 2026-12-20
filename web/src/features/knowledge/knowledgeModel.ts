import type {
  KnowledgeAction,
  KnowledgeCorrectionBody,
  KnowledgeEntry,
  KnowledgeStatus,
} from "@/api/knowledge";
import { commonText } from "@/format/failure";
import { bareName } from "@/people/names";

/** The groups of the list: what waits for a person first, then what holds, then what ended. */
export type KnowledgeView = "waiting" | "verified" | "ended";

export const VIEWS: readonly { key: KnowledgeView; label: string }[] = [
  { key: "waiting", label: "Waiting for a person" },
  { key: "verified", label: "Verified" },
  { key: "ended", label: "Ended" },
];

export function viewOf(status: KnowledgeStatus): KnowledgeView {
  switch (status) {
    case "unverified":
      return "waiting";
    case "verified":
      return "verified";
    default:
      return "ended";
  }
}

/** The entries of one group, newest first, with a proposed rule before an observation in the waiting group. */
export function entriesOf(
  entries: readonly KnowledgeEntry[],
  view: KnowledgeView,
): KnowledgeEntry[] {
  const shown = entries.filter((entry) => viewOf(entry.status) === view);
  if (view !== "waiting") return shown;
  return [
    ...shown.filter((entry) => entry.kind === "rule"),
    ...shown.filter((entry) => entry.kind !== "rule"),
  ];
}

export function countOf(
  entries: readonly KnowledgeEntry[],
  view: KnowledgeView,
): number {
  return entries.filter((entry) => viewOf(entry.status) === view).length;
}

/** A proposed rule binds no agent until a person verifies it, so the list never shows it as a rule. */
export function kindText(entry: KnowledgeEntry): string {
  if (entry.kind === "observation") return "Observation";
  return entry.rule ? "Project rule" : "Proposed rule";
}

export const STATUS_TEXT: Record<KnowledgeStatus, string> = {
  unverified: "Unverified",
  verified: "Verified",
  rejected: "Rejected",
  retired: "Retired",
  superseded: "Superseded",
};

export function scopeText(entry: KnowledgeEntry): string {
  const { scope } = entry;
  if (scope.area !== null) return `Area ${scope.area}`;
  if (scope.goal !== null) return `Goal ${scope.goal}`;
  if (scope.milestone !== null) return `Milestone ${scope.milestone}`;
  return "Whole project";
}

/** The sources as ids, for example `T-12 · rc-5`, then the revision the entry applies from. */
export function originText(entry: KnowledgeEntry): string {
  const { task, proposal, comment, check_run } = entry.sources;
  const ids = [task, proposal, comment, check_run].filter(
    (id): id is string => id !== null,
  );
  return `From ${ids.join(" · ")} · applies from ${entry.revision} · by ${bareName(entry.recorded_by)}`;
}

/** The decisions a person can take on an entry now; none once it ended. */
export function actionsOf(entry: KnowledgeEntry): KnowledgeAction[] {
  switch (entry.status) {
    case "unverified":
      return ["verify", "reject", "retire", "supersede"];
    case "verified":
      return ["retire", "supersede"];
    default:
      return [];
  }
}

export function actionLabel(
  entry: KnowledgeEntry,
  action: KnowledgeAction,
): string {
  switch (action) {
    case "verify":
      return entry.kind === "rule" ? "Make it a rule" : "Verify";
    case "reject":
      return "Reject";
    case "retire":
      return "Retire";
    case "supersede":
      return "Supersede";
  }
}

/** One line for each decision, oldest first, for example `Verified by ana`. */
export function historyLines(entry: KnowledgeEntry): string[] {
  return entry.decisions.map((decision) => {
    const who = bareName(decision.decided_by);
    const reason = decision.reason ? `: ${decision.reason}` : "";
    switch (decision.action) {
      case "verify":
        return `Verified by ${who}${reason}`;
      case "reject":
        return `Rejected by ${who}${reason}`;
      case "retire":
        return `Retired by ${who}${reason}`;
      case "supersede":
        return `Superseded by ${decision.superseded_by ?? "a newer entry"} (${who})${reason}`;
    }
  });
}

/** The id a person types for a supersession, in its canonical form, or null when it is not an entry id. */
export function parseEntryId(text: string): string | null {
  const match = /^\s*#?k-?([1-9][0-9]{0,9})\s*$/i.exec(text);
  return match?.[1] === undefined ? null : `K-${match[1]}`;
}

/** A sentence for a refused decision, branched on the code. */
export function decisionFailure(code: string | null): string {
  switch (code) {
    case "knowledge_closed":
      return "This entry, or the one that would replace it, has ended. Reload the list.";
    case "not_found":
      return "No entry has that id. Check the replacing entry and try again.";
    case "invalid_id":
      return "Write the replacing entry as K and its number, such as K-7.";
    case "invalid_request":
      return "The daemon refused this decision for this entry. Reload the list.";
    case null:
      return "The request did not reach the daemon. Try again.";
    default:
      return commonText(code) ?? "The daemon refused the decision.";
  }
}

/** The body of a person's correction, trimmed, or null while the title or the text is blank or longer than the daemon takes, which keeps Save off. An empty reason is left out. */
export function correctionBody(
  title: string,
  text: string,
  reason: string,
): KnowledgeCorrectionBody | null {
  const cleanTitle = title.trim();
  const cleanText = text.trim();
  const cleanReason = reason.trim();
  if (
    !cleanTitle ||
    !cleanText ||
    cleanTitle.length > 200 ||
    cleanText.length > 4000 ||
    cleanReason.length > 2000
  ) {
    return null;
  }
  return {
    title: cleanTitle,
    body: cleanText,
    reason: cleanReason ? cleanReason : null,
  };
}

/** A sentence for a refused correction, branched on the code. */
export function correctionFailure(code: string | null): string {
  switch (code) {
    case "knowledge_closed":
      return "This entry has ended, so it takes no correction. Reload the list.";
    case "invalid_request":
      return "The daemon refused this text. Check that the title and the text are not too long.";
    default:
      return decisionFailure(code);
  }
}
