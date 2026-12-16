import { QueryClient } from "@tanstack/react-query";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { daemon, noContent, ok, refuse } from "@/test/daemon";
import { taskView } from "@/test/payloads";
import { apiErrorCode } from "./errors";
import { keys } from "./keys";
import type { components } from "./schema";
import {
  addChecklistItem,
  addDependency,
  archiveTask,
  attachLabel,
  takeOffHold,
  clearHumanReview,
  completeTask,
  sendBackTask,
  backToTodo,
  reopenTask,
  recordFlowTest,
  startFlowTest,
  putOnHold,
  setHumanReview,
  createLabel,
  createLabelOn,
  createTask,
  feedbackTo,
  getTask,
  getTaskReaders,
  listTasks,
  taskListQuery,
  getTaskMessages,
  labelsQuery,
  listLabels,
  moveChecklistItem,
  removeChecklistItem,
  removeDependency,
  removeLabel,
  renameChecklistItem,
  sendFeedback,
  setDescription,
  setLabels,
  setModel,
  setTitle,
  taskMessagesQuery,
  taskQuery,
  taskReadersQuery,
  tickChecklistItem,
} from "./tasks";

vi.mock("@/api/client", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/api/client")>();
  const { daemon: fake } = await import("@/test/daemon");
  return { ...real, api: fake.api };
});

type MessageView = components["schemas"]["MessageView"];

const P = "/api/v1/projects/demo";
const ui = { name: "ui", color: "sage" };
const data = { name: "data", color: "gold" };

beforeEach(() => {
  daemon.reset();
});

const bodyOf = (route: string) => daemon.made(route)[0]?.body;

describe("reads", () => {
  it("reads one task", async () => {
    daemon.on(`GET ${P}/tasks/T-2`, ok(taskView("T-2")));
    expect((await getTask("demo", "T-2")).task).toBe("T-2");
  });

  it("throws task_not_found for a task the project does not have", async () => {
    daemon.on(`GET ${P}/tasks/T-9`, refuse(404, "task_not_found"));
    await expect(getTask("demo", "T-9")).rejects.toSatisfy(
      (e: unknown) => apiErrorCode(e) === "task_not_found",
    );
  });

  it("lists the labels of the project", async () => {
    daemon.on(`GET ${P}/labels`, ok({ labels: [data, ui] }));
    expect(await listLabels("demo")).toEqual([data, ui]);
  });

  it("reads the readers of the task's feedback", async () => {
    const readers = {
      readers: [{ name: "web-lead", role: "area_lead" }],
    };
    daemon.on(`GET ${P}/tasks/T-2/readers`, ok(readers));
    expect(await getTaskReaders("demo", "T-2")).toEqual(readers);
    daemon.on(`GET ${P}/tasks/T-9/readers`, refuse(404, "task_not_found"));
    await expect(getTaskReaders("demo", "T-9")).rejects.toSatisfy(
      (e: unknown) => apiErrorCode(e) === "task_not_found",
    );
  });

  it("keeps the queries under their keys", async () => {
    expect(taskQuery("demo", "T-2").queryKey).toEqual(keys.task("demo", "T-2"));
    expect(taskQuery("demo", "T-2").staleTime).toBe(Infinity);
    expect(taskReadersQuery("demo", "T-2").queryKey).toEqual(
      keys.taskReaders("demo", "T-2"),
    );
    expect(taskReadersQuery("demo", "T-2").staleTime).toBe(Infinity);
    daemon.on(`GET ${P}/labels`, ok({ labels: [ui] }));
    const client = new QueryClient();
    expect(await client.query(labelsQuery("demo"))).toEqual([ui]);
    expect(client.getQueryData(keys.labels("demo"))).toEqual([ui]);
  });
});

describe("writes to a task", () => {
  it("creates a task and answers its id", async () => {
    daemon.on(`POST ${P}/tasks`, ok(taskView("T-17"), 201));
    expect(await createTask("demo", { title: "Reset", description: "d" })).toBe(
      "T-17",
    );
    expect(bodyOf(`POST ${P}/tasks`)).toEqual({
      title: "Reset",
      description: "d",
    });
  });

  it("sends the kind only when it is not the default", async () => {
    daemon.on(`POST ${P}/tasks`, ok(taskView("T-18"), 201));
    expect(
      await createTask("demo", {
        title: "Draw it",
        description: "",
        kind: "no_proposal",
      }),
    ).toBe("T-18");
    await createTask("demo", {
      title: "Build it",
      description: "",
      kind: "proposal",
    });
    await createTask("demo", {
      title: "Verify it",
      description: "",
      kind: "human",
    });
    expect(daemon.made(`POST ${P}/tasks`).map((c) => c.body)).toEqual([
      { title: "Draw it", description: "", kind: "no_proposal" },
      { title: "Build it", description: "" },
      { title: "Verify it", description: "", kind: "human" },
    ]);
  });

  it("sends the model of a new task", async () => {
    daemon.on(`POST ${P}/tasks`, ok(taskView("T-20"), 201));
    await createTask("demo", {
      title: "Fix it",
      description: "",
      model: "opus",
    });
    expect(bodyOf(`POST ${P}/tasks`)).toEqual({
      title: "Fix it",
      description: "",
      model: "opus",
    });
  });

  it("sets or clears the model with one key", async () => {
    daemon.on(`PATCH ${P}/tasks/T-2`, ok(taskView("T-2")));
    await setModel("demo", "T-2", { model: "opus" });
    await setModel("demo", "T-2", { clear_model: true });
    expect(daemon.made(`PATCH ${P}/tasks/T-2`).map((c) => c.body)).toEqual([
      { model: "opus" },
      { clear_model: true },
    ]);
  });

  it("sends the labels only when the task gets some", async () => {
    daemon.on(`POST ${P}/tasks`, ok(taskView("T-19"), 201));
    await createTask("demo", {
      title: "Fix it",
      description: "",
      labels: ["frontend", "bug"],
    });
    await createTask("demo", { title: "Plan it", description: "", labels: [] });
    expect(daemon.made(`POST ${P}/tasks`).map((c) => c.body)).toEqual([
      { title: "Fix it", description: "", labels: ["frontend", "bug"] },
      { title: "Plan it", description: "" },
    ]);
  });

  it("puts a task on hold and takes it off", async () => {
    daemon.on(`PUT ${P}/tasks/T-6/hold`, ok(taskView("T-6")));
    daemon.on(`DELETE ${P}/tasks/T-6/hold`, ok(taskView("T-6")));
    await putOnHold("demo", "T-6", "Wait for the logo");
    await takeOffHold("demo", "T-6");
    expect(bodyOf(`PUT ${P}/tasks/T-6/hold`)).toEqual({
      reason: "Wait for the logo",
    });
    expect(daemon.made(`DELETE ${P}/tasks/T-6/hold`)).toHaveLength(1);
    daemon.on(`PUT ${P}/tasks/T-7/hold`, refuse(400, "invalid_hold_reason"));
    await expect(putOnHold("demo", "T-7", " ")).rejects.toSatisfy(
      (e: unknown) => apiErrorCode(e) === "invalid_hold_reason",
    );
  });

  it("completes a reported task and sends one back with a note", async () => {
    daemon.on(`POST ${P}/tasks/T-4/complete`, ok(taskView("T-4")));
    daemon.on(`POST ${P}/tasks/T-4/send-back`, ok(taskView("T-4")));
    await completeTask("demo", "T-4");
    await sendBackTask("demo", "T-4", "Use the tokens.");
    expect(daemon.made(`POST ${P}/tasks/T-4/complete`)).toHaveLength(1);
    expect(bodyOf(`POST ${P}/tasks/T-4/send-back`)).toEqual({
      note: "Use the tokens.",
    });
    daemon.on(`POST ${P}/tasks/T-5/complete`, refuse(409, "task_not_reported"));
    await expect(completeTask("demo", "T-5")).rejects.toSatisfy(
      (e: unknown) => apiErrorCode(e) === "task_not_reported",
    );
  });

  it("sends claimed work back to To-do and reopens a Done human task with no body", async () => {
    daemon.on(`POST ${P}/tasks/T-4/back-to-todo`, ok(taskView("T-4")));
    daemon.on(`POST ${P}/tasks/T-5/reopen`, ok(taskView("T-5")));
    await backToTodo("demo", "T-4");
    await reopenTask("demo", "T-5");
    expect(bodyOf(`POST ${P}/tasks/T-4/back-to-todo`)).toBeUndefined();
    expect(daemon.made(`POST ${P}/tasks/T-5/reopen`)).toHaveLength(1);
    daemon.on(`POST ${P}/tasks/T-6/back-to-todo`, refuse(404, "not_claimed"));
    daemon.on(`POST ${P}/tasks/T-6/reopen`, refuse(409, "task_not_done"));
    await expect(backToTodo("demo", "T-6")).rejects.toSatisfy(
      (e: unknown) => apiErrorCode(e) === "not_claimed",
    );
    await expect(reopenTask("demo", "T-6")).rejects.toSatisfy(
      (e: unknown) => apiErrorCode(e) === "task_not_done",
    );
  });

  it("starts for the displayed person and records the result against the returned origin", async () => {
    const target = { origin: "test-abc", revision: "r120" };
    const start = `POST ${P}/tasks/T-4/flow-test-starts`;
    daemon.on(start, ok(target, 201));
    const test = await startFlowTest("demo", "T-4", "tanim");
    expect(test).toEqual(target);
    expect(bodyOf(start)).toEqual({ expected_human: "tanim" });
    daemon.on(
      `POST ${P}/tasks/T-4/flow-tests`,
      ok(taskView("T-4", { feature: true })),
    );
    const view = await recordFlowTest("demo", "T-4", {
      origin: test.origin,
      passed: true,
      evidence: "All steps worked.",
    });
    expect(view.feature).toBe(true);
    expect(bodyOf(`POST ${P}/tasks/T-4/flow-tests`)).toEqual({
      origin: target.origin,
      passed: true,
      evidence: "All steps worked.",
    });
    daemon.on(
      `POST ${P}/tasks/T-5/flow-tests`,
      refuse(409, "feature_children_not_done"),
    );
    await expect(
      recordFlowTest("demo", "T-5", {
        origin: "test-def",
        passed: false,
        evidence: "x",
      }),
    ).rejects.toSatisfy(
      (e: unknown) => apiErrorCode(e) === "feature_children_not_done",
    );
  });

  it("reopens a Done code task with the reason and the corrected description as the body", async () => {
    daemon.on(`POST ${P}/tasks/T-7/reopen`, ok(taskView("T-7")));
    const body = {
      defect: "d",
      how_found: "h",
      evidence: "e",
      description: "text",
    };
    await reopenTask("demo", "T-7", body);
    expect(bodyOf(`POST ${P}/tasks/T-7/reopen`)).toEqual(body);
  });

  it("changes the title and the description with one patch each", async () => {
    daemon.on(`PATCH ${P}/tasks/T-2`, ok(taskView("T-2")));
    await setTitle("demo", "T-2", "New");
    await setDescription("demo", "T-2", "Text");
    expect(daemon.made(`PATCH ${P}/tasks/T-2`).map((c) => c.body)).toEqual([
      { title: "New" },
      { description: "Text" },
    ]);
  });

  it("replaces the whole label set with one patch", async () => {
    daemon.on(`PATCH ${P}/tasks/T-2`, ok(taskView("T-2")));
    await setLabels("demo", "T-2", ["bug", "frontend"]);
    expect(bodyOf(`PATCH ${P}/tasks/T-2`)).toEqual({
      labels: ["bug", "frontend"],
    });
  });

  it("refuses a write to a closed task with the daemon's code", async () => {
    daemon.on(
      `PATCH ${P}/tasks/T-2`,
      refuse(409, "task_closed", { reason: "archived" }),
    );
    await expect(setTitle("demo", "T-2", "x")).rejects.toSatisfy(
      (e: unknown) => apiErrorCode(e) === "task_closed",
    );
  });

  it("archives a task and shows the open proposal refusal by its reason", async () => {
    daemon.on(`POST ${P}/tasks/T-2/archive`, noContent());
    await archiveTask("demo", "T-2");
    daemon.on(
      `POST ${P}/tasks/T-3/archive`,
      refuse(400, "invalid_request", { reason: "proposal_open" }),
    );
    await expect(archiveTask("demo", "T-3")).rejects.toMatchObject({
      code: "invalid_request",
      details: { reason: "proposal_open" },
    });
  });
});

describe("labels", () => {
  it("creates a label", async () => {
    daemon.on(`POST ${P}/labels`, ok(ui, 201));
    expect(await createLabel("demo", ui)).toEqual(ui);
  });

  it("attaches one label with its own route, never sending the label set", async () => {
    daemon.on(`PUT ${P}/tasks/T-2/labels/:name`, ok(taskView("T-2")));
    await attachLabel("demo", "T-2", "data");
    expect(daemon.made(`PUT ${P}/tasks/T-2/labels/data`)).toHaveLength(1);
    expect(daemon.made(`PATCH ${P}/tasks/T-2`)).toHaveLength(0);
    expect(daemon.made(`GET ${P}/tasks/T-2`)).toHaveLength(0);
  });

  it("removes one label with its own route", async () => {
    daemon.on(`DELETE ${P}/tasks/T-2/labels/:name`, ok(taskView("T-2")));
    await removeLabel("demo", "T-2", "ui");
    expect(daemon.made(`DELETE ${P}/tasks/T-2/labels/ui`)).toHaveLength(1);
  });

  it("sends concurrent label changes as separate single-label writes", async () => {
    daemon.on(`PUT ${P}/tasks/T-2/labels/:name`, ok(taskView("T-2")));
    daemon.on(`DELETE ${P}/tasks/T-2/labels/:name`, ok(taskView("T-2")));
    await Promise.all([
      attachLabel("demo", "T-2", "data"),
      removeLabel("demo", "T-2", "ui"),
    ]);
    expect(daemon.made(`PUT ${P}/tasks/T-2/labels/data`)).toHaveLength(1);
    expect(daemon.made(`DELETE ${P}/tasks/T-2/labels/ui`)).toHaveLength(1);
  });

  it("creates a label and puts it on the task, or leaves the task alone when creation is refused", async () => {
    daemon.on(`POST ${P}/labels`, ok(ui, 201));
    daemon.on(`PUT ${P}/tasks/T-2/labels/:name`, ok(taskView("T-2")));
    await createLabelOn("demo", "T-2", ui);
    expect(daemon.made(`PUT ${P}/tasks/T-2/labels/ui`)).toHaveLength(1);
    daemon.reset();
    daemon.on(`POST ${P}/labels`, refuse(409, "label_exists"));
    await expect(createLabelOn("demo", "T-2", ui)).rejects.toSatisfy(
      (e: unknown) => apiErrorCode(e) === "label_exists",
    );
    expect(daemon.made(`PUT ${P}/tasks/T-2/labels/ui`)).toHaveLength(0);
  });
});

describe("checklist items", () => {
  it("adds a plain step or a linked task to a named checklist", async () => {
    daemon.on(`POST ${P}/tasks/T-2/checklist-items`, ok({}, 201));
    await addChecklistItem("demo", "T-2", "Subtasks", {
      kind: "step",
      text: "Copy",
    });
    await addChecklistItem("demo", "T-2", "Subtasks", {
      kind: "linked",
      task: "T-5",
    });
    expect(
      daemon.made(`POST ${P}/tasks/T-2/checklist-items`).map((c) => c.body),
    ).toEqual([
      { checklist: "Subtasks", text: "Copy" },
      { checklist: "Subtasks", linked_task: "T-5" },
    ]);
  });

  it("renames, ticks and moves through the item route, and removes it", async () => {
    daemon.on(`PATCH ${P}/checklist-items/ci-4`, ok({}));
    daemon.on(`DELETE ${P}/checklist-items/ci-4`, noContent());
    await renameChecklistItem("demo", "ci-4", "Text");
    await tickChecklistItem("demo", "ci-4", true);
    await moveChecklistItem("demo", "ci-4", 0);
    await removeChecklistItem("demo", "ci-4");
    expect(
      daemon.made(`PATCH ${P}/checklist-items/ci-4`).map((c) => c.body),
    ).toEqual([{ text: "Text" }, { done: true }, { position: 0 }]);
    expect(daemon.made(`DELETE ${P}/checklist-items/ci-4`)).toHaveLength(1);
  });

  it("refuses a hand tick of a linked item with its reason", async () => {
    daemon.on(
      `PATCH ${P}/checklist-items/ci-5`,
      refuse(400, "invalid_request", { reason: "linked_item" }),
    );
    await expect(tickChecklistItem("demo", "ci-5", true)).rejects.toMatchObject(
      {
        details: { reason: "linked_item" },
      },
    );
  });
});

describe("dependencies", () => {
  it("adds and removes an edge", async () => {
    daemon.on(`POST ${P}/tasks/T-2/dependencies`, noContent());
    daemon.on(`DELETE ${P}/tasks/T-2/dependencies/T-1`, noContent());
    await addDependency("demo", "T-2", "T-1");
    await removeDependency("demo", "T-2", "T-1");
    expect(bodyOf(`POST ${P}/tasks/T-2/dependencies`)).toEqual({
      needs: "T-1",
    });
    expect(daemon.made(`DELETE ${P}/tasks/T-2/dependencies/T-1`)).toHaveLength(
      1,
    );
  });

  it("carries the cycle of a refused edge", async () => {
    daemon.on(
      `POST ${P}/tasks/T-1/dependencies`,
      refuse(409, "dependency_cycle", { path: ["T-1", "T-2", "T-1"] }),
    );
    await expect(addDependency("demo", "T-1", "T-2")).rejects.toMatchObject({
      code: "dependency_cycle",
      details: { path: ["T-1", "T-2", "T-1"] },
    });
  });
});

describe("feedback", () => {
  it("maps each recipient to the daemon's grammar", () => {
    expect(feedbackTo({ kind: "holder" })).toBeUndefined();
    expect(feedbackTo({ kind: "agent", name: "frontend/ui" })).toEqual([
      "frontend/ui",
    ]);
  });

  it("posts the task, the body and the recipients", async () => {
    daemon.on(`POST ${P}/feedback`, ok({}, 201));
    await sendFeedback("demo", "T-2", {
      body: "Hi",
      to: { kind: "agent", name: "web-lead" },
    });
    await sendFeedback("demo", "T-2", { body: "Hi", to: { kind: "holder" } });
    expect(daemon.made(`POST ${P}/feedback`).map((c) => c.body)).toEqual([
      { task: "T-2", body: "Hi", to: ["web-lead"] },
      { task: "T-2", body: "Hi" },
    ]);
  });
});

describe("the human-review writes", () => {
  const route = `${P}/tasks/T-2/human-review`;

  it("puts the reviewer and the reason and answers with the mark", async () => {
    const mark = { reviewer: "tanim", reason: "auth", set_by: "human:ana" };
    daemon.on(`PUT ${route}`, ok(mark));
    await expect(
      setHumanReview("demo", "T-2", { reviewer: "tanim", reason: "auth" }),
    ).resolves.toEqual(mark);
    expect(bodyOf(`PUT ${route}`)).toEqual({
      reviewer: "tanim",
      reason: "auth",
    });
  });

  it("deletes the mark and answers with the task", async () => {
    daemon.on(`DELETE ${route}`, ok(taskView("T-2")));
    expect((await clearHumanReview("demo", "T-2")).task).toBe("T-2");
    expect(daemon.made(`DELETE ${route}`)).toHaveLength(1);
  });

  it("carries the refusal code", async () => {
    daemon.on(
      `PUT ${route}`,
      refuse(404, "unknown_human", { reviewer: "nobody" }),
    );
    await expect(
      setHumanReview("demo", "T-2", { reviewer: "nobody", reason: "auth" }),
    ).rejects.toSatisfy((e: unknown) => apiErrorCode(e) === "unknown_human");
  });
});

describe("the task's messages", () => {
  const message = (
    n: number,
    over: Partial<MessageView> = {},
  ): MessageView => ({
    id: `m-${String(n)}`,
    thread: "m-1",
    sender: "frontend/ui",
    recipients: [],
    body: "b",
    proposal: null,
    request: null,
    reply_to: null,
    task: "T-2",
    sent_at: 1_000,
    choices: [],
    header: null,
    asks_human: false,
    lines: null,
    questions: [],
    answers: [],
    answers_ask: null,
    ask: null,
    worker_question: false,
    ...over,
  });
  const thread = (messages: MessageView[]) => ({
    id: messages[0]?.thread ?? "m-1",
    awaiting_human: false,
    last_at: 0,
    messages,
    participants: [],
    proposal: null,
    task: "T-2",
  });

  it("reads the human's threads of the task, each with every message", async () => {
    const agentReply = message(2, { task: null, sender: "backend" });
    daemon.on(
      `GET ${P}/messages`,
      ok({
        items: [
          thread([message(10, { thread: "m-10" })]),
          thread([message(1), agentReply]),
        ],
        next: null,
      }),
    );
    const query = taskMessagesQuery("demo", "T-2");
    expect(query.queryKey).toEqual(["demo", "messages", "task", "T-2"]);
    expect(query.staleTime).toBe(Infinity);
    const read = await getTaskMessages("demo", "T-2");
    expect(read.items.map((t) => t.id)).toEqual(["m-10", "m-1"]);
    expect(read.items[1]?.messages).toEqual([message(1), agentReply]);
    expect(read.more).toBe(false);
    expect(daemon.calls[0]?.path).toBe(
      `${P}/messages?task=T-2&mine=true&limit=200`,
    );
  });

  it("throws the refusal code", async () => {
    daemon.on(`GET ${P}/messages`, refuse(404, "project_not_found"));
    await expect(getTaskMessages("demo", "T-2")).rejects.toSatisfy(
      (e: unknown) => apiErrorCode(e) === "project_not_found",
    );
  });
});

describe("the task list", () => {
  it("answers every task of the route under its own key", async () => {
    const summary = {
      task: "T-1",
      title: "Session cookie",
      status: "todo",
      blocked: false,
      labels: [],
      areas_conflict: false,
    };
    daemon.on(`GET ${P}/tasks`, ok({ tasks: [summary] }));
    expect(await listTasks("demo")).toEqual([summary]);
    expect(taskListQuery("demo").queryKey).toEqual(keys.taskList("demo"));
    expect(await new QueryClient().query(taskListQuery("demo"))).toEqual([
      summary,
    ]);
  });

  it("passes the daemon's refusal on", async () => {
    daemon.on(`GET ${P}/tasks`, refuse(404, "project_not_found"));
    await expect(listTasks("demo")).rejects.toSatisfy(
      (error) => apiErrorCode(error) === "project_not_found",
    );
  });
});
