/**
 * Task, proposal and workspace keys take the public ids (`T-12`, `P-3`, `ws-9`) that the API and the event stream carry.
 * Every key of project data starts with the slug, so one prefix invalidates or cancels a whole project.
 * Host keys start with "@", which no slug can, so a project named "projects" never shares their prefix.
 */
export const keys = {
  projects: () => ["@projects"] as const,
  /** The list read on the viewer's day that starts at `day`, under the projects prefix: its cost of today and of the last seven days moves at midnight. */
  projectList: (day: number) => ["@projects", day] as const,
  session: () => ["@session"] as const,
  humans: () => ["@humans"] as const,
  project: (slug: string) => [slug, "project"] as const,
  board: (slug: string) => [slug, "board"] as const,
  /** A board invalidation refreshes every scope; a patch of the full board does not describe the scoped Done windows. */
  boardScopes: (slug: string) => [slug, "board", "scope"] as const,
  boardScope: (slug: string, scope: object) =>
    [slug, "board", "scope", scope] as const,
  goals: (slug: string) => [slug, "goals"] as const,
  goalProgress: (slug: string, goal: string, version?: number) =>
    version === undefined
      ? ([slug, "goal-progress", goal] as const)
      : ([slug, "goal-progress", goal, version] as const),
  goal: (slug: string, goal: string) => [slug, "goal", goal] as const,
  /** Under the goal's progress, so every goal event refreshes it too. */
  goalCancelPreview: (slug: string, goal: string) =>
    [slug, "goal-progress", goal, "cancel-preview"] as const,
  /** The draft is immutable, but its decision and the currently active version can change. */
  goalVersions: (slug: string, goal: string) =>
    [slug, "goal-version", goal] as const,
  goalVersion: (slug: string, goal: string, version: number) =>
    [slug, "goal-version", goal, version] as const,
  /** Every goal event and every plan or milestone event read a goal's history again, since it lists publications and returns too. */
  goalHistory: (slug: string, goal: string) =>
    [slug, "goal-history", goal] as const,
  milestones: (slug: string) => [slug, "milestone"] as const,
  milestone: (slug: string, id: string) => [slug, "milestone", id] as const,
  /** Under the adoption prefix, so a refused adoption reads every preview of the milestone again. */
  adoptionPreview: (
    slug: string,
    goal: string,
    milestone: string,
    tasks: string,
  ) => [slug, "adoption-preview", goal, milestone, tasks] as const,
  task: (slug: string, task: string) => [slug, "task", task] as const,
  taskOwnership: (slug: string, task: string) =>
    [slug, "task", task, "ownership"] as const,
  activity: (slug: string) => [slug, "activity"] as const,
  /** A comparison without `from` is a state against its base. `from` sits at index 2 and `to` at index 3 of both diff keys, where the event stream finds the diffs a change makes stale. */
  comparison: (slug: string, from: string | undefined, to: string) =>
    [slug, "comparison", from ?? null, to] as const,
  fileDiff: (
    slug: string,
    from: string | undefined,
    to: string,
    path: string,
  ) => [slug, "file-diff", from ?? null, to, path] as const,
  /** The prefix of every proposal list read, which the event stream refreshes. */
  proposals: (slug: string) => [slug, "proposals"] as const,
  /** The pages of the proposal list, under the proposals prefix. */
  proposalList: (slug: string) => [slug, "proposals", "list"] as const,
  /** A run's results and the stored ends of its logs change with a `checks.*` event, and the output of its running command with a `checks_output` frame; both name the run. */
  checkRun: (slug: string, run: string) => [slug, "check-run", run] as const,
  /** The prefix of every check run read. */
  checkRuns: (slug: string) => [slug, "check-run"] as const,
  /** The pages of the project's run list under one filter set. It is outside the check run prefix: the list shows no output, so a `checks_output` frame never makes it stale, and only the stored `checks.*` events and the integration queue's events change it. */
  checkRunList: (slug: string, filters: object) =>
    [slug, "check-run-list", filters] as const,
  /** The prefix of every run list. */
  checkRunLists: (slug: string) => [slug, "check-run-list"] as const,
  /** Lines of the whole log of a command that ended. It is outside the check run prefix: those lines never change, so no event refreshes them. */
  checkLog: (
    slug: string,
    run: string,
    check: string,
    from: number,
    to: number | null,
    pattern: string | null,
  ) => [slug, "check-log", run, check, from, to, pattern] as const,
  proposal: (slug: string, proposal: string) =>
    [slug, "proposal", proposal] as const,
  /** The prefix of every proposal page, for an event that changes several proposals at once. */
  proposalPages: (slug: string) => [slug, "proposal"] as const,
  /** An earlier version of the proposal, for its check runs. It is outside the proposal prefix, so only an event that names the version refreshes it, not every event of the proposal. */
  proposalVersion: (slug: string, proposal: string, version: number) =>
    [slug, "proposalVersion", proposal, version] as const,
  /** Under the proposal prefix, so every event and write that refreshes the proposal also refreshes its comments. */
  proposalComments: (slug: string, proposal: string) =>
    [slug, "proposal", proposal, "comments"] as const,
  /** Outside the proposal prefix: a change between two version numbers never changes, so no event refreshes it. */
  proposalChanges: (
    slug: string,
    proposal: string,
    version: number,
    since: number | null,
  ) => [slug, "proposal-diff", proposal, version, since] as const,
  proposalFileDiff: (
    slug: string,
    proposal: string,
    version: number,
    since: number | null,
    path: string,
  ) => [slug, "proposal-diff", proposal, version, since, path] as const,
  /** Outside the proposal prefix: a file of a version never changes. */
  proposalFile: (
    slug: string,
    proposal: string,
    version: number,
    path: string,
  ) => [slug, "proposal-file", proposal, version, path] as const,
  requests: (slug: string) => [slug, "requests"] as const,
  /** The prefix of every request read, for an event that changes who may decide a request without naming it. */
  requestAll: (slug: string) => [slug, "request"] as const,
  request: (slug: string, request: string) =>
    [slug, "request", request] as const,
  /** Under the request prefix, so every event and write that refreshes the request also refreshes its clarification thread. */
  requestThread: (slug: string, request: string, thread: string) =>
    [slug, "request", request, "thread", thread] as const,
  events: (slug: string) => [slug, "events"] as const,
  agents: (slug: string) => [slug, "agents"] as const,
  /** Under the agents prefix, so every event that invalidates the agents also refreshes the agent chips of the top bar. */
  agentBar: (slug: string) => [slug, "agents", "bar"] as const,
  /** Under the agents prefix, so the feedback box's readers refresh with the agents and workers. */
  taskReaders: (slug: string, task: string) =>
    [slug, "agents", "readers", task] as const,
  labels: (slug: string) => [slug, "labels"] as const,
  /** Candidate lists, exact-version decisions and milestone plan history. */
  planCandidates: (slug: string) => [slug, "plan-candidates"] as const,
  /** The prefix of the published plan reads; only a task created or deleted changes them. */
  taskPlans: (slug: string) => [slug, "task-plans"] as const,
  /** Under the plans prefix: the plan one task came from. */
  taskPlan: (slug: string, task: string) => [slug, "task-plans", task] as const,
  /** Every task that is not archived, outside the task read prefix. */
  taskList: (slug: string) => [slug, "task-list"] as const,
  messages: (slug: string) => [slug, "messages"] as const,
  mainStatus: (slug: string) => [slug, "messages", "main-status"] as const,
  mainThreads: (slug: string) => [slug, "messages", "main"] as const,
  mainDraft: (slug: string, human: string, thread: string | null) =>
    [slug, "main-draft", human, thread] as const,
  taskMessages: (slug: string, task: string) =>
    [slug, "messages", "task", task] as const,
  /** Under the messages prefix, so every message event refreshes the questions a proposal's diff marks. */
  proposalThreads: (slug: string, proposal: string) =>
    [slug, "messages", "proposal", proposal] as const,
  /** Under the messages prefix, so a thread read on its own refreshes with the list. */
  messagesThread: (slug: string, thread: string) =>
    [slug, "messages", "thread", thread] as const,
  /** The prefix of every thread read on its own. */
  messagesThreads: (slug: string) => [slug, "messages", "thread"] as const,
  repository: (slug: string) => [slug, "repository"] as const,
  /** Under the repository prefix, so a write that refreshes the repository also refreshes the shared paths. */
  shared: (slug: string) => [slug, "repository", "shared"] as const,
  /** Under the shared prefix, so every event of shared files refreshes the changed files' sizes and times. */
  sharedChanges: (slug: string) =>
    [slug, "repository", "shared", "changes"] as const,
  /** Under the repository prefix, so every change of the folder or of main reads the folder's diff again. */
  folderDiff: (slug: string) => [slug, "repository", "folder-diff"] as const,
  folderFileDiff: (slug: string, path: string) =>
    [slug, "repository", "folder-diff", path] as const,
  /** Outside the repository prefix: a revision never changes, so no integration refreshes its trees and files. */
  revisionTree: (slug: string, revision: string, dir: string) =>
    [slug, "revision-tree", revision, dir] as const,
  revisionFile: (slug: string, revision: string, path: string) =>
    [slug, "revision-file", revision, path] as const,
  /** Outside the repository prefix, like the trees: a revision's path list never changes. */
  revisionPaths: (slug: string, revision: string) =>
    [slug, "revision-paths", revision] as const,
  git: (slug: string) => [slug, "git"] as const,
  stash: (slug: string) => [slug, "stash"] as const,
  conflicts: (slug: string) => [slug, "conflicts"] as const,
  /** Every task read of the project, under one prefix. */
  tasks: (slug: string) => [slug, "task"] as const,
  workspaces: (slug: string) => [slug, "workspaces"] as const,
  /** Under the workspaces prefix, so each workspace, checkpoint and changeset event refreshes the work that waits for main. */
  waitingChanges: (slug: string) =>
    [slug, "workspaces", "waiting-changes"] as const,
  workspace: (slug: string, workspace: string) =>
    [slug, "workspace", workspace] as const,
  /** Live working state, written only by the event stream. */
  workspaceLive: (slug: string, workspace: string) =>
    [slug, "workspace-live", workspace] as const,
  /** Under the workspaces prefix, so every event that refreshes the workspaces also refreshes the review checkouts. */
  reviewCheckouts: (slug: string) =>
    [slug, "workspaces", "review-checkouts"] as const,
  /** The directory listings of a workspace, which a change of its working files makes stale. */
  workspaceTrees: (slug: string, workspace: string) =>
    [slug, "workspace", workspace, "tree"] as const,
  workspaceLiveAll: (slug: string) => [slug, "workspace-live"] as const,
  workers: (slug: string) => [slug, "workers"] as const,
  /** Outside the workers prefix: the turns of the workers change no area. */
  areas: (slug: string) => [slug, "areas"] as const,
  ompModels: (slug: string) => [slug, "omp-models"] as const,
  workerQuestions: (slug: string) => [slug, "worker-questions"] as const,
  /** Each worker's latest step, written only by the event stream. */
  workerSteps: (slug: string) => [slug, "worker-steps"] as const,
  needsYou: (slug: string) => [slug, "needs-you"] as const,
  /** Every cost read of the project, under one prefix, which the end of a worker's turn refreshes. */
  cost: (slug: string) => [slug, "cost"] as const,
  /** `since` is the range's start, so a range that starts at the viewer's midnight is read again once the day changes. */
  projectCost: (slug: string, range: string, since: number | null) =>
    [slug, "cost", "project", range, since] as const,
  taskCost: (slug: string, task: string) =>
    [slug, "cost", "task", task] as const,
  goalCost: (slug: string, goal: string) =>
    [slug, "cost", "goal", goal] as const,
  /** The usage of each host login across the daemon's projects, read for one project's Cost tab: under its cost prefix, since the end of that project's turns changes it. */
  connectionUsage: (slug: string, range: string, since: number | null) =>
    [slug, "cost", "connections", range, since] as const,
  /** Under the cost prefix: the end of a worker's turn changes an arm's numbers. */
  experiments: (slug: string) => [slug, "cost", "experiments"] as const,
  knowledge: (slug: string) => [slug, "knowledge"] as const,
  reviewBatches: (slug: string) => [slug, "review-batches"] as const,
  /** Under the batches prefix, so every event that refreshes the batches also refreshes the open batch. */
  reviewBatch: (slug: string, batch: string) =>
    [slug, "review-batches", batch] as const,
  /** Under the batch, so every event that refreshes the batch also builds its merged change again. */
  reviewBatchDiff: (slug: string, batch: string) =>
    [slug, "review-batches", batch, "diff"] as const,
  reviewBatchFileDiff: (slug: string, batch: string, path: string) =>
    [slug, "review-batches", batch, "diff", path] as const,
  /** Under the batch, so a moved main reads the merged side's file again with the merged change. */
  reviewBatchFile: (slug: string, batch: string, path: string) =>
    [slug, "review-batches", batch, "file", path] as const,
  /** The workspaces a stored event ended since the last snapshot, written only by the event stream. */
  endedWorkspaces: (slug: string) => [slug, "ended-workspaces"] as const,
  /** The prefix of the send logs too. `notify.target_changed` refreshes it; a person's rotation, host switch and web address change name no event, so their own write refreshes it. */
  notify: (slug: string) => [slug, "notify"] as const,
  notifySends: (slug: string, target: string) =>
    [slug, "notify", "sends", target] as const,
};
