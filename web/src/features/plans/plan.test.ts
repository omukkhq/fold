import { describe, expect, it } from "vitest";
import type { TaskSummary } from "@/api/tasks";
import { formatDateTime } from "@/format/time";
import { segmentsText } from "@/people/segments";
import { taskPlan } from "@/test/payloads";
import {
  planTaskRows,
  planText,
  planView,
  publishedLine,
  taskPlanView,
  type Read,
} from "./plan";

function summary(task: string, over: Partial<TaskSummary> = {}): TaskSummary {
  return {
    task,
    title: `Title of ${task}`,
    status: "todo",
    blocked: false,
    labels: [],
    areas_conflict: false,
    ...over,
  };
}

const plan = taskPlan("billing-v2", {
  tasks: [
    { id: "T-9", key: "web" },
    { id: "T-3", key: "api" },
  ],
});
const listed = [summary("T-3", { status: "done" }), summary("T-9")];

function read<T>(over: Partial<Read<T>> = {}): Read<T> {
  return { data: undefined, error: null, isFetching: false, ...over };
}
const boom = new Error("boom");

describe("publishedLine", () => {
  it("gives the publish date and time and mentions the author", () => {
    const line = publishedLine(plan);
    expect(segmentsText(line)).toBe(
      `Published ${formatDateTime(plan.published_at)} by @main`,
    );
    expect(line).toContainEqual({ actor: "main" });
  });

  it("names a human author without the prefix", () => {
    expect(
      segmentsText(publishedLine({ ...plan, author: "human:ana" })),
    ).toMatch(/by @ana$/);
  });
});

describe("planText", () => {
  it("trims the text and keeps its inner line breaks", () => {
    expect(planText("  Yes.\nGo. \n")).toBe("Yes.\nGo.");
  });

  it("answers null for an empty or blank text", () => {
    expect(planText("")).toBeNull();
    expect(planText(" \n ")).toBeNull();
  });
});

describe("taskPlanView", () => {
  it("shows nothing while the read runs and for a task without a plan", () => {
    expect(taskPlanView(undefined, null)).toEqual({ kind: "none" });
    expect(taskPlanView(null, null)).toEqual({ kind: "none" });
    expect(taskPlanView(null, boom)).toEqual({ kind: "none" });
  });

  it("shows the plan, also over a failed read again", () => {
    expect(taskPlanView(plan, boom)).toEqual({ kind: "plan", plan });
  });

  it("says that a first read failed", () => {
    expect(taskPlanView(undefined, boom)).toEqual({ kind: "failed" });
  });
});

describe("planTaskRows", () => {
  it("keeps the plan's order and takes each title and status from the task list", () => {
    expect(planTaskRows(plan, listed, false)).toEqual([
      {
        task: "T-9",
        title: "Title of T-9",
        status: expect.objectContaining({ text: "To do" }) as object,
      },
      {
        task: "T-3",
        title: "Title of T-3",
        status: expect.objectContaining({ text: "Done" }) as object,
      },
    ]);
  });

  it("marks a task the list lacks as archived under its plan key", () => {
    expect(planTaskRows(plan, [], false)[0]).toEqual({
      task: "T-9",
      title: "web",
      status: "archived",
    });
  });

  it("claims no status for a missing task while the list is being read", () => {
    expect(planTaskRows(plan, [], true)[0]?.status).toBeNull();
  });
});

describe("planView", () => {
  const plans = read({ data: [taskPlan("other"), plan] });
  const tasks = read({ data: listed });

  it("loads the named plan with its rows", () => {
    expect(planView(plans, tasks, "billing-v2")).toEqual({
      kind: "loaded",
      plan,
      rows: planTaskRows(plan, listed, false),
      failure: null,
    });
  });

  it("loads a plan whose tasks are all deleted with no rows", () => {
    const empty = taskPlan("empty");
    expect(planView(read({ data: [empty] }), tasks, "empty")).toMatchObject({
      kind: "loaded",
      rows: [],
    });
  });

  it("waits for both reads", () => {
    expect(planView(read(), tasks, "billing-v2")).toEqual({ kind: "loading" });
    expect(planView(plans, read(), "billing-v2")).toEqual({ kind: "loading" });
  });

  it("fails when either first read fails", () => {
    const failed = { kind: "failed", failure: boom };
    expect(planView(read({ error: boom }), tasks, "billing-v2")).toEqual(
      failed,
    );
    expect(planView(plans, read({ error: boom }), "billing-v2")).toEqual(
      failed,
    );
  });

  it("keeps the plan on screen over a failed read again", () => {
    expect(
      planView(plans, read({ data: listed, error: boom }), "billing-v2"),
    ).toMatchObject({ kind: "loaded", failure: boom });
  });

  it("says a name is missing only once no newer list is on its way", () => {
    expect(planView(plans, tasks, "nope")).toEqual({ kind: "missing" });
    expect(planView({ ...plans, isFetching: true }, tasks, "nope")).toEqual({
      kind: "loading",
    });
    expect(planView({ ...plans, error: boom }, tasks, "nope")).toEqual({
      kind: "failed",
      failure: boom,
    });
  });
});
