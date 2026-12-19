import type { KnowledgeEntry } from "@/api/knowledge";

/** An unverified observation of the whole project from T-2, as the daemon lists it. */
export function knowledgeEntry(
  fields: Partial<KnowledgeEntry> = {},
): KnowledgeEntry {
  return {
    id: "K-1",
    kind: "observation",
    status: "unverified",
    rule: false,
    title: "Migrations run before the seed",
    body: "The seed reads the orders table.",
    scope: { kind: "project", area: null, goal: null, milestone: null },
    revision: "r3",
    sources: { task: "T-2", proposal: null, comment: null, check_run: null },
    evidence: null,
    recorded_by: "web-worker",
    recorded_at: 1_760_000_000_000,
    supersedes: [],
    decisions: [],
    ...fields,
  };
}
