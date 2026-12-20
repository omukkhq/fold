// @vitest-environment jsdom
import { QueryClientProvider } from "@tanstack/react-query";
import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
} from "@tanstack/react-router";
import {
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Suspense, useState } from "react";
import { keys } from "@/api/keys";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { projectsQuery } from "../api/queries";
import { createAppRouter } from "../app/router";
import { createQueryClient } from "../app/queryClient";
import { ThemeProvider } from "../theme/ThemeProvider";
import {
  errorReply,
  shellRoutes,
  stubFetch,
  type StubReply,
  type StubRequest,
} from "../test/stubFetch";
import { needsItem, workerList } from "../test/workers";
import {
  add,
  comparedFile,
  comparison,
  del,
  fileDiff,
  hunk,
} from "../test/diff";
import { requestDetail, requestSummary } from "../test/requests";
import type { RequestSummary } from "../api/requests";
import { ProjectsScreen } from "./projects/ProjectsScreen";
import { RepositoryScreen } from "./repository/RepositoryScreen";
import { NO_FILTER, type HistoryStep } from "./repository/history";
import type { RepositoryView } from "./repository/search";

beforeEach(() => {
  // jsdom has no scrolling; the router restores the scroll position on every navigation.
  vi.spyOn(window, "scrollTo").mockImplementation(() => undefined);
  Element.prototype.scrollIntoView = () => undefined;
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  sharedReply = NOTHING_SHARED;
  extraRoutes = {};
});

function renderAt(path: string) {
  const queryClient = createQueryClient();
  const router = createAppRouter(queryClient);
  const history = createMemoryHistory({ initialEntries: [path] });
  router.update({ history, context: { queryClient } });
  render(
    <ThemeProvider>
      <QueryClientProvider client={queryClient}>
        <RouterProvider router={router} />
      </QueryClientProvider>
    </ThemeProvider>,
  );
  return router;
}

/** A project in fold as the list gives it, open, with no overview. */
function summary(slug: string, name: string) {
  return {
    slug,
    name,
    root: `/home/ana/${slug}`,
    available: true,
    last_used_at: 0,
    removed_at: null as number | null,
    folder: "present",
    overview: null,
  };
}

describe("Projects screen", () => {
  it("lists the projects with counts, agents and head, links an available one to its board and marks one that did not open", async () => {
    stubFetch({
      "GET /api/v1/session": { body: { human: "tanim", authenticated: true } },
      "GET /api/v1/projects": {
        body: {
          projects: [
            {
              ...summary("demo", "Demo"),
              overview: {
                counts: {
                  backlog: 2,
                  todo: 3,
                  in_progress: 4,
                  review: 1,
                  done: 7,
                },
                agents: [{ name: "frontend", presence: "active" }],
                head: "r5",
                last_change_at: Date.now() - 12_000,
                attention: [],
                cost: {
                  all_time_micro_usd: 12_340_000,
                  today_micro_usd: 1_200_000,
                  week_micro_usd: 5_670_000,
                  all_time_reported: true,
                  today_reported: true,
                  week_reported: true,
                },
              },
            },
            { ...summary("archive", "Archive"), available: false },
          ],
        },
      },
    });
    renderAt("/projects");
    const demo = await screen.findByRole("link", { name: /Demo/ });
    expect(demo.getAttribute("href")).toBe("/p/demo");
    expect(within(demo).getByText(/17 tasks/)).toBeTruthy();
    expect(within(demo).getByText(/main r5/)).toBeTruthy();
    expect(within(demo).getByText("@frontend")).toBeTruthy();
    expect(within(demo).getByText(/changed \d+ s ago/)).toBeTruthy();
    expect(within(demo).getByText("$12.34")).toBeTruthy();
    expect(within(demo).getByText("today $1.20 · 7 days $5.67")).toBeTruthy();
    expect(screen.getByText(/^All projects/).textContent).toContain("$12.34");
    expect(screen.getByText("Could not open this project.")).toBeTruthy();
    expect(screen.queryByRole("link", { name: /Archive/ })).toBeNull();
  });

  it("names three agents, says how many more, and gives a screen reader and the tooltip every name", async () => {
    stubFetch({
      "GET /api/v1/session": { body: { human: "tanim", authenticated: true } },
      "GET /api/v1/projects": {
        body: {
          projects: [
            {
              ...summary("demo", "Demo"),
              overview: {
                counts: {
                  backlog: 0,
                  todo: 0,
                  in_progress: 0,
                  review: 0,
                  done: 0,
                },
                agents: ["alpha", "beta", "gamma", "delta"].map((name) => ({
                  name,
                  presence: "active",
                })),
                head: "r1",
                last_change_at: Date.now(),
                attention: [],
                cost: {
                  all_time_micro_usd: 0,
                  today_micro_usd: 0,
                  week_micro_usd: 0,
                  all_time_reported: true,
                  today_reported: true,
                  week_reported: true,
                },
              },
            },
          ],
        },
      },
      "GET /api/v1/projects/demo/git": errorReply(404, "git_not_found"),
    });
    renderAt("/projects");
    const demo = await screen.findByRole("link", {
      name: /@alpha, @beta, @gamma and @delta/,
    });
    const more = within(demo).getByText(/and 1 more/);
    expect(more.getAttribute("aria-hidden")).toBe("true");
    expect(within(demo).queryByText("@delta")).toBeNull();
    expect(more.parentElement?.hasAttribute("title")).toBe(false);
    await userEvent.hover(more);
    expect((await screen.findByRole("tooltip")).textContent).toBe(
      "@alpha, @beta, @gamma and @delta",
    );
  });

  it("searches every project by name, slug or folder, the removed ones too, and adds a removed one back", async () => {
    let removed: number | null = 5;
    const calls = stubFetch({
      "GET /api/v1/session": { body: { human: "tanim", authenticated: true } },
      "GET /api/v1/projects": () => ({
        body: {
          projects: [
            { ...summary("web", "Web shop"), available: false },
            {
              ...summary("old", "Old site"),
              available: removed === null,
              removed_at: removed,
            },
            {
              ...summary("away", "Away"),
              available: false,
              folder: "folder_missing",
            },
          ],
        },
      }),
      "POST /api/v1/projects/old/restore": () => {
        removed = null;
        return { body: { ...summary("old", "Old site") } };
      },
      "GET /api/v1/projects/old/git": errorReply(404, "git_not_found"),
    });
    renderAt("/projects");
    const list = await screen.findByRole("list", { name: "Projects" });
    expect(within(list).getAllByRole("listitem")).toHaveLength(2);
    expect(within(list).queryByText("Old site")).toBeNull();
    expect(within(list).getByText("folder missing")).toBeTruthy();
    expect(within(list).getByText("/home/ana/away")).toBeTruthy();

    await userEvent.type(
      screen.getByRole("searchbox", { name: "Search projects" }),
      "OLD",
    );
    const results = screen.getByRole("list", { name: "Search results" });
    expect(within(results).getAllByRole("listitem")).toHaveLength(1);
    expect(within(results).getByText("removed")).toBeTruthy();
    expect(within(results).getByText("/home/ana/old")).toBeTruthy();
    await userEvent.click(
      within(results).getByRole("button", {
        name: "Add Old site back to fold",
      }),
    );
    expect(
      await within(results).findByRole("button", {
        name: "More for Old site",
      }),
    ).toBeTruthy();
    expect(calls.map((call) => call.method)).toContain("POST");

    await userEvent.clear(screen.getByRole("searchbox"));
    await userEvent.type(screen.getByRole("searchbox"), "nothing");
    expect(
      screen.getByRole("region", { name: "No project matches" }),
    ).toBeTruthy();
  });

  it("removes a project only after the dialog that says its data stays, and shows a refusal there", async () => {
    let refuse = true;
    let removed: number | null = null;
    stubFetch({
      "GET /api/v1/session": { body: { human: "tanim", authenticated: true } },
      "GET /api/v1/projects": () => ({
        body: {
          projects: [
            {
              ...summary("web", "Web shop"),
              available: false,
              removed_at: removed,
            },
          ],
        },
      }),
      "DELETE /api/v1/projects/web": () => {
        if (refuse) {
          return errorReply(409, "project_workers_running");
        }
        removed = 9;
        return { body: { ...summary("web", "Web shop"), removed_at: 9 } };
      },
    });
    renderAt("/projects");
    await userEvent.click(
      await screen.findByRole("button", { name: "More for Web shop" }),
    );
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "Remove from fold…" }),
    );
    const dialog = await screen.findByRole("dialog", {
      name: "Remove Web shop from fold?",
    });
    expect(within(dialog).getByText("/home/ana/web")).toBeTruthy();
    expect(within(dialog).getByText("fld claude")).toBeTruthy();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Remove from fold" }),
    );
    expect((await within(dialog).findByRole("alert")).textContent).toContain(
      "Pause the project's agents",
    );

    refuse = false;
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Remove from fold" }),
    );
    expect(
      await screen.findByRole("region", { name: "No projects yet" }),
    ).toBeTruthy();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("shows the empty state with the next step when there are no projects", async () => {
    const queryClient = createQueryClient();
    queryClient.setQueryData(projectsQuery().queryKey, []);
    render(
      <ThemeProvider>
        <QueryClientProvider client={queryClient}>
          <Suspense>
            <ProjectsScreen />
          </Suspense>
        </QueryClientProvider>
      </ThemeProvider>,
    );
    expect(await screen.findByText("No projects yet")).toBeTruthy();
    expect(
      within(screen.getByRole("region", { name: "No projects yet" })).getByText(
        "fld init <dir>",
      ),
    ).toBeTruthy();
  });
});

const TIME = Date.UTC(2026, 9, 15, 14, 6, 0);

function revision(number: number, fields: Record<string, unknown> = {}) {
  return {
    id: `r${String(number)}`,
    created_at: TIME,
    origin: "proposal",
    author: "frontend/forms",
    parent: number > 1 ? `r${String(number - 1)}` : null,
    proposal: `P-${String(number)}`,
    pull: null,
    task: `T-${String(number)}`,
    title: `Change ${String(number)}`,
    tree: "t",
    ...fields,
  };
}

const REVISIONS = [
  revision(5),
  revision(4, { origin: "pull", pull: "9f2c1ab", proposal: null, task: null }),
  revision(3),
  revision(2),
  revision(1, { origin: "initial", proposal: null, task: null, author: null }),
];

function entry(
  name: string,
  kind: string,
  dir = "",
  size: number | null = 10,
  target?: string,
) {
  return {
    name,
    kind,
    path: dir === "" ? name : `${dir}/${name}`,
    hash: "h",
    size: kind === "directory" ? null : size,
    ...(target === undefined ? {} : { target }),
  };
}

const TREES: Record<string, ReturnType<typeof entry>[]> = {
  "": [
    entry("docs", "directory"),
    entry("README.md", "file"),
    entry("bad\uFFFD.txt", "file"),
    entry("assets", "directory"),
    entry("huge.dat", "file", "", 5_000_000),
  ],
  docs: [entry("latest", "symlink", "docs", 12, "../README.md")],
  assets: [entry("logo.png", "file", "assets", 18_432)],
};

const FILES: Record<string, Record<string, unknown>> = {
  "long.txt": {
    kind: "file",
    binary: false,
    too_large: false,
    text: Array.from({ length: 1001 }, (_, i) => `line ${String(i + 1)}`).join(
      "\n",
    ),
  },
  "README.md": {
    kind: "file",
    binary: false,
    too_large: false,
    text: "A demo project.",
  },
  "docs/latest": {
    kind: "symlink",
    binary: false,
    too_large: false,
    text: "../README.md",
  },
  "assets/logo.png": {
    kind: "file",
    binary: true,
    too_large: false,
    text: null,
    size: 18_432,
  },
  "huge.dat": {
    kind: "file",
    binary: false,
    too_large: true,
    text: null,
    size: 5_000_000,
  },
};

const NOTHING_SHARED: StubReply = {
  body: { shared: [], unseen: [], unseen_count: 0 },
};
let sharedReply: StubReply = NOTHING_SHARED;
/** Routes a repository test adds to, or puts in place of, those of `stubRepository`. */
let extraRoutes: Parameters<typeof stubFetch>[0] = {};

function stubRepository(
  revisions = REVISIONS,
  requests: RequestSummary[] = [],
): StubRequest[] {
  return stubFetch({
    "GET /api/v1/session": { body: { human: "tanim", authenticated: true } },
    "GET /api/v1/projects/demo/requests": () => ({ body: { items: requests } }),
    "POST /api/v1/projects/demo/requests/from-code": (request) => {
      const body = request.body as {
        body: string;
        path: string;
        start_line: number;
        end_line: number;
        revision: string;
      };
      if (body.body === "Refuse it.") {
        return errorReply(422, "invalid_comment_range");
      }
      const made = requestSummary(`RQ-${String(requests.length + 1)}`, {
        code: {
          path: body.path,
          start_line: body.start_line,
          end_line: body.end_line,
          excerpt: "A demo project.",
          excerpt_cut: false,
          revision: body.revision,
          proposal: null,
          version: null,
          side: null,
        },
      });
      requests.push(made);
      return { status: 201, body: requestDetail(made) };
    },
    "GET /api/v1/projects/demo/revisions": {
      body: { revisions, before: null },
    },
    "GET /api/v1/projects/demo/shared": () => sharedReply,
    "GET /api/v1/projects/demo/waiting-changes": { body: { workspaces: [] } },
    "GET /api/v1/projects/demo/folder/diff": {
      body: { view: "files", ...comparison([]) },
    },
    "GET /api/v1/projects/demo/repository": {
      body: {
        head: revisions[0]?.id ?? null,
        main_path: "/srv/demo",
        recent: revisions,
      },
    },
    "GET /api/v1/projects/demo/revisions/r1": {
      body: { revision: REVISIONS[4], files: [], totals: {} },
    },
    "GET /api/v1/projects/demo/revisions/r99": errorReply(
      404,
      "revision_not_found",
    ),
    "GET /api/v1/projects/demo/revisions/r1/tree": {
      body: { path: "", entries: [entry("OLD.md", "file")] },
    },
    "GET /api/v1/projects/demo/revisions/r5/tree": (request) => ({
      body: {
        path: request.search.get("path") ?? "",
        entries: TREES[request.search.get("path") ?? ""] ?? [],
      },
    }),
    "GET /api/v1/projects/demo/revisions/r5/file": (request) => {
      const path = request.search.get("path") ?? "";
      return {
        body: { path, size: 3, hash: "b3c1d2e4f5a60718", ...FILES[path] },
      };
    },
    ...extraRoutes,
  });
}

/** The screen as the route mounts it: the chosen revision lives in the address. */
function renderRepository(
  initial?: string,
  revisions = REVISIONS,
  path?: string,
  requests: RequestSummary[] = [],
  line?: number,
) {
  const calls = stubRepository(revisions, requests);
  const queryClient = createQueryClient();
  repositoryClient = queryClient;
  const root = createRootRoute();
  function Harness() {
    const [revision, setRevision] = useState(initial);
    const [view, setView] = useState<RepositoryView>("files");
    const [filter, setFilter] = useState(NO_FILTER);
    const [step, setStep] = useState<HistoryStep | null>(null);
    return (
      <RepositoryScreen
        slug="demo"
        revision={revision}
        path={path}
        line={line}
        view={view}
        onOpenPath={() => undefined}
        onSelectRevision={setRevision}
        onSelectView={setView}
        historyFilter={filter}
        onHistoryFilter={setFilter}
        historyStep={step}
        onHistoryStep={setStep}
      />
    );
  }
  const repository = createRoute({
    getParentRoute: () => root,
    path: "/",
    component: Harness,
  });
  const diff = createRoute({
    getParentRoute: () => root,
    path: "/p/$slug/diff",
    component: () => <p>Diff</p>,
  });
  const router = createRouter({
    routeTree: root.addChildren([repository, diff]),
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });
  render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  repositoryCalls = calls;
  return router;
}

let repositoryCalls: StubRequest[] = [];
let repositoryClient = createQueryClient();

/** Opens the History tab, where the revision list is. */
async function openHistory() {
  await userEvent.click(await screen.findByRole("tab", { name: "History" }));
  return screen.findByRole("list", { name: "Main revisions" });
}

/** Opens a header panel by its button and gives the panel. */
async function openPanel(name: string | RegExp) {
  await userEvent.click(await screen.findByRole("button", { name }));
  return screen.findByRole("dialog");
}

describe("A project fold removed", () => {
  it("shows the project not-found state, never the load failure, and leads back to a list without it", async () => {
    stubFetch({
      "GET /api/v1/session": { body: { human: "tanim", authenticated: true } },
      "GET /api/v1/projects": {
        body: {
          projects: [{ ...summary("demo", "Demo"), available: false }],
        },
      },
      "GET /api/v1/projects/nobs": errorReply(404, "project_not_found"),
    });
    renderAt("/p/nobs/board");
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Project not found");
    expect(screen.queryByText(/did not arrive/)).toBeNull();
    await userEvent.click(
      screen.getByRole("link", { name: "Back to projects" }),
    );
    expect(await screen.findByText("Demo")).toBeTruthy();
    expect(screen.queryByText("nobs")).toBeNull();
  });

  it("switches an open project screen to the not-found state when the event stream answers project_not_found", async () => {
    let gone = false;
    let endStream: (reply: StubReply) => void = () => undefined;
    const shell = shellRoutes(["demo"]);
    stubFetch({
      ...shell,
      "GET /api/v1/projects/demo": () =>
        gone
          ? errorReply(404, "project_not_found")
          : { body: { slug: "demo", name: "demo", available: true } },
      "GET /api/v1/projects/demo/agents": { body: { agents: [] } },
      "GET /api/v1/projects/demo/workers": { body: workerList() },
      "GET /api/v1/projects/demo/events": () =>
        new Promise<StubReply>((resolve) => {
          endStream = resolve;
        }),
    });
    renderAt("/p/demo/agents");
    expect(
      await screen.findByRole("region", { name: "No agents yet" }),
    ).toBeTruthy();
    expect(screen.queryByText("Project not found")).toBeNull();

    gone = true;
    endStream(errorReply(404, "project_not_found"));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Project not found");
    expect(screen.queryByText(/did not arrive/)).toBeNull();
    expect(screen.queryByRole("region", { name: "No agents yet" })).toBeNull();
  });
});

describe("The project home", () => {
  function goal(id: string, active: number | null) {
    return {
      goal: id,
      version: 1,
      outcome: `Outcome of ${id}`,
      owner: "human:tanim",
      created_by: "human:tanim",
      created_at: 1,
      review: {
        active_version: active,
        submitted_by: null,
        submitted_at: null,
        decision: active === null ? null : "approve",
        decided_by: null,
        decided_at: null,
        reason: null,
      },
    };
  }

  function stubProject(goals: StubReply) {
    stubFetch({
      ...shellRoutes(["demo"]),
      "GET /api/v1/projects/demo/workers": { body: workerList() },
      "GET /api/v1/projects/demo/events": () =>
        new Promise<StubReply>(() => undefined),
      "GET /api/v1/projects/demo/goals": goals,
    });
  }

  it("opens Goals for a project with an approved goal, in place of the bare address", async () => {
    stubProject({ body: { goals: [goal("G-1", 1)], next: null } });
    const router = renderAt("/p/demo");
    await waitFor(() => {
      expect(router.state.location.pathname).toBe("/p/demo/goals");
    });
    expect(
      await screen.findByRole("heading", { name: "Goals", level: 1 }),
    ).toBeTruthy();
    // The redirect replaces the bare address, so Back never returns to it to redirect again.
    expect(router.history.length).toBe(1);
  });

  it("opens the board while no goal is approved, and when the goals cannot be read", async () => {
    // The daemon's `approved` filter leaves the drafts out.
    stubProject({ body: { goals: [], next: null } });
    let router = renderAt("/p/demo");
    await waitFor(() => {
      expect(router.state.location.pathname).toBe("/p/demo/board");
    });
    cleanup();
    stubProject(errorReply(500, "internal"));
    router = renderAt("/p/demo/");
    await waitFor(() => {
      expect(router.state.location.pathname).toBe("/p/demo/board");
    });
  });

  it("keeps a bookmarked screen of a goal-led project", async () => {
    stubProject({ body: { goals: [goal("G-1", 1)], next: null } });
    const router = renderAt("/p/demo/agents");
    expect(
      await screen.findByRole("region", { name: "No agents yet" }),
    ).toBeTruthy();
    expect(router.state.location.pathname).toBe("/p/demo/agents");
  });
});

describe("A not-found inside an open project", () => {
  function stubProject(
    batch: StubReply = errorReply(404, "review_batch_not_found"),
  ) {
    stubFetch({
      ...shellRoutes(["demo"]),
      "GET /api/v1/projects/demo/workers": { body: workerList() },
      "GET /api/v1/projects/demo/events": () =>
        new Promise<StubReply>(() => undefined),
      "GET /api/v1/projects/demo/reviews/batches/rb-1": batch,
    });
  }

  /** The not-found state under the project's top bar and tabs, never the project not-found state, and no failure. */
  async function missingInShell(title: string, back: string) {
    const panel = await screen.findByRole("region", { name: title });
    expect(screen.queryByRole("alert")).toBeNull();
    expect(
      within(panel)
        .getAllByRole("link")
        .map((link) => [link.textContent, link.getAttribute("href")]),
    ).toEqual([[expect.stringContaining("Back to") as string, back]]);
    expect(screen.getByRole("navigation", { name: "Project" })).toBeTruthy();
    expect(screen.queryByText("Project not found")).toBeNull();
    return panel;
  }

  it("says a batch the daemon does not have is not found and leads to the proposals", async () => {
    stubProject();
    renderAt("/p/demo/batches/rb-1");
    const panel = await missingInShell(
      "Batch rb-1 not found",
      "/p/demo/proposals",
    );
    expect(panel.textContent).toContain("no review batch with this id");
  });

  it("shows the error state, not a missing batch, when the daemon fails to answer for the batch", async () => {
    stubProject(errorReply(500, "internal"));
    renderAt("/p/demo/batches/rb-1");
    expect(await screen.findByText("This screen could not load.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Retry" })).toBeTruthy();
    expect(screen.getByRole("navigation", { name: "Project" })).toBeTruthy();
    expect(screen.queryByText(/not found/)).toBeNull();
  });

  it("says the same of an id that is no batch id", async () => {
    stubProject();
    renderAt("/p/demo/batches/P-1");
    await missingInShell("Batch P-1 not found", "/p/demo/proposals");
  });

  it("names a malformed task, proposal or request id and leads to the board or its list", async () => {
    stubProject();
    renderAt("/p/demo/t/abc");
    await missingInShell("Task abc not found", "/p/demo/board");
    cleanup();
    renderAt("/p/demo/proposals/xyz");
    await missingInShell("Proposal xyz not found", "/p/demo/proposals");
    cleanup();
    renderAt("/p/demo/requests/RQ-x");
    await missingInShell("Request RQ-x not found", "/p/demo/requests");
  });

  it("says a page the project does not have is not found", async () => {
    stubProject();
    renderAt("/p/demo/nowhere");
    await missingInShell("Page not found", "/p/demo/board");
    cleanup();
    renderAt("/p/demo/diff");
    await missingInShell("Page not found", "/p/demo/board");
  });

  it("keeps the project not-found state for an address that is no project slug", async () => {
    stubFetch(shellRoutes(["demo"]));
    renderAt("/p/Not_A_Slug/board");
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Project not found");
    expect(screen.queryByRole("navigation", { name: "Project" })).toBeNull();
  });
});

describe("The top bar", () => {
  it("links the wordmark to the projects page and switches among the five most recent projects", async () => {
    const slugs = ["a", "b", "c", "d", "e", "f"];
    const shell = shellRoutes(slugs);
    const projects = slugs.map((slug, index) => ({
      ...summary(slug, slug === "c" ? "f" : slug),
      last_used_at: index,
    }));
    stubFetch({
      ...shell,
      "GET /api/v1/projects": { body: { projects } },
      "GET /api/v1/projects/demo": {
        body: { slug: "demo", name: "demo", available: true },
      },
      "GET /api/v1/projects/f/workers": { body: workerList() },
      "GET /api/v1/projects/f/events": () => new Promise<StubReply>(() => {}),
    });
    renderAt("/p/f/agents");
    const wordmark = await screen.findByRole("link", {
      name: "fold, all projects",
    });
    expect(wordmark.getAttribute("href")).toBe("/projects");

    await userEvent.click(
      screen.getByRole("button", { name: "Project f, switch project" }),
    );
    const items = await screen.findAllByRole("menuitemradio");
    // Two listed projects named f show their slugs beside the name.
    expect(items.map((item) => item.textContent)).toEqual([
      "ff",
      "e",
      "d",
      "fc",
      "b",
    ]);
    expect(items[0]?.getAttribute("aria-checked")).toBe("true");
    await userEvent.click(screen.getByRole("menuitem", { name: "See all" }));
    expect(
      await screen.findByRole("heading", { name: "Projects" }),
    ).toBeTruthy();
  });
});

describe("The avatar menu", () => {
  it("names the signed-in human, holds the theme and signs out to the sign-in screen", async () => {
    let signedIn = true;
    const calls = stubFetch({
      ...shellRoutes(["f"]),
      "GET /api/v1/session": () => ({
        body: signedIn
          ? { human: "tanim", authenticated: true }
          : { human: null, authenticated: false },
      }),
      "GET /api/v1/projects/f/workers": { body: workerList() },
      "GET /api/v1/projects/f/events": () => new Promise<StubReply>(() => {}),
      "DELETE /api/v1/session": () => {
        signedIn = false;
        return { status: 204 };
      },
    });
    const router = renderAt("/p/f/agents");
    const button = await screen.findByRole("button", {
      name: "Your menu, signed in as @tanim",
    });
    expect(button.textContent).toBe("TA");
    await userEvent.click(button);
    const menu = await screen.findByRole("dialog", { name: "Your menu" });
    expect(menu.textContent).toContain("Signed in as@tanim");
    const dark = within(menu).getByRole("button", { name: "Dark" });
    await userEvent.click(dark);
    expect(dark.getAttribute("aria-pressed")).toBe("true");
    expect(document.documentElement.dataset.theme).toBe("dark");
    await userEvent.click(within(menu).getByRole("button", { name: "System" }));
    expect(document.documentElement.dataset.theme).toBeUndefined();
    await userEvent.click(
      within(menu).getByRole("button", { name: "Sign out" }),
    );
    await waitFor(() => {
      expect(router.state.location.pathname).toBe("/sign-in");
    });
    expect(calls.some((c) => c.method === "DELETE")).toBe(true);
  });
});

/** Main gains r6, as a `proposal.integrated` event makes the screen read the revisions again. */
async function integrateR6(): Promise<void> {
  await repositoryClient.invalidateQueries({
    queryKey: keys.repository("demo"),
  });
}

describe("Repository screen", () => {
  it("keeps the shown revision, the open file and the Files view when main gains a revision, and says so with a link", async () => {
    let live = REVISIONS;
    extraRoutes = {
      "GET /api/v1/projects/demo/revisions": () => ({
        body: { revisions: live, before: null },
      }),
    };
    renderRepository(undefined, REVISIONS, "README.md");
    expect(
      await screen.findByRole("region", { name: "File README.md" }),
    ).toBeTruthy();
    expect(screen.queryByText(/A newer revision is in main/)).toBeNull();
    live = [revision(6), ...REVISIONS];
    await integrateR6();
    const note = await screen.findByText(/A newer revision is in main/);
    expect(within(note).getByRole("link", { name: "r6" })).toBeTruthy();
    expect(
      within(note).getByRole("link", { name: "r6" }).getAttribute("href"),
    ).toBe("/p/demo/repository?revision=r6");
    expect(screen.getByRole("region", { name: "File README.md" })).toBeTruthy();
    expect(
      repositoryCalls.some((call) => call.path.includes("/revisions/r6/")),
    ).toBe(false);
    const revisions = await openHistory();
    const rows = within(revisions).getAllByRole("button");
    expect(rows[0]?.textContent.slice(0, 2)).toBe("r6");
    expect(
      rows.find((r) => r.getAttribute("aria-current") === "true")?.textContent,
    ).toContain("r5");
  });

  it("gives no note when the address names the revision", async () => {
    let live = REVISIONS;
    extraRoutes = {
      "GET /api/v1/projects/demo/revisions": () => ({
        body: { revisions: live, before: null },
      }),
    };
    renderRepository("r5");
    await screen.findByRole("tab", { name: "History" });
    live = [revision(6), ...REVISIONS];
    await integrateR6();
    await waitFor(() => {
      expect(
        repositoryCalls.filter(
          (call) => call.path === "/api/v1/projects/demo/revisions",
        ).length,
      ).toBeGreaterThan(1);
    });
    expect(screen.queryByText(/A newer revision is in main/)).toBeNull();
  });

  it("opens a mentioned folder as the tree at that folder and a mentioned file as a file", async () => {
    renderRepository(undefined, REVISIONS, "assets");
    expect(await screen.findByText("logo.png")).toBeTruthy();
    expect(screen.queryByRole("region", { name: "File assets" })).toBeNull();
    expect(screen.queryByText("The file could not load.")).toBeNull();
    cleanup();
    renderRepository(undefined, REVISIONS, "README.md");
    expect(
      await screen.findByRole("region", { name: "File README.md" }),
    ).toBeTruthy();
    expect(await screen.findByText("A demo project.")).toBeTruthy();
  });

  it("lists the main revisions newest first with their source and task", async () => {
    renderRepository();
    const revisions = await openHistory();
    const rows = within(revisions).getAllByRole("button");
    expect(rows.map((r) => r.textContent.slice(0, 2))).toEqual([
      "r5",
      "r4",
      "r3",
      "r2",
      "r1",
    ]);
    expect(
      within(revisions).getByText("Pull of the remote commit 9f2c1ab"),
    ).toBeTruthy();
    expect(within(revisions).getByText("Change 5")).toBeTruthy();
    expect(within(revisions).getByText(/P-5 for T-/)).toBeTruthy();
    expect(within(rows[0] ?? revisions).getByText("head of main")).toBeTruthy();
    expect(within(revisions).getAllByText("head of main")).toHaveLength(1);
  });

  it("shows no Not in main yet group when nothing waits for main", async () => {
    renderRepository();
    await openHistory();
    await waitFor(() => {
      expect(
        repositoryCalls.some(
          (call) => call.path === "/api/v1/projects/demo/waiting-changes",
        ),
      ).toBe(true);
    });
    expect(
      screen.queryByRole("heading", { name: "Not in main yet" }),
    ).toBeNull();
  });

  it("lists main's direct change, each workspace and the project folder above the revisions, each opening its diff", async () => {
    const at = REVISIONS[0]?.created_at ?? 0;
    extraRoutes = {
      "GET /api/v1/projects/demo/waiting-changes": {
        body: {
          workspaces: [
            {
              id: "ws-1",
              base: "r5",
              kind: "main",
              owner: "main",
              state: "active",
              task: null,
              task_title: null,
              checkpoint: null,
              direct_integration: null,
              changesets: [
                { id: "C-41", created_at: at, message: "Fix the README\nBody" },
              ],
            },
            {
              id: "ws-9",
              base: "r4",
              kind: "task",
              owner: "web-worker",
              state: "active",
              task: "T-12",
              task_title: "Add the board filter",
              direct_integration: null,
              checkpoint: {
                id: "ck-88",
                automatic: true,
                created_at: at,
                label: null,
              },
              changesets: [
                { id: "C-18", created_at: at, message: "Add the filter" },
              ],
            },
          ],
        },
      },
      "GET /api/v1/projects/demo/folder/diff": {
        body: {
          view: "files",
          ...comparison([comparedFile("NOTES.md", "modified")]),
        },
      },
    };
    renderRepository();
    await openHistory();
    const group = await screen.findByRole("region", {
      name: "Not in main yet",
    });
    const hrefs = within(group)
      .getAllByRole("link")
      .map((link) => link.getAttribute("href"));
    expect(hrefs).toEqual([
      "/p/demo/diff?to=C-41",
      "/p/demo/diff?to=ws-9",
      "/p/demo/diff?to=ck-88",
      "/p/demo/diff?to=C-18",
    ]);
    expect(within(group).getByText("Fix the README")).toBeTruthy();
    expect(within(group).getByText("waits for the user's OK")).toBeTruthy();
    expect(within(group).getByText("Automatic checkpoint")).toBeTruthy();
    const folder = within(group).getByRole("button", {
      name: /Project folder/,
    });
    expect(folder.textContent).toContain("1 changed file not recorded");
    await userEvent.click(folder);
    expect(await within(group).findByText("NOTES.md")).toBeTruthy();
    await userEvent.click(within(group).getByRole("link", { name: /C-41/ }));
    expect(await screen.findByText("Diff")).toBeTruthy();
  });

  it("shows main's direct change without gold while its checks fail, with a link to the check run", async () => {
    const at = REVISIONS[0]?.created_at ?? 0;
    extraRoutes = {
      "GET /api/v1/projects/demo/waiting-changes": {
        body: {
          workspaces: [
            {
              id: "ws-1",
              base: "r5",
              kind: "main",
              owner: "main",
              state: "active",
              task: null,
              task_title: null,
              checkpoint: null,
              direct_integration: {
                state: "failed",
                reason: "checks_failed",
                check_run: "cr-6",
              },
              changesets: [
                { id: "C-41", created_at: at, message: "Fix the README" },
              ],
            },
          ],
        },
      },
    };
    renderRepository();
    await openHistory();
    const group = await screen.findByRole("region", {
      name: "Not in main yet",
    });
    expect(within(group).getByText("checks failed")).toBeTruthy();
    expect(within(group).queryByText("waits for the user's OK")).toBeNull();
    expect(group.textContent).toContain("waits for the main agent");
    expect(
      within(group)
        .getByRole("link", { name: "Check run cr-6" })
        .getAttribute("href"),
    ).toBe("/p/demo/runs/cr-6");
  });

  it("says when the work not in main yet could not load", async () => {
    extraRoutes = {
      "GET /api/v1/projects/demo/waiting-changes": errorReply(
        500,
        "internal_error",
      ),
    };
    renderRepository();
    await openHistory();
    expect(
      await screen.findByText("The waiting work could not load."),
    ).toBeTruthy();
  });

  it("names main's head from the repository route in the folder panel", async () => {
    renderRepository("r3");
    await openPanel(/^Project folder/);
    expect(
      await screen.findByText(
        /The project folder \/srv\/demo shows r5, apart from your changes that are not recorded/,
      ),
    ).toBeTruthy();
  });

  it("opens a symlink to show its target without following it", async () => {
    renderRepository();
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "docs" }));
    expect(await screen.findByText("→ ../README.md")).toBeTruthy();
    await user.click(await screen.findByRole("button", { name: /latest/ }));
    const link = await screen.findByRole("region", {
      name: "File docs/latest",
    });
    expect(await within(link).findByText("→ ../README.md")).toBeTruthy();
  });

  it("opens a text file", async () => {
    renderRepository();
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: /README\.md/ }));
    const text = await screen.findByRole("region", { name: "File README.md" });
    expect(await within(text).findByText(/A demo project/)).toBeTruthy();
  });

  it("selects lines of a file and makes a request about them, and marks the lines that requests on this revision were made on", async () => {
    const onLine = (revision: string) => ({
      path: "README.md",
      start_line: 1,
      end_line: 1,
      excerpt: "A demo project.",
      excerpt_cut: false,
      revision,
      proposal: null,
      version: null,
      side: null,
    });
    renderRepository(undefined, REVISIONS, "README.md", [
      requestSummary("RQ-1", { code: onLine("r5"), state: "approved" }),
      requestSummary("RQ-2", { code: onLine("r4") }),
    ]);
    const user = userEvent.setup();
    const file = await screen.findByRole("region", { name: "File README.md" });
    const marker = await within(file).findByRole("link", {
      name: "Request RQ-1 about line 1, approved",
    });
    expect(marker.getAttribute("href")).toBe("/p/demo/requests/RQ-1");
    expect(
      within(file).queryByRole("link", { name: /^Request RQ-2/ }),
    ).toBeNull();
    await user.click(
      within(file).getByRole("gridcell", { name: "Line 1: A demo project." }),
    );
    await user.click(
      await within(file).findByRole("button", { name: "Make a request" }),
    );
    const form = await within(file).findByRole("form", {
      name: "Make a request about line 1 · r5",
    });
    await user.type(within(form).getByLabelText("Request"), "Say more.");
    await user.click(
      within(form).getByRole("button", { name: "Make the request" }),
    );
    const note = await within(file).findByText(/with these lines/);
    expect(
      within(note).getByRole("link", { name: "RQ-3" }).getAttribute("href"),
    ).toBe("/p/demo/requests/RQ-3");
    expect(document.activeElement?.contains(note)).toBe(true);
    expect(
      repositoryCalls.find((c) => c.path.endsWith("/requests/from-code"))?.body,
    ).toEqual({
      body: "Say more.",
      path: "README.md",
      start_line: 1,
      end_line: 1,
      revision: "r5",
    });
    expect(
      await within(file).findByRole("link", {
        name: "Request RQ-3 about line 1, open",
      }),
    ).toBeTruthy();
    await user.click(within(file).getByRole("button", { name: "Done" }));
    expect(within(file).queryByText(/with these lines/)).toBeNull();
    expect(document.activeElement).toBe(
      within(file).getByRole("gridcell", { name: "Line 1: A demo project." }),
    );
  });

  it("shows why the daemon refused a request with its code, and keeps the box", async () => {
    renderRepository(undefined, REVISIONS, "README.md");
    const user = userEvent.setup();
    const file = await screen.findByRole("region", { name: "File README.md" });
    await user.click(
      await within(file).findByRole("gridcell", {
        name: "Line 1: A demo project.",
      }),
    );
    await user.click(
      await within(file).findByRole("button", { name: "Make a request" }),
    );
    const form = await within(file).findByRole("form", {
      name: "Make a request about line 1 · r5",
    });
    await user.type(within(form).getByLabelText("Request"), "Refuse it.");
    await user.click(
      within(form).getByRole("button", { name: "Make the request" }),
    );
    const alert = await within(form).findByRole("alert");
    expect(alert.textContent).toBe(
      "The request was not made. These lines are not in the file now. Select the lines again. code: invalid_comment_range",
    );
  });

  it("opens a long file at the line a link names, selected and focused", async () => {
    renderRepository(undefined, REVISIONS, "long.txt", [], 1001);
    const file = await screen.findByRole("region", { name: "File long.txt" });
    const cell = await within(file).findByRole("gridcell", {
      name: "Line 1001: line 1001",
    });
    expect(cell.getAttribute("aria-selected")).toBe("true");
    await waitFor(() => {
      expect(document.activeElement).toBe(cell);
    });
    expect(
      within(file).queryByRole("button", { name: /^Show more/ }),
    ).toBeNull();
  });

  it("shows a long file a thousand lines at a time", async () => {
    renderRepository(undefined, REVISIONS, "long.txt");
    const user = userEvent.setup();
    const file = await screen.findByRole("region", { name: "File long.txt" });
    expect(
      await within(file).findByRole("gridcell", {
        name: "Line 1000: line 1000",
      }),
    ).toBeTruthy();
    expect(
      within(file).queryByRole("gridcell", { name: "Line 1001: line 1001" }),
    ).toBeNull();
    await user.click(
      within(file).getByRole("button", { name: "Show more · 1 more row" }),
    );
    expect(
      within(file).getByRole("gridcell", { name: "Line 1001: line 1001" }),
    ).toBeTruthy();
  });

  it("opens a binary file with its size and hash", async () => {
    renderRepository();
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "assets" }));
    await user.click(await screen.findByRole("button", { name: /logo\.png/ }));
    const binary = await screen.findByRole("region", {
      name: "File assets/logo.png",
    });
    expect(await within(binary).findByText(/Binary file/)).toBeTruthy();
    expect(within(binary).getByText(/18.0 KB · b3c1d2e4f5a60718/)).toBeTruthy();
  });

  it("shows the too-large state for a file above the inline cap", async () => {
    renderRepository();
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: /huge\.dat/ }));
    const big = await screen.findByRole("region", { name: "File huge.dat" });
    expect(await within(big).findByText(/File too large/)).toBeTruthy();
    expect(within(big).getByText(/4\.8 MB · b3c1d2e4f5a60718/)).toBeTruthy();
    expect(within(big).queryByRole("code")).toBeNull();
  });

  it("shows an entry whose name is not UTF-8 but never opens it", async () => {
    const calls = stubRepository();
    renderRepository();
    const row = await screen.findByText("bad\uFFFD.txt");
    expect(row).toBeTruthy();
    expect(screen.queryByRole("button", { name: /bad/ })).toBeNull();
    expect(screen.getByText(/not openable/)).toBeTruthy();
    expect(calls.some((c) => c.path.endsWith("/file"))).toBe(false);
  });

  it("compares two chosen revisions", async () => {
    const router = renderRepository();
    const user = userEvent.setup();
    expect(
      await screen.findByRole("button", { name: "Compare r4 → r5" }),
    ).toBeTruthy();
    await user.selectOptions(screen.getByLabelText("From"), "r5");
    await user.selectOptions(screen.getByLabelText("To"), "r2");
    await user.click(screen.getByRole("button", { name: "Compare r2 → r5" }));
    expect(router.state.location.href).toBe("/p/demo/diff?from=r2&to=r5");
  });

  it("rejects comparing a revision with itself", async () => {
    const router = renderRepository();
    const user = userEvent.setup();
    await screen.findByRole("button", { name: "Compare r4 → r5" });
    await user.selectOptions(screen.getByLabelText("From"), "r5");
    await user.click(screen.getByRole("button", { name: "Compare" }));
    expect(screen.getByText("Choose two different revisions.")).toBeTruthy();
    expect(screen.getByLabelText("To").getAttribute("aria-invalid")).toBe(
      "true",
    );
    expect(router.state.location.pathname).toBe("/");
  });

  it("names the shared paths and the ignored paths workers cannot see in the path face, wrapping long ones", async () => {
    sharedReply = {
      body: {
        shared: ["design/a-very-long-folder-name-without-any-break/"],
        unseen: [".env", "notes/"],
        unseen_count: 3,
      },
    };
    renderRepository();
    await openPanel("Shared paths");
    const path = await screen.findByText(
      "design/a-very-long-folder-name-without-any-break/",
    );
    expect(path.className).toContain("font-mono");
    const shared = path.closest("p");
    expect(shared?.textContent).toBe(
      "Shared read-only with workers: design/a-very-long-folder-name-without-any-break/.",
    );
    expect(shared?.parentElement?.className).toContain("wrap-anywhere");
    expect(shared?.parentElement?.className).toContain("min-w-0");
    const unseen = screen.getByText("notes/");
    expect(unseen.className).toContain("font-mono");
    expect(unseen.closest("p")?.textContent).toContain(
      "Workers cannot see 3 ignored paths: .env, notes/ and 1 more. Run fld share <path>",
    );
  });

  it("says by its code why the shared paths could not load and reads them again on Retry", async () => {
    sharedReply = errorReply(500, "workspace_io");
    renderRepository();
    await openPanel("Shared paths");
    const banner = await screen.findByText("The shared paths could not load.");
    const alert = banner.closest<HTMLElement>("[role=alert]");
    if (alert === null) throw new Error("the banner is no alert");
    expect(alert.textContent).toContain(
      "fold could not read .fold/shared or the ignored files of the project folder.",
    );
    expect(within(alert).getByText(".fold/shared").className).toContain(
      "font-mono",
    );
    sharedReply = {
      body: { shared: ["design/"], unseen: [], unseen_count: 0 },
    };
    await userEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    expect((await screen.findByText("design/")).closest("p")?.textContent).toBe(
      "Shared read-only with workers: design/.",
    );
    expect(screen.queryByText("The shared paths could not load.")).toBeNull();
  });

  it("has nothing to compare with only r1, lists r1's files with no diff, and opens a file in the Files view", async () => {
    extraRoutes = {
      "GET /api/v1/projects/demo/revisions/r1": {
        body: {
          revision: revision(1, { origin: "initial" }),
          message: null,
          files: [comparedFile("README.md", "added", { removed_lines: 0 })],
          totals: { files: 1, added_lines: 1, removed_lines: 0 },
        },
      },
      "GET /api/v1/projects/demo/revisions/r1/file": (request) => {
        const path = request.search.get("path") ?? "";
        return {
          body: { path, size: 3, hash: "b3c1d2e4f5a60718", ...FILES[path] },
        };
      },
    };
    renderRepository(undefined, [revision(1, { origin: "initial" })]);
    await openHistory();
    const change = await screen.findByRole("region", { name: "Change r1" });
    expect(
      await within(change).findByText(
        "r1 starts main's history, so it has no parent to compare with. Pick a file to read it in the Files view.",
      ),
    ).toBeTruthy();
    expect(within(change).getByText("1 file changed · +1")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /^Compare/ })).toBeNull();
    expect(
      within(change).getByRole("button", { name: "Older" }),
    ).toHaveProperty("disabled", true);
    expect(
      repositoryCalls.some((c) => c.path === "/api/v1/projects/demo/diff"),
    ).toBe(false);
    await userEvent.click(
      within(change).getByRole("button", { name: /README\.md/ }),
    );
    expect(
      screen.getByRole("tab", { name: "Files" }).getAttribute("aria-selected"),
    ).toBe("true");
    expect(
      await screen.findByRole("region", { name: "File README.md" }),
    ).toBeTruthy();
    const read = repositoryCalls.find((c) =>
      c.path.endsWith("/revisions/r1/file"),
    );
    expect(read?.search.get("path")).toBe("README.md");
  });

  it("opens the revision named in the address and says an unknown one does not exist", async () => {
    renderRepository("r3");
    const list = await openHistory();
    const current = within(list)
      .getAllByRole("button")
      .find((b) => b.getAttribute("aria-current") === "true");
    expect(current?.textContent.startsWith("r3")).toBe(true);
    cleanup();
    renderRepository("r99");
    expect(await screen.findByText("r99 does not exist")).toBeTruthy();
    expect(screen.queryByRole("list", { name: "Main revisions" })).toBeNull();
  });

  it("reads a revision the listing did not reach and shows its tree", async () => {
    renderRepository("r1", REVISIONS.slice(0, 3));
    expect(await screen.findByText("OLD.md")).toBeTruthy();
    expect(screen.queryByText("README.md")).toBeNull();
    const list = await openHistory();
    expect(
      within(list)
        .getAllByRole("button")
        .some((b) => b.getAttribute("aria-current") === "true"),
    ).toBe(false);
  });

  it("compares the chosen revision with the one before it", async () => {
    renderRepository();
    const user = userEvent.setup();
    const list = await openHistory();
    const r3 = within(list)
      .getAllByRole("button")
      .find((b) => b.textContent.startsWith("r3"));
    if (!r3) {
      throw new Error("no r3 row");
    }
    await user.click(r3);
    expect(
      await screen.findByRole("button", { name: "Compare r2 → r3" }),
    ).toBeTruthy();
    const current = within(screen.getByRole("list", { name: "Main revisions" }))
      .getAllByRole("button")
      .find((b) => b.getAttribute("aria-current") === "true");
    expect(current?.textContent.startsWith("r3")).toBe(true);
  });
});

describe("Repository History", () => {
  const DIRECT = revision(6, {
    origin: "direct",
    author: "main",
    title: "Fix the release build",
    proposal: null,
    task: null,
    commit: "4be1c0ffee",
  });
  const WITH_DIRECT = [DIRECT, ...REVISIONS];
  const MAKEFILE = comparedFile("Makefile", "modified", {
    added_lines: 1,
    removed_lines: 1,
  });

  function detail(id: string, fields: Record<string, unknown> = {}) {
    const found = WITH_DIRECT.find((r) => r.id === id);
    return {
      body: {
        revision: found,
        message: `Change of ${id}`,
        files: [MAKEFILE],
        totals: { files: 1, added_lines: 1, removed_lines: 1 },
        ...fields,
      },
    };
  }

  function stubHistory() {
    extraRoutes = {
      ...Object.fromEntries(
        WITH_DIRECT.map((r) => [
          `GET /api/v1/projects/demo/revisions/${r.id}`,
          detail(r.id),
        ]),
      ),
      "GET /api/v1/projects/demo/revisions/r6": detail("r6", {
        message:
          "Fix the release build\n\nThe musl target needs the static flag.",
      }),
      "GET /api/v1/projects/demo/diff": (request) => ({
        body: {
          view: "file",
          ...fileDiff(MAKEFILE, [
            hunk(1, 1, [del("release: build"), add("release: build-static")]),
          ]),
          path: request.search.get("path") ?? "",
        },
      }),
    };
  }

  function rows(list: HTMLElement) {
    return within(list)
      .getAllByRole("button")
      .map((b) => b.textContent.slice(0, 2));
  }

  function shownRevision() {
    return within(screen.getByRole("list", { name: "Main revisions" }))
      .getAllByRole("button")
      .find((b) => b.getAttribute("aria-current") === "true")
      ?.textContent.slice(0, 2);
  }

  it("shows a direct change with what it is, its full message, its files and its diff from the parent", async () => {
    stubHistory();
    renderRepository(undefined, WITH_DIRECT);
    await openHistory();
    const change = await screen.findByRole("region", { name: "Change r6" });
    expect(
      await within(change).findByRole("heading", {
        name: "r6 Fix the release build",
      }),
    ).toBeTruthy();
    expect(
      (await within(change).findByText(/a direct change on main by/))
        .textContent,
    ).toMatch(
      /^a direct change on main by .+, approved by the user\. It has no proposal and no review on the board\.$/,
    );
    expect(within(change).getByText(/parent r5/)).toBeTruthy();
    expect(within(change).getByText("4be1c0f")).toBeTruthy();
    expect(
      within(change).getByText(/The musl target needs the static flag\./)
        .textContent,
    ).toBe("Fix the release build\n\nThe musl target needs the static flag.");
    expect(within(change).getByText("1 file changed · +1 −1")).toBeTruthy();
    const file = await within(change).findByRole("region", {
      name: "Makefile",
    });
    expect(await within(file).findByText("release: build-static")).toBeTruthy();
    const diff = repositoryCalls.find(
      (c) => c.path === "/api/v1/projects/demo/diff",
    );
    expect(diff?.search.get("from")).toBe("r5");
    expect(diff?.search.get("to")).toBe("r6");
    expect(diff?.search.get("path")).toBe("Makefile");
  });

  it("shows no message block for a revision whose message nobody wrote", async () => {
    stubHistory();
    extraRoutes["GET /api/v1/projects/demo/revisions/r4"] = detail("r4", {
      message: null,
    });
    renderRepository("r4", WITH_DIRECT);
    await openHistory();
    const change = await screen.findByRole("region", { name: "Change r4" });
    expect(
      await within(change).findByText("1 file changed · +1 −1"),
    ).toBeTruthy();
    expect(within(change).queryByText(/Change of/)).toBeNull();
  });

  it("walks to newer and older revisions and stops at both ends", async () => {
    stubHistory();
    renderRepository(undefined, WITH_DIRECT);
    const user = userEvent.setup();
    await openHistory();
    let change = await screen.findByRole("region", { name: "Change r6" });
    const newer = await within(change).findByRole("button", { name: "Newer" });
    expect(newer).toHaveProperty("disabled", true);
    await user.click(within(change).getByRole("button", { name: "Older" }));
    change = await screen.findByRole("region", { name: "Change r5" });
    expect(shownRevision()).toBe("r5");
    await user.click(
      await within(change).findByRole("button", { name: "Newer" }),
    );
    expect(
      await screen.findByRole("region", { name: "Change r6" }),
    ).toBeTruthy();
    for (const id of ["r5", "r4", "r3", "r2", "r1"]) {
      await user.click(
        await within(
          screen.getByRole("region", { name: /^Change r/ }),
        ).findByRole("button", { name: "Older" }),
      );
      await screen.findByRole("region", { name: `Change ${id}` });
    }
    change = screen.getByRole("region", { name: "Change r1" });
    expect(
      await within(change).findByRole("button", { name: "Older" }),
    ).toHaveProperty("disabled", true);
    expect(shownRevision()).toBe("r1");
  });

  it("says why Newer is off for a revision older than the listed ones", async () => {
    stubHistory();
    renderRepository("r2", WITH_DIRECT.slice(0, 3));
    await openHistory();
    const change = await screen.findByRole("region", { name: "Change r2" });
    expect(
      await within(change).findByRole("button", { name: "Newer" }),
    ).toHaveProperty("disabled", true);
    expect(
      within(change).getByText(
        "Newer is off: r2 is older than every listed revision. Pick a newer one in the list.",
      ),
    ).toBeTruthy();
  });

  it("filters the list by kind with each kind's count, and by text, and keeps both across a pick", async () => {
    stubHistory();
    renderRepository(undefined, WITH_DIRECT);
    const user = userEvent.setup();
    const list = await openHistory();
    const kinds = screen.getByRole("group", { name: "Revision kind" });
    expect(
      within(kinds)
        .getAllByRole("button")
        .map((b) => b.textContent),
    ).toEqual([
      "All 6",
      "Proposals 3",
      "Direct changes 1",
      "Folder records 0",
      "Pulls 1",
    ]);
    await user.click(
      within(kinds).getByRole("button", { name: "Proposals 3" }),
    );
    expect(rows(list)).toEqual(["r5", "r3", "r2"]);
    await user.type(
      screen.getByRole("searchbox", { name: "Filter revisions" }),
      "t-3",
    );
    expect(rows(screen.getByRole("list", { name: "Main revisions" }))).toEqual([
      "r3",
    ]);
    expect(
      within(kinds)
        .getAllByRole("button")
        .map((b) => b.textContent),
    ).toEqual([
      "All 1",
      "Proposals 1",
      "Direct changes 0",
      "Folder records 0",
      "Pulls 0",
    ]);
    await user.click(
      within(screen.getByRole("list", { name: "Main revisions" })).getByRole(
        "button",
        { name: /^r3/ },
      ),
    );
    expect(
      await screen.findByRole("region", { name: "Change r3" }),
    ).toBeTruthy();
    expect(
      screen
        .getByRole("button", { name: "Proposals 1" })
        .getAttribute("aria-pressed"),
    ).toBe("true");
    await user.clear(
      screen.getByRole("searchbox", { name: "Filter revisions" }),
    );
    await user.type(
      screen.getByRole("searchbox", { name: "Filter revisions" }),
      "nothing like it",
    );
    expect(
      screen.getByText("No listed revision matches the filter."),
    ).toBeTruthy();
    expect(screen.getByRole("region", { name: "Change r3" })).toBeTruthy();
  });

  it("opens the Files view at the revision, focuses the comparison and copies the revision's link", async () => {
    stubHistory();
    renderRepository("r3", WITH_DIRECT);
    const user = userEvent.setup();
    await openHistory();
    const change = await screen.findByRole("region", { name: "Change r3" });
    await user.click(
      await within(change).findByRole("button", {
        name: "Compare with another revision",
      }),
    );
    expect(document.activeElement).toBe(screen.getByLabelText("From"));
    await user.click(within(change).getByRole("button", { name: /Copy link/ }));
    expect(await navigator.clipboard.readText()).toBe(
      `${location.origin}/p/demo/repository?revision=r3&view=history`,
    );
    expect(await within(change).findByText("Copied")).toBeTruthy();
    await user.click(
      within(change).getByRole("button", { name: "Browse files" }),
    );
    expect(
      await screen.findByRole("tab", { name: "Files", selected: true }),
    ).toBeTruthy();
  });

  it("says so when the revision's change could not load", async () => {
    stubHistory();
    extraRoutes["GET /api/v1/projects/demo/revisions/r3"] = errorReply(
      500,
      "internal_error",
    );
    renderRepository("r3", WITH_DIRECT);
    await openHistory();
    const change = await screen.findByRole("region", { name: "Change r3" });
    expect(
      await within(change).findByText("The revision could not load."),
    ).toBeTruthy();
  });
});

describe("Repository header and Files view", () => {
  /** The repository screen at an address of the app, under the project's shell. */
  function renderRoute(href: string) {
    extraRoutes = {
      ...extraRoutes,
      ...shellRoutes(["demo"]),
      "GET /api/v1/projects/demo/revisions/r5/paths": {
        body: {
          paths: [
            { path: "README.md", kind: "file" },
            { path: "assets/logo.png", kind: "file" },
            { path: "docs/latest", kind: "symlink" },
          ],
        },
      },
      "GET /api/v1/projects/demo/workers": { body: workerList() },
      "GET /api/v1/projects/demo/events": () =>
        new Promise<StubReply>(() => undefined),
    };
    repositoryCalls = stubRepository();
    return renderAt(href);
  }

  it("keeps the revision, the file and its line in the address across a tab switch", async () => {
    const router = renderRoute(
      "/p/demo/repository?revision=r5&path=README.md&line=1",
    );
    const user = userEvent.setup();
    await screen.findByRole("region", { name: "File README.md" });
    await user.click(screen.getByRole("tab", { name: "History" }));
    await screen.findByRole("list", { name: "Main revisions" });
    expect(router.state.location.search).toEqual({
      revision: "r5",
      path: "README.md",
      line: 1,
      view: "history",
    });
    await user.click(screen.getByRole("tab", { name: "Files" }));
    expect(
      await screen.findByRole("region", { name: "File README.md" }),
    ).toBeTruthy();
    expect(router.state.location.search).toEqual({
      revision: "r5",
      path: "README.md",
      line: 1,
    });
  });

  it("opens a file picked in Go to file at the shown revision, sets path in the address and keeps the open folders", async () => {
    // jsdom draws no layout, so it has no scrollIntoView.
    Element.prototype.scrollIntoView = () => {};
    const router = renderRoute(
      "/p/demo/repository?revision=r5&path=README.md&line=1",
    );
    const user = userEvent.setup();
    await screen.findByRole("region", { name: "File README.md" });
    await user.click(await screen.findByRole("button", { name: "assets" }));
    await screen.findByRole("button", { name: /logo\.png/ });
    const field = screen.getByRole("combobox", { name: "Go to file" });
    await user.type(field, "latest");
    await user.keyboard("{Enter}");
    expect(
      await screen.findByRole("region", { name: "File docs/latest" }),
    ).toBeTruthy();
    expect(router.state.location.search).toEqual({
      revision: "r5",
      path: "docs/latest",
    });
    expect(
      screen
        .getByRole("button", { name: "docs" })
        .getAttribute("aria-expanded"),
    ).toBe("true");
    expect(
      screen
        .getByRole("button", { name: "assets" })
        .getAttribute("aria-expanded"),
    ).toBe("true");
    expect(
      repositoryCalls.filter((c) => c.path.endsWith("/r5/paths")),
    ).toHaveLength(1);
    expect(
      repositoryCalls.find(
        (c) =>
          c.path.endsWith("/r5/file") && c.search.get("path") === "docs/latest",
      ),
    ).toBeTruthy();
    router.history.back();
    expect(
      await screen.findByRole("region", { name: "File README.md" }),
    ).toBeTruthy();
  });

  it("opens History at a revision from its address, and a pick there stays in History", async () => {
    const router = renderRoute("/p/demo/repository?view=history&revision=r3");
    const user = userEvent.setup();
    const list = await screen.findByRole("list", { name: "Main revisions" });
    const current = within(list)
      .getAllByRole("button")
      .find((b) => b.getAttribute("aria-current") === "true");
    expect(current?.textContent.startsWith("r3")).toBe(true);
    const r2 = within(list)
      .getAllByRole("button")
      .find((b) => b.textContent.startsWith("r2"));
    if (!r2) throw new Error("no r2 row");
    await user.click(r2);
    await waitFor(() => {
      expect(router.state.location.search).toEqual({
        revision: "r2",
        view: "history",
      });
    });
  });

  it("keeps the History filters across a pick, and focus on Older after each step by key", async () => {
    extraRoutes = Object.fromEntries(
      REVISIONS.map((r) => [
        `GET /api/v1/projects/demo/revisions/${r.id}`,
        {
          body: {
            revision: r,
            message: null,
            files: [],
            totals: { files: 0, added_lines: 0, removed_lines: 0 },
          },
        },
      ]),
    );
    const router = renderRoute("/p/demo/repository?view=history&revision=r5");
    const user = userEvent.setup();
    await screen.findByRole("list", { name: "Main revisions" });
    await user.click(screen.getByRole("button", { name: "Proposals 3" }));
    await user.click(
      within(screen.getByRole("list", { name: "Main revisions" })).getByRole(
        "button",
        { name: /^r3/ },
      ),
    );
    await screen.findByRole("region", { name: "Change r3" });
    expect(
      screen
        .getByRole("button", { name: "Proposals 3" })
        .getAttribute("aria-pressed"),
    ).toBe("true");
    const older = await within(
      screen.getByRole("region", { name: "Change r3" }),
    ).findByRole("button", { name: "Older" });
    older.focus();
    await user.keyboard("{Enter}");
    const r2 = await screen.findByRole("region", { name: "Change r2" });
    await waitFor(() => {
      expect(document.activeElement).toBe(
        within(r2).getByRole("button", { name: "Older" }),
      );
    });
    await user.keyboard("{Enter}");
    const r1 = await screen.findByRole("region", { name: "Change r1" });
    // Older is off at r1, so focus stays on the step buttons through Newer.
    await waitFor(() => {
      expect(document.activeElement).toBe(
        within(r1).getByRole("button", { name: "Newer" }),
      );
    });
    expect(router.state.location.search).toEqual({
      revision: "r1",
      view: "history",
    });
  });

  it("starts another project's History without this project's filters", async () => {
    const detail = (r: (typeof REVISIONS)[number]) => ({
      body: {
        revision: r,
        message: null,
        files: [],
        totals: { files: 0, added_lines: 0, removed_lines: 0 },
      },
    });
    extraRoutes = {
      ...shellRoutes(["demo", "other"]),
      ...Object.fromEntries(
        ["demo", "other"].flatMap((slug) =>
          REVISIONS.map((r) => [
            `GET /api/v1/projects/${slug}/revisions/${r.id}`,
            detail(r),
          ]),
        ),
      ),
      "GET /api/v1/projects/other/revisions": {
        body: { revisions: REVISIONS, before: null },
      },
      "GET /api/v1/projects/other/repository": {
        body: { head: "r5", main_path: "/srv/other", recent: REVISIONS },
      },
      "GET /api/v1/projects/other/shared": () => sharedReply,
      "GET /api/v1/projects/other/requests": { body: { items: [] } },
      "GET /api/v1/projects/other/workers": { body: workerList() },
      "GET /api/v1/projects/other/events": () =>
        new Promise<StubReply>(() => undefined),
    };
    const router = renderRoute("/p/demo/repository?view=history");
    const user = userEvent.setup();
    await screen.findByRole("list", { name: "Main revisions" });
    await user.click(screen.getByRole("button", { name: "Proposals 3" }));
    await user.type(
      screen.getByRole("searchbox", { name: "Filter revisions" }),
      "r3",
    );
    await screen.findByRole("button", { name: "Proposals 1" });
    await router.navigate({ href: "/p/other/repository?view=history" });
    await waitFor(() => {
      expect(
        screen
          .getByRole("button", { name: /^All / })
          .getAttribute("aria-pressed"),
      ).toBe("true");
    });
    expect(
      screen.getByRole<HTMLInputElement>("searchbox", {
        name: "Filter revisions",
      }).value,
    ).toBe("");
  });

  it("keeps the open file across a switch to History and back", async () => {
    renderRepository(undefined, REVISIONS, "README.md");
    const user = userEvent.setup();
    await screen.findByRole("region", { name: "File README.md" });
    await openHistory();
    expect(screen.queryByRole("region", { name: "File README.md" })).toBeNull();
    await user.click(screen.getByRole("tab", { name: "Files" }));
    expect(
      await screen.findByRole("region", { name: "File README.md" }),
    ).toBeTruthy();
  });

  it("shows the shown revision with its title and head of main, and picks another from its list", async () => {
    renderRepository();
    const user = userEvent.setup();
    const picker = await screen.findByRole("button", {
      name: "Revision r5: Change 5. Pick a revision",
    });
    expect(within(picker).getByText("head of main")).toBeTruthy();
    await user.click(picker);
    const panel = await screen.findByRole("dialog", {
      name: "Pick a revision",
    });
    const r3 = within(panel)
      .getAllByRole("button")
      .find((b) => b.textContent.startsWith("r3"));
    if (!r3) throw new Error("no r3 row");
    await user.click(r3);
    const shown = await screen.findByRole("button", {
      name: "Revision r3: Change 3. Pick a revision",
    });
    expect(within(shown).queryByText("head of main")).toBeNull();
    expect(
      screen.queryByRole("dialog", { name: "Pick a revision" }),
    ).toBeNull();
  });

  it("heads a file with its path as a breadcrumb, its line count and size, and copies its path", async () => {
    renderRepository();
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "docs" }));
    await user.click(await screen.findByRole("button", { name: /latest/ }));
    const file = await screen.findByRole("region", {
      name: "File docs/latest",
    });
    const header = within(file).getByRole("banner");
    expect(within(header).getByTitle("docs/latest").textContent).toBe(
      "docs / latest",
    );
    expect(await within(header).findByText("3 B")).toBeTruthy();
    await user.click(
      await screen.findByRole("button", { name: /^README\.md/ }),
    );
    const readme = await screen.findByRole("region", {
      name: "File README.md",
    });
    expect(await within(readme).findByText("1 line · 3 B")).toBeTruthy();
    await user.click(within(readme).getByRole("button", { name: /Copy path/ }));
    expect(await navigator.clipboard.readText()).toBe("README.md");
    expect(within(readme).getByRole("status").textContent).toBe("Copied");
  });

  it("marks the folder button while the folder waits, and shows the note in its panel", async () => {
    extraRoutes = {
      "GET /api/v1/projects/demo/repository": {
        body: {
          head: "r5",
          folder: "r4",
          main_path: "/srv/demo",
          recent: REVISIONS,
        },
      },
    };
    renderRepository();
    const button = await screen.findByRole("button", {
      name: "Project folder, waits for you",
    });
    expect(button.className).toContain("bg-warn-soft");
    const panel = await openPanel(/^Project folder/);
    expect(
      within(panel).getByText(/shows r4, apart from your changes/),
    ).toBeTruthy();
  });

  it("marks the Git button after a failed push, and keeps the folder button plain", async () => {
    extraRoutes = {
      "GET /api/v1/projects/demo/git": {
        body: {
          repository: "/srv/demo",
          branch: "main",
          remotes: [
            {
              name: "origin",
              location: "git@example.com:ana/demo.git",
              branch: "main",
              push_on_integrate: true,
              pushed: null,
              failed: { code: "remote_ahead", at: 2 },
            },
          ],
        },
      },
    };
    renderRepository();
    const git = await screen.findByRole("button", {
      name: "Git, waits for you",
    });
    expect(git.className).toContain("bg-warn-soft");
    expect(
      screen.getByRole("button", { name: "Project folder" }).className,
    ).not.toContain("warn");
    const panel = await openPanel(/^Git/);
    expect(
      within(panel).getByText("push failed: remote has newer commits"),
    ).toBeTruthy();
  });

  it("marks the Git button while the branch moved under fold", async () => {
    extraRoutes = {
      "GET /api/v1/projects/demo/git": {
        body: { repository: "/srv/demo", branch: "main", remotes: [] },
      },
      "GET /api/v1/projects/demo/needs-you": {
        body: { items: [needsItem({ kind: "head_moved" })] },
      },
    };
    renderRepository();
    expect(
      await screen.findByRole("button", { name: "Git, waits for you" }),
    ).toBeTruthy();
  });

  it("shows the stash button only while the stash holds an entry, and the stash in the folder panel", async () => {
    extraRoutes = {
      "GET /api/v1/projects/demo/stash": {
        body: {
          entries: [
            {
              stash: "stash@{0}",
              number: 100,
              created_at: TIME,
              base: "r4",
              actor: "human:ana",
              files: ["a.txt"],
              conflicted: [],
            },
          ],
        },
      },
    };
    renderRepository();
    const stash = await openPanel("Stash");
    expect(
      within(stash).getByRole("button", { name: "Drop stash@{0}" }),
    ).toBeTruthy();
    await userEvent.keyboard("{Escape}");
    const folder = await openPanel("Project folder");
    expect(within(folder).getByRole("heading", { name: "Stash" })).toBeTruthy();
    cleanup();
    extraRoutes = {
      "GET /api/v1/projects/demo/stash": { body: { entries: [] } },
    };
    renderRepository();
    await screen.findByRole("button", { name: "Project folder" });
    expect(screen.queryByRole("button", { name: "Stash" })).toBeNull();
  });

  it("resets the folder from its panel and puts focus on the stash heading in the same panel", async () => {
    let items = [needsItem({ kind: "folder_held", paths: ["plan.md"] })];
    let entries: unknown[] = [];
    extraRoutes = {
      "GET /api/v1/projects/demo/needs-you": () => ({ body: { items } }),
      "GET /api/v1/projects/demo/stash": () => ({ body: { entries } }),
      "POST /api/v1/projects/demo/folder/reset": () => {
        items = [];
        entries = [
          {
            stash: "stash@{0}",
            number: 100,
            created_at: TIME,
            base: "r5",
            actor: "human:tanim",
            files: ["plan.md"],
            conflicted: [],
          },
        ];
        return {
          body: {
            revision: "r5",
            at_head: true,
            files: ["plan.md"],
            stashed: true,
            entries: 1,
            unchanged: [],
            dropped_unstash: [],
            dropped_change: null,
          },
        };
      },
    };
    renderRepository();
    const user = userEvent.setup();
    const panel = await openPanel("Project folder, waits for you");
    await user.click(
      await within(panel).findByRole("button", { name: "Reset folder" }),
    );
    const dialog = await screen.findByRole("dialog", {
      name: "Reset the project folder?",
    });
    await user.click(
      within(dialog).getByRole("button", { name: "Reset folder" }),
    );
    await waitFor(() => {
      expect(document.activeElement?.textContent).toBe("Stash");
    });
    expect(screen.getByRole("dialog", { name: "Project folder" })).toBeTruthy();
    expect(
      screen.queryByRole("dialog", { name: "Reset the project folder?" }),
    ).toBeNull();
  });

  it("gives a phone the open file with a button back to the tree", async () => {
    vi.stubGlobal("matchMedia", (query: string) => ({
      matches: query === "(max-width: 47.99rem)",
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
    }));
    renderRepository(undefined, REVISIONS, "README.md");
    const user = userEvent.setup();
    await screen.findByRole("region", { name: "File README.md" });
    expect(screen.queryByRole("list", { name: "Files at r5" })).toBeNull();
    await user.click(screen.getByRole("button", { name: "Files" }));
    expect(
      await screen.findByRole("list", { name: "Files at r5" }),
    ).toBeTruthy();
    expect(screen.queryByRole("region", { name: "File README.md" })).toBeNull();
    await user.click(screen.getByRole("button", { name: /^README\.md/ }));
    expect(
      await screen.findByRole("region", { name: "File README.md" }),
    ).toBeTruthy();
  });
});
