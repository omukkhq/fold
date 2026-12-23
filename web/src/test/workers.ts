import type {
  ReviewBatch,
  ReviewBatchDiff,
  ReviewBatchMember,
} from "@/api/reviews";
import type { ProposalSummary } from "@/api/proposals";
import type {
  AreaEntry,
  NeedsYouItem,
  ProviderAccount,
  WorkerList,
  WorkerProcess,
  WorkerQuestion,
  WorkerRuntime,
} from "@/api/workers";

export function workerProcess(
  name: string,
  fields: Partial<WorkerProcess> = {},
): WorkerProcess {
  return {
    name,
    role: "area_lead",
    area: "web",
    state: "working",
    planned_runtime: "claude",
    model: "opus",
    tasks: [],
    proposals: [],
    started_by: "human:tanim",
    started_at: 1_760_000_000_000,
    stopped_at: null,
    turns: 61,
    cost_micro_usd: 5_870_000,
    cache_read_tokens: 910,
    cache_write_tokens: 90,
    context_tokens: 164_000,
    exit_code: null,
    failed_reason: null,
    last_error: null,
    last_error_at: null,
    failed_turns: 0,
    model_unreachable: false,
    work_moved_on: false,
    waits_for: null,
    wait_reset: null,
    wait_resets_at: null,
    hint: null,
    cache_ttl: "1h",
    older_fold: false,
    session_id: "0f8e2c1a-5b7d-4c3e-9a1f-2d4b6c8e0a13",
    previous_sessions: [],
    parked: null,
    transcript:
      "/home/tanim/.claude/projects/-home-tanim-ledger/0f8e2c1a-5b7d-4c3e-9a1f-2d4b6c8e0a13.jsonl",
    ...fields,
  };
}

/** An area without a lead or a profile. */
export function areaEntry(
  name: string,
  label: string,
  fields: Partial<AreaEntry> = {},
): AreaEntry {
  return {
    name,
    label,
    lead: null,
    instructions: null,
    model: null,
    mcp: null,
    deny_commands: null,
    ...fields,
  };
}

/** One provider's selection as the daemon lists it: `default` is each harness's own login, and every other name holds a login of `runtime`. */
export function providerAccount(
  provider: string,
  account: string,
  accounts: string[],
  runtime: WorkerRuntime = provider === "anthropic" ? "claude" : "omp",
): ProviderAccount {
  return {
    provider,
    account,
    accounts,
    choices: accounts.map((name) => ({
      name,
      runtimes: name === "default" ? [] : [runtime],
      usable: true,
      logins: [],
    })),
    runtimes: [runtime],
  };
}

/** The Anthropic selection follows `account` unless the test names the providers. */
export function workerList(fields: Partial<WorkerList> = {}): WorkerList {
  const account = fields.account ?? {
    account: "default",
    accounts: ["default"],
  };
  return {
    areas: [],
    main_label: "main",
    workers: [],
    roles: [],
    limits: { reviewer: 3, task_worker: 4, max_per_area: null },
    pause: { paused_since: null, paused_by: null },
    team: { mode: "standard", set_by: null, set_at: null },
    knowledge: { enabled: false, set_by: null, set_at: null },
    main_supervised: false,
    account,
    providers: [
      providerAccount("anthropic", account.account, account.accounts),
    ],
    runtimes: [
      {
        runtime: "claude",
        provider: "anthropic",
        requires_model: false,
        efforts: ["low", "medium", "high", "xhigh", "max"],
      },
      {
        runtime: "omp",
        provider: null,
        requires_model: true,
        efforts: ["minimal", "low", "medium", "high", "xhigh", "max"],
      },
    ],
    ...fields,
  };
}

export function permissionQuestion(
  fields: Partial<WorkerQuestion> = {},
): WorkerQuestion {
  return {
    id: "pq-3",
    worker: "web-worker",
    tool: "Bash",
    input: {},
    asked_at: 1_760_000_000_000,
    answer: null,
    ...fields,
  };
}

export function needsItem(fields: Partial<NeedsYouItem> = {}): NeedsYouItem {
  return {
    kind: "question",
    screen: "messages",
    since: 1_760_000_000_000,
    message: null,
    thread: null,
    question: null,
    agent: null,
    tool: null,
    task: null,
    proposal: null,
    request: null,
    human: null,
    humans: [],
    choices: [],
    header: null,
    questions: 0,
    title: null,
    reason: null,
    commit: null,
    paths: [],
    target: null,
    agents: [],
    activity: null,
    limit: null,
    account: null,
    reset: null,
    resets_at: null,
    reset_seen_at: null,
    actions: [],
    action: null,
    ...fields,
  };
}

export function member(
  proposal: string,
  fields: Partial<ReviewBatchMember> = {},
): ReviewBatchMember {
  return {
    proposal,
    task: "T-12",
    position: 1,
    version: 1,
    current_version: 1,
    in_batch: true,
    since: null,
    proposal_state: "open",
    ...fields,
  };
}

export function batch(fields: Partial<ReviewBatch> = {}): ReviewBatch {
  return {
    id: "rb-3",
    holder: "review-b3",
    state: "open",
    created_at: 1_760_000_000_000,
    submitted_at: null,
    closed_at: null,
    checkout: null,
    comments: [],
    members: [],
    verdicts: [],
    integration: {
      state: "not_submitted",
      pending: [],
      members: [],
      queued: false,
      updating: [],
      outcome: null,
      run: null,
      revisions: [],
    },
    ...fields,
  };
}

export function proposalSummary(
  id: string,
  fields: Partial<ProposalSummary> = {},
): ProposalSummary {
  return {
    id,
    task: "T-12",
    title: `Proposal ${id}`,
    author: "web-worker",
    state: "open",
    current_version: 1,
    latest_verdict: null,
    review_claim: null,
    turn: "with_reviewer",
    conflicted: false,
    checks_failed: false,
    human_review: null,
    human_approval: "not_required",
    human_approval_kept: false,
    close_reason: null,
    closed_at: null,
    created_at: 1_760_000_000_000,
    updated_at: 1_760_000_000_000,
    integration_queued: false,
    ...fields,
  };
}

/** The merged change of `rb-3`: main r17 with P-3 v2 and P-4 v1 merged onto it, adding nothing until `files` says. */
export function batchDiff(
  fields: Partial<ReviewBatchDiff> = {},
): ReviewBatchDiff {
  const files = fields.files ?? [];
  return {
    batch: "rb-3",
    basis: "merged",
    base: "r17",
    head: null,
    members: [
      { proposal: "P-3", version: 2 },
      { proposal: "P-4", version: 1 },
    ],
    conflict: null,
    files,
    totals: {
      files: files.length,
      added_lines: files.reduce((n, f) => n + f.added_lines, 0),
      removed_lines: files.reduce((n, f) => n + f.removed_lines, 0),
    },
    ...fields,
  };
}
