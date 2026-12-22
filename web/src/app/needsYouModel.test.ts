import { describe, expect, it } from "vitest";
import { needsItem } from "@/test/workers";
import { codeData } from "@/format/codeText";
import { formatTimeZone } from "@/format/time";
import { providerName } from "@/features/settings/accountModel";
import {
  GROUP_OF,
  RESET_UNKNOWN,
  costCapText,
  integrationBlockedText,
  limitText,
  loginRefusedText,
  waitersText,
  fullTitle,
  wrapsWhole,
  itemsFor,
  needsYouGroups,
  reviewsWaitingFor,
  filesSummary,
  pathsText,
  peopleText,
  questionText,
  titleText,
  type NeedsYouGroup,
} from "./needsYouModel";

const items = [
  needsItem({
    kind: "permission",
    screen: "worker",
    question: "pq-3",
    agent: "web-worker",
    tool: "Bash",
    task: "T-12",
  }),
  needsItem({
    kind: "question",
    message: "m-34",
    thread: "m-30",
    agent: "web-lead",
    task: "T-21",
    choices: [
      { label: "Recharts", description: "Ready-made bars." },
      { label: "Plain SVG", description: null },
    ],
  }),
  needsItem({ kind: "question", message: "m-40", agent: "api-lead" }),
  needsItem({
    kind: "human_review",
    screen: "proposal",
    proposal: "P-4",
    human: "tanim",
    title: "Database schema for reports",
  }),
  needsItem({
    kind: "request_draft",
    screen: "request",
    request: "RQ-5",
    human: "ana",
    title: "Can the board show who changed a card?",
  }),
];

describe("itemsFor", () => {
  it("leaves out what waits for another named human", () => {
    expect(itemsFor(items, "tanim")).toHaveLength(4);
    expect(itemsFor(items, null)).toHaveLength(5);
  });
});

describe("itemsFor a question to named humans", () => {
  const asks = [
    needsItem({ kind: "question", message: "m-1", humans: ["ana", "bob"] }),
    needsItem({ kind: "question", message: "m-2" }),
  ];

  it("shows a question to ana and bob to them and not to carol, as their Messages counts do", () => {
    const shown = (human: string) =>
      itemsFor(asks, human).map((item) => item.message);
    expect(shown("ana")).toEqual(["m-1", "m-2"]);
    expect(shown("bob")).toEqual(["m-1", "m-2"]);
    expect(shown("carol")).toEqual(["m-2"]);
    expect(itemsFor(asks, null)).toHaveLength(2);
  });
});

describe("reviewsWaitingFor", () => {
  const reviews = [
    needsItem({ kind: "human_review", proposal: "P-1", human: "tanim" }),
    needsItem({ kind: "human_review", proposal: "P-2" }),
    needsItem({ kind: "human_review", proposal: "P-3", human: "ana" }),
    needsItem({ kind: "question", message: "m-4" }),
  ];

  it("counts the reviews that wait for this human or for any human", () => {
    expect(reviewsWaitingFor(reviews, "tanim")).toBe(2);
    expect(reviewsWaitingFor(reviews, "ana")).toBe(2);
    expect(reviewsWaitingFor(reviews, null)).toBe(3);
    expect(reviewsWaitingFor([], "tanim")).toBe(0);
  });
});

const allLines = (groups: NeedsYouGroup[]) => groups.flatMap((g) => g.lines);
const lineKinds = (groups: NeedsYouGroup[]) =>
  allLines(groups).map((line) => line.kind);

describe("needsYouGroups", () => {
  it("groups in group order and links each item to its screen", () => {
    const groups = needsYouGroups("demo", items);
    expect(groups.map((g) => g.title)).toEqual([
      "Agents ask you",
      "Waiting for you",
    ]);
    const [ask, wait] = groups;
    expect(ask?.lines.map((l) => [l.kind, l.text, l.href])).toEqual([
      ["question", "asks you to choose", "/p/demo/messages?thread=m-30"],
      ["question", "asks a question", "/p/demo/messages?thread=m-40"],
      ["permission", "asks to run Bash", "/p/demo/agents?question=pq-3"],
    ]);
    expect(ask?.lines[2]).toMatchObject({
      person: "web-worker",
      task: "T-12",
      inline: false,
    });
    expect(wait?.lines[0]).toMatchObject({
      chip: "P-4",
      person: null,
      text: "needs your review",
      title: "Database schema for reports",
      inline: true,
      href: "/p/demo/proposals/P-4",
    });
    expect(wait?.lines[1]).toMatchObject({
      chip: "RQ-5",
      text: "has a draft ready to approve",
      title: "Can the board show who changed a card?",
      inline: true,
      href: "/p/demo/requests/RQ-5",
    });
  });

  it("names the requester of a draft whose agent requester stopped, and opens the request", () => {
    const [group] = needsYouGroups("demo", [
      needsItem({
        kind: "request_draft",
        screen: "request",
        request: "RQ-9",
        agent: "backend-lead",
        human: null,
        title: "Export as CSV",
        reason:
          "its requester has stopped: the main agent or a human approves the draft, asks for changes or closes the request",
      }),
    ]);
    expect(group?.lines[0]).toMatchObject({
      chip: "RQ-9",
      person: null,
      text: "has a draft ready, and its requester @backend-lead has stopped",
      title: "Export as CSV",
      inline: true,
      href: "/p/demo/requests/RQ-9",
    });
  });

  it("words a blocked integration of one proposal, with its version, run and next steps, and links the proposal and the run", () => {
    const reason = "fix the setup of the check folder, then clean it";
    const groups = needsYouGroups("demo", [
      needsItem({
        kind: "integration_blocked",
        screen: "proposal",
        proposal: "P-2",
        task: "T-5",
        title: "Add the audit log",
        version: 3,
        run: "cr-12",
        integration_reason: "fold_failed",
        reason,
      }),
      needsItem({
        kind: "integration_blocked",
        screen: "proposal",
        proposal: "P-4",
        version: 1,
        run: "cr-13",
        integration_reason: "check_dir_setup",
      }),
    ]);
    expect(groups.map((g) => g.id)).toEqual(["wait"]);
    const [failed, setup] = groups[0]?.lines ?? [];
    expect(failed).toMatchObject({
      kind: "integration_blocked",
      chip: "P-2",
      person: null,
      task: null,
      text: "v3: fold could not run its integration checks (cr-12)",
      title: reason,
      href: "/p/demo/proposals/P-2",
      runHref: "/p/demo/runs/cr-12",
      wholeTitle: true,
      inline: false,
    });
    expect(setup?.text).toBe(
      "v1: the setup of fold's check folder failed, so the integration checks did not run (cr-13)",
    );
    expect(setup?.title).toBeNull();
    expect(failed?.key).not.toBe(setup?.key);
  });

  it("names the review batch first for a blocked batch run, and still links the run and the member", () => {
    const [group] = needsYouGroups("demo", [
      needsItem({
        kind: "integration_blocked",
        screen: "proposal",
        proposal: "P-7",
        version: 2,
        run: "cr-20",
        batch: "rb-3",
        integration_reason: "fold_failed",
        reason:
          "fold could not run the integration checks of the review batch: read the run's log, fix the fault, then integrate the batch again",
      }),
    ]);
    expect(group?.lines[0]).toMatchObject({
      chip: "rb-3",
      text: "fold could not run the integration checks of this review batch (cr-20, stored on P-7 v2)",
      href: "/p/demo/proposals/P-7",
      runHref: "/p/demo/runs/cr-20",
    });
  });

  it("leaves out what a blocked integration item does not name", () => {
    expect(
      integrationBlockedText({
        proposal: "P-2",
        version: null,
        run: null,
        batch: null,
        integration_reason: null,
      }),
    ).toBe("fold could not run its integration checks");
    expect(
      integrationBlockedText({
        proposal: null,
        version: null,
        run: null,
        batch: "rb-3",
        integration_reason: "fold_failed",
      }),
    ).toBe("fold could not run the integration checks of this review batch");
    expect(
      integrationBlockedText({
        proposal: "P-2",
        version: null,
        run: "cr-1",
        batch: "rb-3",
        integration_reason: "fold_failed",
      }),
    ).toBe(
      "fold could not run the integration checks of this review batch (cr-1, stored on P-2)",
    );
    const [group] = needsYouGroups("demo", [
      needsItem({ kind: "integration_blocked", proposal: "P-2" }),
    ]);
    expect(group?.lines[0]?.runHref).toBeNull();
  });

  it("puts a blocked integration in the waiting group, after a hold", () => {
    expect(GROUP_OF.integration_blocked).toBe("wait");
    const [group] = needsYouGroups("demo", [
      needsItem({ kind: "integration_blocked", proposal: "P-2", run: "cr-1" }),
      needsItem({ kind: "blocker", task: "T-3", reason: "wait" }),
    ]);
    expect(group?.lines.map((l) => l.kind)).toEqual([
      "blocker",
      "integration_blocked",
    ]);
  });

  it("places every kind in one of the three groups", () => {
    expect(new Set(Object.values(GROUP_OF))).toEqual(
      new Set(["ask", "wait", "project"]),
    );
    expect(Object.keys(GROUP_OF)).toHaveLength(31);
  });

  it("drops an empty group and words a missing tool", () => {
    const groups = needsYouGroups("demo", [
      needsItem({ kind: "permission", agent: "w" }),
    ]);
    expect(groups).toHaveLength(1);
    expect(groups[0]?.lines[0]?.text).toBe("asks to use a tool");
    expect(groups[0]?.lines[0]?.href).toBe("/p/demo/agents?question=");
  });

  it("links a review or draft without its id to the list it belongs to", () => {
    const [group] = needsYouGroups("demo", [
      needsItem({ kind: "human_review" }),
      needsItem({ kind: "request_draft" }),
    ]);
    const [review, draft] = group?.lines ?? [];
    expect(review?.href).toBe("/p/demo/proposals/");
    expect(draft?.href).toBe("/p/demo/requests/");
    expect(needsYouGroups("demo", [needsItem()])[0]?.lines[0]?.href).toBe(
      "/p/demo/messages",
    );
  });

  it("names a question by its header", () => {
    const choices = [{ label: "Red", description: null }];
    expect(
      questionText({ header: "Chart library", choices, questions: 1 }),
    ).toBe("asks about Chart library");
    expect(questionText({ header: null, choices, questions: 1 })).toBe(
      "asks you to choose",
    );
    expect(questionText({ header: null, choices: [], questions: 1 })).toBe(
      "asks a question",
    );
  });

  it("says how often the agent asked again in the thread", () => {
    const plain = { header: null, choices: [], questions: 1 };
    expect(questionText({ ...plain, later_asks: [] })).toBe("asks a question");
    expect(questionText({ ...plain, later_asks: ["m-9"] })).toBe(
      "asks a question, and asked again once in its thread",
    );
    expect(
      questionText({ ...plain, later_asks: ["m-9", "m-11", "m-12"] }),
    ).toBe("asks a question, and asked again 3 times in its thread");
  });

  it("names who answers what waits, named people first", () => {
    const now = 10 * 60 * 60_000;
    expect(peopleText([], now)).toBeNull();
    expect(
      peopleText(
        [
          { human: "ana", items: 2, new: 1, oldest: now - 3 * 60 * 60_000 },
          { human: null, items: 1, new: 0, oldest: now - 5 * 60_000 },
        ],
        now,
      ),
    ).toBe("ana 2, 1 new, oldest 3 h · anyone 1, oldest 5 min");
  });

  it("counts the questions of a set of several", () => {
    expect(questionText({ header: null, choices: [], questions: 3 })).toBe(
      "asks 3 questions",
    );
  });

  it("trims a title for the second line and leaves a blank one out", () => {
    expect(titleText("  Padded  ")).toBe("Padded");
    expect(titleText("   ")).toBeNull();
    expect(titleText(null)).toBeNull();
  });

  it("gives a question no title", () => {
    const [group] = needsYouGroups("demo", [
      needsItem({ kind: "question", agent: "w", title: "ignored" }),
    ]);
    expect(group?.lines[0]?.title).toBeNull();
  });

  it("shows the call of a permission as its title", () => {
    const [group] = needsYouGroups("demo", [
      needsItem({ kind: "permission", agent: "w", title: " echo `a` ↵ ls " }),
      needsItem({ kind: "permission", agent: "w", title: null }),
    ]);
    expect(group?.lines[0]?.title).toBe(codeData("echo `a` ↵ ls"));
    expect(group?.lines[1]?.title).toBeNull();
  });

  it("lists ready human tasks and holds last, each opening its task", () => {
    const groups = needsYouGroups("demo", [
      needsItem({
        kind: "blocker",
        screen: "task",
        task: "T-2",
        title: "Wire the Meta login",
        reason: "Wait for the app id",
      }),
      needsItem({ kind: "question", message: "m-1" }),
      needsItem({
        kind: "human_task",
        screen: "task",
        task: "T-1",
        title: "Verify the app on Meta",
      }),
    ]);
    expect(groups.map((g) => g.title)).toEqual([
      "Agents ask you",
      "Waiting for you",
    ]);
    expect(allLines(groups)[1]).toMatchObject({
      key: "human_task:T-1",
      chip: "T-1",
      person: null,
      task: null,
      text: "is ready for a person to do",
      title: "Verify the app on Meta",
      href: "/p/demo/t/T-1",
    });
    expect(allLines(groups)[2]).toMatchObject({
      key: "blocker:T-2",
      chip: "T-2",
      task: null,
      text: "is on hold",
      title: "Wait for the app id",
      href: "/p/demo/t/T-2",
    });
    const [bare] = needsYouGroups("demo", [needsItem({ kind: "blocker" })]);
    expect(bare?.lines[0]).toMatchObject({
      title: null,
      href: "/p/demo/t/",
    });
    const [human] = needsYouGroups("demo", [needsItem({ kind: "human_task" })]);
    expect(human?.lines[0]?.href).toBe("/p/demo/t/");
  });

  it("lists a proposed project rule as waiting, opening the knowledge entries", () => {
    const [group] = needsYouGroups("demo", [
      needsItem({
        kind: "knowledge_rule",
        screen: "knowledge",
        knowledge: "K-3",
        title: "Keep the cache at 80k",
      }),
    ]);
    expect(group?.title).toBe("Waiting for you");
    expect(group?.lines[0]).toMatchObject({
      key: "knowledge_rule:K-3",
      chip: "K-3",
      person: null,
      text: "is a proposed project rule, which agents follow only once you verify it",
      title: "Keep the cache at 80k",
      href: "/p/demo/knowledge",
    });
    const [bare] = needsYouGroups("demo", [
      needsItem({ kind: "knowledge_rule" }),
    ]);
    expect(bare?.lines[0]).toMatchObject({ chip: null, title: null });
  });

  it("lists a goal version that waits for approval, opening that exact version", () => {
    const [group] = needsYouGroups("demo", [
      needsItem({
        kind: "goal_paused",
        screen: "goal",
        goal: "G-1",
        version: 1,
        since: 50,
        title: "Save drafts offline",
        reason: "Wait for the storage review.",
      }),
      needsItem({
        kind: "goal_approval",
        screen: "goal",
        goal: "G-2",
        version: 3,
        title: "Reports load in a second",
        reason: "it replaces the active v2",
      }),
      needsItem({
        kind: "goal_cancelled",
        screen: "goal",
        goal: "G-4",
        version: 2,
        title: "Import old notes",
      }),
    ]);
    expect(group?.title).toBe("Waiting for you");
    expect(group?.lines).toMatchObject([
      {
        key: "goal_approval:G-2:3",
        chip: "G-2",
        person: null,
        task: null,
        text: "v3 waits for your approval; it replaces the active v2",
        title: "Reports load in a second",
        href: "/p/demo/goals/G-2?version=3",
      },
      {
        key: "goal_paused:G-1:50",
        chip: "G-1",
        text: "is paused: its new work starts once a person resumes it",
        title: "Wait for the storage review.",
        href: "/p/demo/goals/G-1",
      },
      {
        key: "goal_cancelled:G-4",
        chip: "G-4",
        text: "is cancelled and still has open proposals or claims for a person to close",
        title: "Import old notes",
        href: "/p/demo/goals/G-4",
      },
    ]);
    const [first] = needsYouGroups("demo", [
      needsItem({ kind: "goal_approval", goal: "G-5", version: 1 }),
    ]);
    expect(first?.lines[0]?.text).toBe("v1 waits for your approval");
  });

  it("links a conflicting human change to the history of main", () => {
    const [group] = needsYouGroups("demo", [
      needsItem({
        kind: "human_change",
        screen: "repository",
        human: "ana",
        commit: "9f2c4e1a7b3d5f6e8a0c2b4d6f8e0a1c3b5d7f9e",
        paths: ["README.md", "src/lib.rs"],
      }),
    ]);
    expect(group?.title).toBe("Project");
    expect(group?.lines[0]).toMatchObject({
      key: "human_change:9f2c4e1a7b3d5f6e8a0c2b4d6f8e0a1c3b5d7f9e",
      chip: "9f2c4e1",
      person: null,
      title: "README.md and 1 more",
      text: "conflicts with main; the main agent explains it",
      href: "/p/demo/repository",
    });
    const [bare] = needsYouGroups("demo", [
      needsItem({ kind: "human_change" }),
    ]);
    expect(bare?.lines[0]).toMatchObject({ chip: null, title: null });
    expect(pathsText([])).toBeNull();
    expect(pathsText(["src/forms/index.ts"])).toBe("src/forms/index.ts");
    expect(pathsText(["a.md", "b.md", "c.md"])).toBe("a.md and 2 more");
    expect(pathsText(["a`b.md", "c.md"])).toBe("a\\`b.md and 1 more");
    expect(titleText(" Wait for `x` ")).toBe("Wait for \\`x\\`");
    expect(
      questionText({ header: "Use `pnpm`?", choices: [], questions: 1 }),
    ).toBe("asks about Use \\`pnpm\\`?");
  });

  it("links a Git branch that fold did not move to the history of main with the command that brings it back", () => {
    const [group] = needsYouGroups("demo", [
      needsItem({
        kind: "head_moved",
        screen: "repository",
        reason: "run `git switch main` in the project folder",
      }),
    ]);
    expect(group?.title).toBe("Project");
    expect(group?.lines[0]).toMatchObject({
      person: null,
      chip: null,
      title: "run `git switch main` in the project folder",
      text: "fold does not update the project folder until the Git branch is back",
      href: "/p/demo/repository",
    });
  });

  it("links a project folder that waits on the human's changes to the history of main with the files that hold it back", () => {
    const [group] = needsYouGroups("demo", [
      needsItem({
        kind: "folder_held",
        screen: "repository",
        reason: "run `fld record`, or take the changes back",
        paths: ["README.md", "src/app.ts"],
      }),
    ]);
    expect(group?.title).toBe("Project");
    expect(group?.lines[0]).toMatchObject({
      person: null,
      chip: null,
      title: "README.md and 1 more",
      text: "Changes were made in your project. Undo the changes or save them using `fld record`",
      href: "/p/demo/repository",
    });
  });

  it("shows a worker's change of the project folder by its agent, with the counted files, to settle in place", () => {
    const [group] = needsYouGroups("demo", [
      needsItem({
        kind: "agent_change",
        screen: "repository",
        agent: "reviewer-35",
        agents: ["reviewer-35"],
        paths: ["README.md", "junk1.txt", "junk2.txt"],
      }),
    ]);
    expect(group?.title).toBe("Project");
    expect(group?.lines[0]).toMatchObject({
      person: "reviewer-35",
      chip: null,
      title: null,
      files: { count: "3 files", first: "README.md", more: 2 },
      text: "changed files in the project folder while it worked",
      href: null,
      dismiss: null,
      settle: {
        paths: ["README.md", "junk1.txt", "junk2.txt"],
        agents: ["reviewer-35"],
      },
    });
    expect(group?.lines[0]?.key).toBe("agent_change:0");
    expect(filesSummary(["a.txt"])).toEqual({
      count: "1 file",
      first: "a.txt",
      more: 0,
    });
    expect(filesSummary([])).toBeNull();
  });

  it("names several agents of a worker's change by @name in the words", () => {
    const line = (agents: string[]) =>
      needsYouGroups("demo", [
        needsItem({ kind: "agent_change", screen: "repository", agents }),
      ])[0]?.lines[0];
    expect(line(["backend", "web-lead"])).toMatchObject({
      person: null,
      text: "@backend and @web-lead changed files in the project folder while they worked",
    });
    expect(line(["a", "b", "c"])?.text).toBe(
      "3 agents changed files in the project folder while they worked",
    );
  });

  it("shows shared files that changed while a worker worked by the agent, with a Dismiss that ends every such item", () => {
    const [group] = needsYouGroups("demo", [
      needsItem({
        kind: "shared_changed",
        screen: "repository",
        agent: "web-worker",
        paths: ["design/home.pen"],
      }),
      needsItem({
        kind: "shared_changed",
        screen: "repository",
        agent: "backend",
        paths: ["design/a.pen", "docs/spec.pdf"],
      }),
    ]);
    expect(group?.title).toBe("Project");
    expect(group?.lines[0]).toMatchObject({
      person: "web-worker",
      title: null,
      files: { count: "1 file", first: "design/home.pen", more: 0 },
      text: "changed a shared file while it worked. Check the file, then dismiss this",
      href: null,
      settle: null,
      dismiss: 2,
    });
    expect(group?.lines[1]).toMatchObject({
      text: "changed shared files while it worked. Check the files, then dismiss this",
      files: { count: "2 files", first: "design/a.pen", more: 1 },
      dismiss: 2,
    });
  });

  it("shows an unstash whose conflict markers wait with the conflicted files, opening the repository screen that resets the folder", () => {
    const [group] = needsYouGroups("demo", [
      needsItem({
        kind: "unstash_conflicted",
        screen: "repository",
        reason:
          "fix the conflict markers in these files, then run `fld record`",
        paths: ["src/forms/index.ts", "src/forms/a.ts", "src/forms/b.ts"],
      }),
    ]);
    expect(group?.title).toBe("Project");
    expect(group?.lines[0]).toMatchObject({
      person: null,
      chip: null,
      task: null,
      title: "src/forms/index.ts and 2 more",
      text: "Unstash conflicts. Fix the files and run `fld record`",
      href: "/p/demo/repository",
    });
  });

  it("shows main's invalid checks file with its file, line and problem, opening nothing", () => {
    const [group] = needsYouGroups("demo", [
      needsItem({
        kind: "checks_file_invalid_on_main",
        screen: "repository",
        title: "fold-checks.toml line 12: unknown field `tiemout`",
        paths: ["fold-checks.toml"],
      }),
    ]);
    expect(group?.title).toBe("Project");
    expect(group?.lines[0]).toMatchObject({
      person: null,
      chip: null,
      task: null,
      title: "fold-checks.toml line 12: unknown field \\`tiemout\\`",
      text: "Integrations wait until the checks file on main is fixed",
      href: null,
    });
  });

  it("shows a failed setup preflight after main's checks file in Project, with the log's end and its actions under a line that opens nothing", () => {
    const groups = needsYouGroups("demo", [
      needsItem({
        kind: "setup_preflight_failed",
        screen: "repository",
        title: "The [setup] of fold-checks.toml failed on main r1 (exit 4)",
        paths: ["fold-checks.toml"],
        log: "error: .env not found",
        actions: [
          { action: "run_setup_again" },
          { action: "let_starts_continue" },
        ],
      }),
      needsItem({ kind: "checks_file_invalid_on_main", paths: ["a.toml"] }),
    ]);
    expect(groups.map((g) => g.title)).toEqual(["Project"]);
    expect(lineKinds(groups)).toEqual([
      "checks_file_invalid_on_main",
      "setup_preflight_failed",
    ]);
    expect(allLines(groups)[1]).toMatchObject({
      person: null,
      chip: null,
      task: null,
      key: "setup_preflight_failed",
      text: "Task workers wait until the setup passes",
      href: null,
      setup: {
        log: "error: .env not found",
        actions: ["run_setup_again", "let_starts_continue"],
      },
    });
    expect(allLines(groups)[0]?.setup).toBeNull();
  });

  it("shows a failed cleanup in Project after the setup preflight, with its folder detail under a line that opens the repository", () => {
    const groups = needsYouGroups("demo", [
      needsItem({
        kind: "cleanup_failed",
        screen: "repository",
        title: "The [cleanup] of fold-checks.toml failed in ws-12 (exit 4)",
        code: "workspace_cleanup_failed",
        folder: "ws-12",
        paths: ["fold-checks.toml"],
        log: "error: db is up",
        reason: "Stop the services, then run `fld gc`",
      }),
      needsItem({ kind: "setup_preflight_failed", log: "x" }),
    ]);
    expect(groups.map((g) => g.title)).toEqual(["Project"]);
    expect(lineKinds(groups)).toEqual([
      "setup_preflight_failed",
      "cleanup_failed",
    ]);
    expect(allLines(groups)[1]).toMatchObject({
      key: "cleanup_failed:ws-12",
      text: "A cleanup failed. Services may still run",
      title: "The [cleanup] of fold-checks.toml failed in ws-12 (exit 4)",
      href: "/p/demo/repository",
      wholeTitle: true,
      setup: null,
      cleanup: {
        timedOut: false,
        folder: { kind: "workspace", id: "ws-12" },
        log: "error: db is up",
        paths: ["fold-checks.toml"],
        reason: "Stop the services, then run `fld gc`",
      },
    });
  });

  it("words a timed-out cleanup of the check folder, and keeps an item without folder and code", () => {
    const lines = allLines(
      needsYouGroups("demo", [
        needsItem({
          kind: "cleanup_failed",
          code: "workspace_cleanup_timed_out",
          folder: "checks",
        }),
        needsItem({ kind: "cleanup_failed" }),
      ]),
    );
    expect(lines.map((line) => line.text)).toEqual([
      "A cleanup ran out of time. Services may still run",
      "A cleanup failed. Services may still run",
    ]);
    expect(lines[0]?.cleanup?.folder).toEqual({ kind: "checks" });
    expect(lines[1]?.cleanup?.folder).toBeNull();
    expect(lines[1]?.key).toBe("cleanup_failed:1");
    expect(lines[1]?.cleanup?.log).toBeNull();
  });

  it("puts an unstash conflict, then main's checks file, after the holds", () => {
    const groups = needsYouGroups("demo", [
      needsItem({ kind: "checks_file_invalid_on_main", paths: ["a.toml"] }),
      needsItem({ kind: "unstash_conflicted", paths: ["a.md"] }),
      needsItem({ kind: "blocker", task: "T-3" }),
    ]);
    expect(lineKinds(groups)).toEqual([
      "blocker",
      "unstash_conflicted",
      "checks_file_invalid_on_main",
    ]);
  });

  it("shows a worker that cannot reach fold with the command that brings it back, last of the groups", () => {
    const groups = needsYouGroups("demo", [
      needsItem({
        kind: "worker_unreachable",
        screen: "worker",
        agent: "backend-lead",
        reason: "run `fld restart`; the daemon then resumes the worker",
      }),
      needsItem({ kind: "checks_file_invalid_on_main", paths: ["a.toml"] }),
    ]);
    expect(lineKinds(groups)).toEqual([
      "checks_file_invalid_on_main",
      "worker_unreachable",
    ]);
    expect(groups.map((g) => g.title)).toEqual(["Project"]);
    expect(allLines(groups)[1]).toMatchObject({
      person: "backend-lead",
      chip: null,
      task: null,
      title: "run `fld restart`; the daemon then resumes the worker",
      text: "cannot reach fold and stopped",
      href: "/p/demo/agents",
    });
  });

  it("shows a stalled worker with what fold saw in the words of its chip, the restart command and Restart worker for a worker fold runs", () => {
    const activity = {
      state: "long_call" as const,
      slot: null,
      call: "command" as const,
      since: 1_760_000_000_000,
      supervised: true,
      told: ["web-lead"],
      parked_by: null,
      wait_for: null,
    };
    const groups = needsYouGroups(
      "demo",
      [
        needsItem({
          kind: "worker_stalled",
          screen: "task",
          agent: "web-worker",
          task: "T-12",
          reason:
            "restart it in a new session: `fld worker restart web-worker`",
          activity,
        }),
        needsItem({
          kind: "worker_stalled",
          screen: "task",
          agent: "frontend",
          task: "T-13",
          reason:
            "fold does not run its session; check the session where it runs",
          activity: {
            ...activity,
            state: "silent",
            slot: null,
            call: null,
            supervised: false,
          },
        }),
        needsItem({
          kind: "worker_stalled",
          screen: "task",
          agent: "api-worker",
          task: "T-14",
          activity: { ...activity, state: "failed", call: null },
        }),
        needsItem({
          kind: "worker_stalled",
          screen: "task",
          agent: "db-worker",
          task: "T-15",
          activity: { ...activity, call: "tool" },
        }),
        needsItem({
          kind: "worker_stalled",
          agent: "old-worker",
          activity: null,
        }),
      ],
      1_760_000_000_000 + 25 * 60_000,
    );
    expect(groups.map((g) => g.title)).toEqual(["Waiting for you"]);
    const [command, silent, failed, tool, unknown] = allLines(groups);
    expect(command).toMatchObject({
      kind: "worker_stalled",
      person: null,
      task: "T-12",
      title: "Restart it in a new session: `fld worker restart web-worker`",
      text: "A command of @web-worker has run for 25 min",
      href: "/p/demo/t/T-12",
      restart: "web-worker",
    });
    expect(silent).toMatchObject({
      text: "No activity from @frontend for 25 min",
      title: "fold does not run its session; check the session where it runs",
      restart: null,
    });
    expect(failed?.text).toBe("@api-worker failed");
    expect(tool?.text).toBe("A tool call of @db-worker has run for 25 min");
    expect(unknown?.text).toBe("@old-worker stalled");
  });

  it("shows a stale claim with what the person does, after the stalls, and offers the restart only when the daemon names it", () => {
    const groups = needsYouGroups("demo", [
      needsItem({
        kind: "stale_claim",
        screen: "task",
        agent: "backend-worker",
        task: "T-378",
        action: "message_worker",
        reason:
          "its process ended; message @backend-worker to resume it in its session, or restart it in a new session: `fld worker restart backend-worker`",
      }),
      needsItem({
        kind: "stale_claim",
        screen: "task",
        agent: "reviewer-9",
        task: "T-12",
        proposal: "P-4",
        action: "restart_worker",
        reason:
          "it runs but makes no fold call; restart it in a new session: `fld worker restart reviewer-9`",
      }),
      needsItem({
        kind: "worker_stalled",
        screen: "task",
        agent: "web-worker",
        task: "T-3",
      }),
    ]);
    expect(groups.map((g) => g.title)).toEqual(["Waiting for you"]);
    expect(lineKinds(groups)).toEqual([
      "worker_stalled",
      "stale_claim",
      "stale_claim",
    ]);
    const [, message, restart] = allLines(groups);
    expect(message).toMatchObject({
      person: "backend-worker",
      chip: null,
      task: "T-378",
      text: "holds a stale claim",
      title:
        "Its process ended; message @backend-worker to resume it in its session, or restart it in a new session: `fld worker restart backend-worker`",
      href: "/p/demo/t/T-378",
      restart: null,
      wholeTitle: true,
    });
    expect(restart).toMatchObject({
      person: "reviewer-9",
      task: null,
      text: "holds a stale review claim on P-4",
      href: "/p/demo/t/T-12",
      restart: "reviewer-9",
    });
  });

  it("shows a worker that cannot reach the model with Claude Code's error and what to check, after the workers that cannot reach fold", () => {
    const groups = needsYouGroups("demo", [
      needsItem({
        kind: "worker_model_unreachable",
        screen: "worker",
        agent: "web-lead",
        title: "Invalid `key`",
        reason: "check the sign-in, or run `fld doctor`",
      }),
      needsItem({ kind: "worker_unreachable", agent: "api-lead" }),
      needsItem({ kind: "worker_model_unreachable", agent: "api-worker" }),
    ]);
    expect(lineKinds(groups)).toEqual([
      "worker_unreachable",
      "worker_model_unreachable",
      "worker_model_unreachable",
    ]);
    expect(groups.map((g) => g.title)).toEqual(["Project"]);
    expect(allLines(groups)[1]).toMatchObject({
      person: "web-lead",
      chip: null,
      task: null,
      title: "Invalid \\`key\\`",
      text: "cannot reach the model: check the sign-in, or run `fld doctor`",
      href: "/p/demo/agents",
      wholeTitle: false,
    });
    expect(allLines(groups)[2]).toMatchObject({
      person: "api-worker",
      title: null,
      text: "cannot reach the model",
    });
  });

  it("shows the turns that cannot reach the model as one project line with who waits and what fold does", () => {
    const groups = needsYouGroups("demo", [
      needsItem({
        kind: "worker_model_unreachable",
        screen: "worker",
        agent: null,
        agents: ["api-lead", "web-lead"],
        title: "API Error: Can't reach the API server",
        reason: "fold runs each waiting turn again once the model answers",
      }),
    ]);
    expect(groups.map((g) => g.title)).toEqual(["Project"]);
    expect(allLines(groups)[0]).toMatchObject({
      person: null,
      chip: null,
      text: "fold cannot reach the model",
      title:
        "@api-lead and @web-lead wait; fold runs each waiting turn again once the model answers",
      href: "/p/demo/agents",
      actions: [],
      wholeTitle: true,
    });
  });

  it("shows a refused login as one project line that names the account, its fix, the pause and the switches", () => {
    const refused = needsItem({
      kind: "login_refused",
      screen: "worker",
      agents: ["api-lead", "web-lead"],
      account: "work-a",
      title: "Invalid API key · Please run /login",
      reason: "check `fld account list` on the host, or switch the account",
      actions: [
        { action: "pause" },
        { action: "switch_account", account: "default" },
        { action: "switch_account", account: "work-b" },
      ],
    });
    const groups = needsYouGroups("demo", [
      refused,
      needsItem({ kind: "worker_unreachable", agent: "api-lead" }),
    ]);
    expect(lineKinds(groups)).toEqual(["worker_unreachable", "login_refused"]);
    expect(allLines(groups)[1]).toMatchObject({
      person: null,
      chip: null,
      task: null,
      text: "The Claude Code login of work-a was refused",
      title:
        "@api-lead and @web-lead wait; check `fld account list` on the host, or switch the account",
      href: "/p/demo/agents",
      wholeTitle: true,
      actions: ["pause", "switch_account", "switch_account"],
      switchTo: ["default", "work-b"],
    });
    expect(GROUP_OF.login_refused).toBe("project");
  });

  it("offers a switch only for the provider of the failed launch, never a guessed one", () => {
    const refused = (provider?: "anthropic" | "openai") =>
      allLines(
        needsYouGroups("demo", [
          needsItem({
            kind: "login_refused",
            screen: "worker",
            agents: ["web-lead"],
            account: "gpt-1",
            selected_account: "gpt-2",
            provider,
          }),
        ]),
      )[0];
    expect(refused("openai")?.selection).toEqual({
      provider: "openai",
      selected: "gpt-2",
    });
    expect(refused()?.selection).toBeNull();
    expect(refused("openai")?.waiting).toEqual(["web-lead"]);
  });

  it("names Claude Code's own login for default and for an item without an account", () => {
    expect(loginRefusedText("default")).toBe("Claude Code's login was refused");
    expect(loginRefusedText(null)).toBe("Claude Code's login was refused");
    expect(loginRefusedText(undefined)).toBe("Claude Code's login was refused");
    expect(loginRefusedText("work`b")).toBe(
      `The Claude Code login of ${codeData("work`b")} was refused`,
    );
  });

  it("names the harness whose login of a named account was refused", () => {
    expect(loginRefusedText("work", "claude")).toBe(
      `The Claude Code login of ${codeData("work")} was refused`,
    );
    expect(loginRefusedText("work", "omp")).toBe(
      `The omp login of ${codeData("work")} was refused`,
    );
    expect(loginRefusedText("default", "omp")).toBe(
      "omp's own login was refused",
    );
    const line = allLines(
      needsYouGroups("demo", [
        needsItem({
          kind: "login_refused",
          screen: "worker",
          agents: ["review"],
          provider: "anthropic",
          runtime: "omp",
          account: "work",
        }),
      ]),
    )[0];
    expect(line?.text).toBe(`The omp login of ${codeData("work")} was refused`);
  });

  it("says Reset time unknown for an omp limit without a reset, and shows a known one", () => {
    const now = new Date(2026, 10, 14, 9, 0).getTime();
    const unknown = needsItem({
      kind: "usage_limit",
      screen: "worker",
      agents: ["review"],
      limit: "usage",
      runtime: "omp",
      provider: "openai-codex",
      reset: null,
      resets_at: null,
      reason: "fold tries one waiting turn again with a growing wait",
    });
    const [line] = allLines(needsYouGroups("demo", [unknown], now));
    expect(line?.text).toBe(
      `${providerName("openai-codex")} reached its usage limit. ${RESET_UNKNOWN}`,
    );
    expect(
      `${line?.title ?? ""} ${line?.text ?? ""}`.split(RESET_UNKNOWN),
      "the line says it once",
    ).toHaveLength(2);
    const at = new Date(2026, 10, 14, 10, 30).getTime();
    const [known] = allLines(
      needsYouGroups("demo", [needsItem({ ...unknown, resets_at: at })], now),
    );
    expect(known?.text).toBe(
      `${providerName("openai-codex")} reached its usage limit, which resets at 10:30 ${formatTimeZone(at)}`,
    );
  });

  it("shows a spend limit as no usage limit: no reset, no switch, a pause, and a continue for each worker", () => {
    const capped = needsItem({
      kind: "cost_cap",
      screen: "worker",
      agents: ["review", "web-lead"],
      account: "work-a",
      provider: "anthropic",
      runtime: "claude",
      title: "You've hit your monthly spend limit",
      reason: "fold does not run these turns again by itself",
      actions: [{ action: "pause" }],
    });
    const groups = needsYouGroups("demo", [capped]);
    expect(groups.map((group) => group.id)).toEqual(["project"]);
    expect(allLines(groups)[0]).toMatchObject({
      key: "demo:cost_cap:claude:anthropic:work-a",
      person: null,
      text: "work-a stopped at a spend limit",
      title:
        "@review and @web-lead wait; fold does not run these turns again by itself",
      actions: ["pause"],
      switchTo: [],
      selection: null,
      restart: null,
      proceed: ["review", "web-lead"],
      href: "/p/demo/agents",
    });
    expect(costCapText({ provider: "openai-codex" })).toBe(
      `${providerName("openai-codex")} stopped at a spend limit`,
    );
    expect(costCapText({})).toBe("Claude Code stopped at a spend limit");
  });

  it("offers a restart in a new session for a worker whose context is full", () => {
    const groups = needsYouGroups("demo", [
      needsItem({
        kind: "context_exhausted",
        screen: "worker",
        agent: "review",
        agents: ["review"],
        title: "Prompt is too long",
        reason: "restart the worker in a new session",
      }),
    ]);
    expect(groups.map((group) => group.id)).toEqual(["wait"]);
    expect(allLines(groups)[0]).toMatchObject({
      key: "context_exhausted:review",
      person: "review",
      text: "no longer fits its model's context window",
      title: "Restart the worker in a new session",
      restart: "review",
      selection: null,
      actions: [],
    });
  });

  it("names the runtime a moved worker could not start on, what the person does and the switch back", () => {
    const groups = needsYouGroups("demo", [
      needsItem({
        kind: "runtime_move_failed",
        screen: "worker",
        agent: "builder",
        runtime: "omp",
        from_runtime: "claude",
        from_model: "sonnet",
        title: "omp_unsupported",
        reason:
          "fold kept its claims, tasks and proposals and does not move it back to Claude Code by itself",
        actions: [{ action: "switch_back" }],
      }),
      needsItem({ kind: "runtime_move_failed", screen: "worker", agent: null }),
    ]);
    expect(groups.map((group) => group.id)).toEqual(["wait"]);
    expect(allLines(groups)[0]).toMatchObject({
      key: "runtime_move_failed:builder",
      person: "builder",
      text: "could not start on omp",
      title:
        "fold kept its claims, tasks and proposals and does not move it back to Claude Code by itself",
      href: "/p/demo/agents",
      wholeTitle: true,
      actions: ["switch_back"],
      switchBack: {
        agent: "builder",
        runtime: "claude",
        model: "sonnet",
        moved: "omp",
      },
    });
    expect(allLines(groups)[1]).toMatchObject({
      text: "could not start on its new runtime",
      switchBack: null,
    });
  });

  it("shows a usage limit as one project line with its reset and the pause action, opening the agents, after the workers that cannot reach fold", () => {
    const limit = needsItem({
      kind: "usage_limit",
      screen: "worker",
      agents: ["web-lead"],
      limit: "weekly",
      account: "work-a",
      reset: "Mon 12:00am",
      title: "You've hit your weekly limit · resets Mon 12:00am",
      reason: "fold runs each waiting turn again after the reset",
      actions: [{ action: "pause" }],
    });
    const groups = needsYouGroups("demo", [
      limit,
      needsItem({ kind: "worker_unreachable", agent: "api-lead" }),
    ]);
    expect(lineKinds(groups)).toEqual(["worker_unreachable", "usage_limit"]);
    expect(allLines(groups)[1]).toMatchObject({
      person: null,
      chip: null,
      text: "work-a reached its weekly limit, which resets Mon 12:00am",
      title:
        "@web-lead waits; fold runs each waiting turn again after the reset",
      href: "/p/demo/agents",
      wholeTitle: true,
      actions: ["pause"],
      switchTo: [],
      waiting: ["web-lead"],
    });
    expect(allLines(groups)[0]?.waiting).toEqual([]);
    const switching = needsYouGroups("demo", [
      needsItem({
        ...limit,
        actions: [
          { action: "pause" },
          { action: "switch_account", account: "work-b" },
          { action: "switch_account" },
          { action: "switch_account", account: "personal" },
        ],
      }),
    ]);
    expect(allLines(switching)[0]).toMatchObject({
      actions: ["pause", "switch_account", "switch_account", "switch_account"],
      switchTo: ["work-b", "personal"],
    });
    const now = new Date(2026, 10, 14, 9, 0).getTime();
    const at = new Date(2026, 10, 14, 13, 50).getTime();
    expect(limitText({ limit: "usage", reset: null, resets_at: at }, now)).toBe(
      `Claude Code reached its usage limit, which resets at 13:50 ${formatTimeZone(at)}`,
    );
    const seen = new Date(2026, 10, 14, 8, 41).getTime();
    expect(
      limitText(
        { limit: "usage", reset: null, resets_at: at, reset_seen_at: seen },
        now,
      ),
    ).toBe(
      `Claude Code reached its usage limit, which resets at 13:50 ${formatTimeZone(at)} (seen 08:41)`,
    );
    expect(
      limitText(
        {
          limit: "weekly",
          reset: "Mon 12:00am",
          resets_at: null,
          reset_seen_at: seen,
        },
        now,
      ),
    ).toBe(
      "Claude Code reached its weekly limit, which resets Mon 12:00am (seen 08:41)",
    );
    expect(
      limitText(
        { limit: "weekly", reset: null, resets_at: null, reset_seen_at: seen },
        now,
      ),
    ).toBe("Claude Code reached its weekly limit. Reset time unknown");
    expect(
      limitText({ limit: "sonnet", reset: null, resets_at: null }, now),
    ).toBe("Claude Code reached its Sonnet limit. Reset time unknown");
    expect(
      limitText({ limit: "opus", reset: "3:45pm `x`", resets_at: at }, now),
    ).toBe("Claude Code reached its Opus limit, which resets 3:45pm \\`x\\`");
    expect(
      limitText(
        {
          limit: "session",
          account: "default",
          reset: null,
          resets_at: null,
        },
        now,
      ),
    ).toBe("default reached its session limit. Reset time unknown");
    expect(
      limitText(
        { limit: "opus", account: "work-b", reset: null, resets_at: null },
        now,
      ),
    ).toBe("work-b reached its Opus limit. Reset time unknown");
    expect(waitersText(["a", "b", "c"], null)).toBe("3 agents wait");
  });

  it("shows a worker whose claude the daemon cannot find with the fix, after the worker connections", () => {
    const groups = needsYouGroups("demo", [
      needsItem({
        kind: "claude_not_found",
        screen: "worker",
        agent: "web-worker",
        reason: "install Claude Code, then run `fld restart`",
      }),
      needsItem({
        kind: "worker_unreachable",
        screen: "worker",
        agent: "backend-lead",
        reason: "run `fld restart`",
      }),
    ]);
    expect(lineKinds(groups)).toEqual([
      "worker_unreachable",
      "claude_not_found",
    ]);
    expect(groups.map((g) => g.title)).toEqual(["Project"]);
    expect(allLines(groups)[1]).toMatchObject({
      person: "web-worker",
      chip: null,
      task: null,
      title: "install Claude Code, then run `fld restart`",
      text: "cannot start: the daemon finds no claude",
      href: "/p/demo/agents",
    });
  });

  it("shows a notice target fold turned off in the project group, last, with a link to the settings", () => {
    const groups = needsYouGroups("demo", [
      needsItem({
        kind: "notify_target_off",
        screen: "settings",
        target: "nt-3",
        title: "Release bot",
      }),
      needsItem({
        kind: "claude_not_found",
        screen: "worker",
        agent: "web-worker",
      }),
      needsItem({ kind: "blocker", screen: "task", task: "T-1" }),
    ]);
    expect(groups.map((g) => g.id)).toEqual(["wait", "project"]);
    expect(groups[1]?.lines.map((line) => line.kind)).toEqual([
      "claude_not_found",
      "notify_target_off",
    ]);
    expect(groups[1]?.lines[1]).toMatchObject({
      person: null,
      chip: "nt-3",
      task: null,
      title: "Release bot",
      href: "/p/demo/settings",
    });
    expect(groups[1]?.lines[1]).not.toHaveProperty("hint");
  });
});

describe("fullTitle", () => {
  const cut = { href: "/p/demo/t/T-1", restart: null, wholeTitle: false };

  it("gives the whole title as plain words, its commands without their marks", () => {
    expect(fullTitle({ ...cut, title: "Record changes in an audit log" })).toBe(
      "Record changes in an audit log",
    );
    expect(
      fullTitle({
        ...cut,
        title: "fold-checks.toml line 12: unknown field `tiemout`",
      }),
    ).toBe("fold-checks.toml line 12: unknown field tiemout");
    expect(fullTitle({ ...cut, title: "a \\`b\\` path" })).toBe("a `b` path");
    expect(fullTitle({ ...cut, title: null })).toBeNull();
  });

  it("gives no tooltip to a title the line shows whole", () => {
    const title = "fold runs each waiting turn again after the reset";
    expect(wrapsWhole(cut)).toBe(false);
    for (const whole of [
      { ...cut, wholeTitle: true },
      { ...cut, restart: "web-worker" },
      { ...cut, href: null },
    ]) {
      expect(wrapsWhole(whole)).toBe(true);
      expect(fullTitle({ ...whole, title })).toBeNull();
    }
    const [limit, network, stale] = allLines(
      needsYouGroups("demo", [
        needsItem({ kind: "usage_limit", agents: ["web-lead"], title }),
        needsItem({
          kind: "worker_model_unreachable",
          agent: null,
          agents: ["web-lead"],
          title,
        }),
        needsItem({
          kind: "stale_claim",
          agent: "web-worker",
          task: "T-3",
          action: "message_worker",
          reason: title,
        }),
      ]),
    );
    for (const line of [limit, network, stale]) {
      expect(
        line === undefined ? null : fullTitle(line),
        line?.kind,
      ).toBeNull();
    }
  });
});
