import {
  infiniteQueryOptions,
  queryOptions,
  type InfiniteData,
} from "@tanstack/react-query";
import { getCheckLog, nextFrom, type LogRead } from "./checkLog";
import {
  listCheckRuns,
  type CheckRunFilters,
  type CheckRunList,
} from "./checkRuns";
import { getComparison, getFileDiff } from "./diff";
import { RECENT_EVENTS, listAgents } from "./agents";
import { getProjectGit } from "./git";
import { keys } from "./keys";
import { listProposalThreads, listThreads } from "./messages";
import { getProjectNotify, listNotifySends } from "./notify";
import { getProject, listProjects } from "./projects";
import { localDayStart } from "../format/days";
import {
  getProposal,
  getProposalChanges,
  getProposalFile,
  getProposalFileDiff,
  listComments,
  listProposals,
  nextProposalCursor,
  type ProposalList,
  type ChangeRange,
  getCheckRun,
} from "./proposals";
import { getRequest, getThread, listRequests } from "./requests";
import {
  getReviewBatch,
  getReviewBatchDiff,
  getReviewBatchFile,
  getReviewBatchFileDiff,
  listReviewBatches,
} from "./reviews";
import { getSession } from "./session";
import { listStash } from "./stash";
import { getConflictReport } from "./conflicts";
import {
  listNeedsYou,
  listOmpModels,
  listWorkerQuestions,
  listWorkers,
  type WorkerList,
  type WorkerProcess,
} from "./workers";
import { getWorkspace } from "./workspaces";

/** The list of the viewer's day at `now`: the next day reads it again, with the costs of that day. */
export const projectsQuery = (now: number = Date.now()) => {
  const today = localDayStart(now);
  return queryOptions({
    queryKey: keys.projectList(today),
    queryFn: ({ signal }) => listProjects(today, signal),
  });
};

export const projectQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.project(slug),
    queryFn: ({ signal }) => getProject(slug, signal),
  });

export const gitQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.git(slug),
    queryFn: ({ signal }) => getProjectGit(slug, signal),
  });

export const stashQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.stash(slug),
    queryFn: ({ signal }) => listStash(slug, signal),
  });

export const conflictsQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.conflicts(slug),
    queryFn: ({ signal }) => getConflictReport(slug, signal),
  });

export const sessionQuery = () =>
  queryOptions({
    queryKey: keys.session(),
    queryFn: ({ signal }) => getSession(signal),
  });

/** A recorded state never changes; a side that names a workspace or `main-change` is read again when the event stream reports a change. */
export const comparisonQuery = (
  slug: string,
  from: string | undefined,
  to: string,
) =>
  queryOptions({
    queryKey: keys.comparison(slug, from, to),
    queryFn: ({ signal }) => getComparison(slug, from, to, signal),
    staleTime: Infinity,
  });

export const fileDiffQuery = (
  slug: string,
  from: string | undefined,
  to: string,
  path: string,
) =>
  queryOptions({
    queryKey: keys.fileDiff(slug, from, to, path),
    queryFn: ({ signal }) => getFileDiff(slug, from, to, path, signal),
    staleTime: Infinity,
  });

/** The event stream keeps these fresh, so a cached answer never goes stale by time. */
export const agentsQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.agents(slug),
    queryFn: ({ signal }) => listAgents(slug, RECENT_EVENTS, signal),
    staleTime: Infinity,
  });

export const messagesQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.messages(slug),
    queryFn: ({ signal }) => listThreads(slug, signal),
    staleTime: Infinity,
  });

/** A thread the listing did not reach, read by the id of any of its messages. */
export const threadQuery = (slug: string, thread: string) =>
  queryOptions({
    queryKey: keys.messagesThread(slug, thread),
    queryFn: ({ signal }) => getThread(slug, thread, signal),
    staleTime: Infinity,
  });

/** The threads linked to a proposal, which hold the questions about its lines. */
export const proposalThreadsQuery = (slug: string, proposal: string) =>
  queryOptions({
    queryKey: keys.proposalThreads(slug, proposal),
    queryFn: ({ signal }) => listProposalThreads(slug, proposal, signal),
    staleTime: Infinity,
  });

/** The proposal list, page after page: the first page holds every open proposal and the ended ones that ended last, and each later page holds the ended ones that ended before the page above it. */
export const proposalListQuery = (slug: string) =>
  infiniteQueryOptions<
    ProposalList,
    Error,
    InfiniteData<ProposalList, string | null>,
    ReturnType<typeof keys.proposalList>,
    string | null
  >({
    queryKey: keys.proposalList(slug),
    queryFn: ({ pageParam, signal }) => listProposals(slug, pageParam, signal),
    initialPageParam: null,
    getNextPageParam: nextProposalCursor,
    staleTime: Infinity,
  });

export const proposalQuery = (slug: string, id: string) =>
  queryOptions({
    queryKey: keys.proposal(slug, id),
    queryFn: ({ signal }) => getProposal(slug, id, undefined, signal),
    staleTime: Infinity,
  });

/** The proposal as `version` shows it, which carries that version's check runs. */
export const proposalVersionQuery = (
  slug: string,
  id: string,
  version: number,
) =>
  queryOptions({
    queryKey: keys.proposalVersion(slug, id, version),
    queryFn: ({ signal }) => getProposal(slug, id, version, signal),
    staleTime: Infinity,
  });

/** A check run with its logs; the event stream refreshes it when its output grows and when a command or the run ends. */
export const checkRunQuery = (slug: string, run: string) =>
  queryOptions({
    queryKey: keys.checkRun(slug, run),
    queryFn: ({ signal }) => getCheckRun(slug, run, signal),
    staleTime: Infinity,
  });

/** The project's check runs under `filters`, page after page: each page holds the runs older than the last one before it, and only the first carries the queued integrations. */
export const checkRunListQuery = (slug: string, filters: CheckRunFilters) =>
  infiniteQueryOptions<
    CheckRunList,
    Error,
    InfiniteData<CheckRunList>,
    ReturnType<typeof keys.checkRunList>,
    string | null
  >({
    queryKey: keys.checkRunList(slug, filters),
    queryFn: ({ pageParam, signal }) =>
      listCheckRuns(slug, filters, pageParam, signal),
    initialPageParam: null,
    getNextPageParam: (page) => page.next_before,
    staleTime: Infinity,
  });

/** The lines of a command that ended, page after page: each page starts after the last line of the one before. */
export const checkLogQuery = (slug: string, run: string, read: LogRead) =>
  infiniteQueryOptions({
    queryKey: keys.checkLog(
      slug,
      run,
      read.check,
      read.from,
      read.to,
      read.pattern,
    ),
    queryFn: ({ pageParam, signal }) =>
      getCheckLog(slug, run, { ...read, from: pageParam }, signal),
    initialPageParam: read.from,
    getNextPageParam: (page) => nextFrom(page, read),
    staleTime: Infinity,
  });

export const proposalChangesQuery = (
  slug: string,
  id: string,
  range: ChangeRange,
) =>
  queryOptions({
    queryKey: keys.proposalChanges(slug, id, range.version, range.since),
    queryFn: ({ signal }) => getProposalChanges(slug, id, range, signal),
    staleTime: Infinity,
  });

export const proposalFileDiffQuery = (
  slug: string,
  id: string,
  range: ChangeRange,
  path: string,
) =>
  queryOptions({
    queryKey: keys.proposalFileDiff(slug, id, range.version, range.since, path),
    queryFn: ({ signal }) => getProposalFileDiff(slug, id, range, path, signal),
    staleTime: Infinity,
  });

export const proposalFileQuery = (
  slug: string,
  id: string,
  version: number,
  path: string,
) =>
  queryOptions({
    queryKey: keys.proposalFile(slug, id, version, path),
    queryFn: ({ signal }) => getProposalFile(slug, id, version, path, signal),
    staleTime: Infinity,
  });

export const workspaceQuery = (slug: string, id: string) =>
  queryOptions({
    queryKey: keys.workspace(slug, id),
    queryFn: ({ signal }) => getWorkspace(slug, id, signal),
    staleTime: Infinity,
  });

export const proposalCommentsQuery = (slug: string, id: string) =>
  queryOptions({
    queryKey: keys.proposalComments(slug, id),
    queryFn: ({ signal }) => listComments(slug, id, signal),
    staleTime: Infinity,
  });

export const requestsQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.requests(slug),
    queryFn: ({ signal }) => listRequests(slug, signal),
    staleTime: Infinity,
  });

export const requestQuery = (slug: string, id: string) =>
  queryOptions({
    queryKey: keys.request(slug, id),
    queryFn: ({ signal }) => getRequest(slug, id, signal),
    staleTime: Infinity,
  });

export const requestThreadQuery = (slug: string, id: string, thread: string) =>
  queryOptions({
    queryKey: keys.requestThread(slug, id, thread),
    queryFn: ({ signal }) => getThread(slug, thread, signal),
    staleTime: Infinity,
  });

export const workersQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.workers(slug),
    queryFn: ({ signal }) => listWorkers(slug, signal),
    staleTime: Infinity,
  });

/** The part of the workers answer that only the areas, a start of a worker and the settings of the project change. */
export type AreaList = Pick<
  WorkerList,
  "areas" | "main_label" | "main_supervised"
> & {
  /** The area of each worker. */
  workers: Pick<WorkerProcess, "name" | "area">[];
};

/** Who leads which area, for the screens that show nothing else of the workers: under its own key, the turns of the workers do not read it again. */
export const areasQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.areas(slug),
    queryFn: async ({ signal }): Promise<AreaList> => {
      const list = await listWorkers(slug, signal);
      return {
        areas: list.areas,
        main_label: list.main_label,
        main_supervised: list.main_supervised,
        workers: list.workers.map(({ name, area }) => ({ name, area })),
      };
    },
    staleTime: Infinity,
  });

/** omp's own catalog changes only with a sign-in or an omp update on the host, which no event reports; the daemon keeps it for a few minutes. */
export const ompModelsQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.ompModels(slug),
    queryFn: ({ signal }) => listOmpModels(slug, signal),
    staleTime: 60_000,
  });

export const workerQuestionsQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.workerQuestions(slug),
    queryFn: ({ signal }) => listWorkerQuestions(slug, signal),
    staleTime: Infinity,
  });

/** The items of Needs you; `needsYouPeopleQuery` reads the same answer. */
export const needsYouQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.needsYou(slug),
    queryFn: ({ signal }) => listNeedsYou(slug, signal),
    staleTime: Infinity,
    select: (list) => list.items,
  });

/** The items of Needs you by the person who answers them, from the same read as `needsYouQuery`. */
export const needsYouPeopleQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.needsYou(slug),
    queryFn: ({ signal }) => listNeedsYou(slug, signal),
    staleTime: Infinity,
    select: (list) => list.people ?? [],
  });

export const reviewBatchesQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.reviewBatches(slug),
    queryFn: ({ signal }) => listReviewBatches(slug, signal),
    staleTime: Infinity,
  });

export const reviewBatchQuery = (slug: string, id: string) =>
  queryOptions({
    queryKey: keys.reviewBatch(slug, id),
    queryFn: ({ signal }) => getReviewBatch(slug, id, signal),
    staleTime: Infinity,
  });

export const reviewBatchDiffQuery = (slug: string, id: string) =>
  queryOptions({
    queryKey: keys.reviewBatchDiff(slug, id),
    queryFn: ({ signal }) => getReviewBatchDiff(slug, id, signal),
    staleTime: Infinity,
  });

export const reviewBatchFileDiffQuery = (
  slug: string,
  id: string,
  path: string,
) =>
  queryOptions({
    queryKey: keys.reviewBatchFileDiff(slug, id, path),
    queryFn: ({ signal }) => getReviewBatchFileDiff(slug, id, path, signal),
    staleTime: Infinity,
  });

export const reviewBatchFileQuery = (slug: string, id: string, path: string) =>
  queryOptions({
    queryKey: keys.reviewBatchFile(slug, id, path),
    queryFn: ({ signal }) => getReviewBatchFile(slug, id, path, signal),
    staleTime: Infinity,
  });

export const projectNotifyQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.notify(slug),
    queryFn: ({ signal }) => getProjectNotify(slug, signal),
  });

export const notifySendsQuery = (slug: string, target: string) =>
  queryOptions({
    queryKey: keys.notifySends(slug, target),
    queryFn: ({ signal }) => listNotifySends(slug, target, signal),
  });
