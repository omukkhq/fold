import { QueryClient } from "@tanstack/react-query";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { agentBarQuery } from "./agentBar";
import { boardQuery } from "./board";
import { projectCostQuery, taskCostQuery } from "./cost";
import {
  goalProgressQuery,
  goalQuery,
  goalsQuery,
  milestoneQuery,
} from "./goals";
import { humansQuery } from "./humans";
import { mainStatusQuery, mainThreadsQuery } from "./messages";
import {
  allPlansQuery,
  milestonePlansQuery,
  pendingPlansQuery,
  planCandidateQuery,
} from "./planCandidates";
import { planOfTaskQuery, taskPlansQuery } from "./plans";
import {
  agentsQuery,
  checkLogQuery,
  checkRunListQuery,
  checkRunQuery,
  comparisonQuery,
  fileDiffQuery,
  gitQuery,
  messagesQuery,
  needsYouQuery,
  notifySendsQuery,
  projectNotifyQuery,
  projectQuery,
  projectsQuery,
  proposalChangesQuery,
  proposalCommentsQuery,
  proposalFileDiffQuery,
  proposalFileQuery,
  proposalQuery,
  proposalListQuery,
  proposalThreadsQuery,
  proposalVersionQuery,
  requestQuery,
  requestsQuery,
  requestThreadQuery,
  reviewBatchDiffQuery,
  reviewBatchesQuery,
  reviewBatchFileDiffQuery,
  reviewBatchFileQuery,
  reviewBatchQuery,
  sessionQuery,
  stashQuery,
  threadQuery,
  workerQuestionsQuery,
  workersQuery,
  workspaceQuery,
} from "./queries";
import {
  fileQuery,
  folderDiffQuery,
  folderFileDiffQuery,
  pathsQuery,
  repositoryQuery,
  revisionQuery,
  revisionsQuery,
  sharedChangesQuery,
  sharedQuery,
  treeQuery,
  waitingChangesQuery,
  workspaceTreeQuery,
} from "./repositoryQueries";
import {
  labelsQuery,
  taskListQuery,
  taskMessagesQuery,
  taskQuery,
  taskReadersQuery,
} from "./tasks";

const S = "demo";
const RANGE = { version: 2, since: null };
const LOG = { check: "test", from: 1, to: null, pattern: null };

/** Each query factory of the API, started on a fresh client. */
const QUERIES: [string, (client: QueryClient) => Promise<unknown>][] = [
  ["projectsQuery", (c) => c.query(projectsQuery(0))],
  ["projectQuery", (c) => c.query(projectQuery(S))],
  ["goalsQuery", (c) => c.infiniteQuery(goalsQuery(S))],
  ["goalQuery", (c) => c.query(goalQuery(S, "G-1"))],
  ["goalQuery of a version", (c) => c.query(goalQuery(S, "G-1", 2))],
  ["goalProgressQuery", (c) => c.query(goalProgressQuery(S, "G-7", 1))],
  ["milestoneQuery", (c) => c.query(milestoneQuery(S, "MS-1"))],
  ["pendingPlansQuery", (c) => c.query(pendingPlansQuery(S))],
  ["allPlansQuery", (c) => c.infiniteQuery(allPlansQuery(S))],
  ["planCandidateQuery", (c) => c.query(planCandidateQuery(S, "queue", 2))],
  ["milestonePlansQuery", (c) => c.query(milestonePlansQuery(S, "MS-1"))],
  ["gitQuery", (c) => c.query(gitQuery(S))],
  ["stashQuery", (c) => c.query(stashQuery(S))],
  ["sessionQuery", (c) => c.query(sessionQuery())],
  ["comparisonQuery", (c) => c.query(comparisonQuery(S, "r1", "r2"))],
  [
    "comparisonQuery of a workspace",
    (c) => c.query(comparisonQuery(S, undefined, "ws-1")),
  ],
  ["fileDiffQuery", (c) => c.query(fileDiffQuery(S, "r1", "r2", "a"))],
  ["agentsQuery", (c) => c.query(agentsQuery(S))],
  ["agentBarQuery", (c) => c.query(agentBarQuery(S))],
  ["messagesQuery", (c) => c.query(messagesQuery(S))],
  ["mainStatusQuery", (c) => c.query(mainStatusQuery(S))],
  ["mainThreadsQuery", (c) => c.query(mainThreadsQuery(S))],
  ["threadQuery", (c) => c.query(threadQuery(S, "m-1"))],
  ["proposalThreadsQuery", (c) => c.query(proposalThreadsQuery(S, "P-1"))],
  ["proposalListQuery", (c) => c.infiniteQuery(proposalListQuery(S))],
  ["proposalQuery", (c) => c.query(proposalQuery(S, "P-1"))],
  ["proposalVersionQuery", (c) => c.query(proposalVersionQuery(S, "P-1", 2))],
  ["checkRunQuery", (c) => c.query(checkRunQuery(S, "cr-1"))],
  ["checkRunListQuery", (c) => c.infiniteQuery(checkRunListQuery(S, {}))],
  ["checkLogQuery", (c) => c.infiniteQuery(checkLogQuery(S, "cr-1", LOG))],
  [
    "proposalChangesQuery",
    (c) => c.query(proposalChangesQuery(S, "P-1", RANGE)),
  ],
  [
    "proposalFileDiffQuery",
    (c) => c.query(proposalFileDiffQuery(S, "P-1", RANGE, "a")),
  ],
  ["proposalFileQuery", (c) => c.query(proposalFileQuery(S, "P-1", 2, "a"))],
  ["workspaceQuery", (c) => c.query(workspaceQuery(S, "ws-1"))],
  ["proposalCommentsQuery", (c) => c.query(proposalCommentsQuery(S, "P-1"))],
  ["requestsQuery", (c) => c.query(requestsQuery(S))],
  ["requestQuery", (c) => c.query(requestQuery(S, "RQ-1"))],
  ["requestThreadQuery", (c) => c.query(requestThreadQuery(S, "RQ-1", "m-1"))],
  ["workersQuery", (c) => c.query(workersQuery(S))],
  ["workerQuestionsQuery", (c) => c.query(workerQuestionsQuery(S))],
  ["needsYouQuery", (c) => c.query(needsYouQuery(S))],
  ["reviewBatchesQuery", (c) => c.query(reviewBatchesQuery(S))],
  ["reviewBatchQuery", (c) => c.query(reviewBatchQuery(S, "rb-1"))],
  ["reviewBatchDiffQuery", (c) => c.query(reviewBatchDiffQuery(S, "rb-1"))],
  [
    "reviewBatchFileDiffQuery",
    (c) => c.query(reviewBatchFileDiffQuery(S, "rb-1", "a")),
  ],
  [
    "reviewBatchFileQuery",
    (c) => c.query(reviewBatchFileQuery(S, "rb-1", "a")),
  ],
  ["projectNotifyQuery", (c) => c.query(projectNotifyQuery(S))],
  ["notifySendsQuery", (c) => c.query(notifySendsQuery(S, "nt-1"))],
  ["repositoryQuery", (c) => c.query(repositoryQuery(S))],
  ["sharedQuery", (c) => c.query(sharedQuery(S))],
  ["folderDiffQuery", (c) => c.query(folderDiffQuery(S))],
  ["folderFileDiffQuery", (c) => c.query(folderFileDiffQuery(S, "a"))],
  ["sharedChangesQuery", (c) => c.query(sharedChangesQuery(S))],
  ["revisionsQuery", (c) => c.query(revisionsQuery(S))],
  ["revisionQuery", (c) => c.query(revisionQuery(S, "r1"))],
  ["treeQuery", (c) => c.query(treeQuery(S, "r1", ""))],
  ["pathsQuery", (c) => c.query(pathsQuery(S, "r1"))],
  ["fileQuery", (c) => c.query(fileQuery(S, "r1", "a"))],
  ["waitingChangesQuery", (c) => c.query(waitingChangesQuery(S))],
  ["workspaceTreeQuery", (c) => c.query(workspaceTreeQuery(S, "ws-1", ""))],
  ["taskQuery", (c) => c.query(taskQuery(S, "T-1"))],
  ["taskListQuery", (c) => c.query(taskListQuery(S))],
  ["taskMessagesQuery", (c) => c.query(taskMessagesQuery(S, "T-1"))],
  ["labelsQuery", (c) => c.query(labelsQuery(S))],
  ["taskReadersQuery", (c) => c.query(taskReadersQuery(S, "T-1"))],
  ["projectCostQuery", (c) => c.query(projectCostQuery(S, "today", 0))],
  ["taskCostQuery", (c) => c.query(taskCostQuery(S, "T-1"))],
  ["taskPlansQuery", (c) => c.query(taskPlansQuery(S))],
  ["planOfTaskQuery", (c) => c.query(planOfTaskQuery(S, "T-1"))],
  ["boardQuery", (c) => c.query(boardQuery(S))],
  ["humansQuery", (c) => c.query(humansQuery())],
];

let requests: Request[];

beforeEach(() => {
  requests = [];
  // A request that the daemon never answers ends only when its signal aborts.
  vi.stubGlobal(
    "fetch",
    (request: Request) =>
      new Promise<Response>((_, reject) => {
        requests.push(request);
        request.signal.addEventListener("abort", () => {
          reject(new DOMException("aborted", "AbortError"));
        });
      }),
  );
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("API query functions", () => {
  it.each(QUERIES)(
    "%s passes React Query's signal to its request",
    async (_name, start) => {
      const client = new QueryClient();
      void start(client).catch(() => undefined);
      await vi.waitFor(() => {
        expect(requests).toHaveLength(1);
      });
      expect(requests[0]?.signal.aborted).toBe(false);
      await client.cancelQueries();
      expect(requests[0]?.signal.aborted).toBe(true);
    },
  );
});
