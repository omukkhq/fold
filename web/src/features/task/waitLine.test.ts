import { describe, expect, it } from "vitest";
import type { components } from "@/api/schema";
import { atName } from "@/people/names";
import { waitLine, type WaitLine } from "./waitLine";

type TaskWaitsFor = components["schemas"]["TaskWaitsFor"];

const NOW = 1_760_000_000_000;

function wait(over: Partial<TaskWaitsFor> = {}): TaskWaitsFor {
  return {
    kind: "dependency",
    item: "T-12",
    since: NOW - 5 * 60_000,
    next: "web-lead",
    position: null,
    ...over,
  };
}

function line(over: Partial<TaskWaitsFor> = {}): WaitLine {
  const found = waitLine("demo", { waits_for: wait(over) }, NOW);
  if (found === null) {
    throw new Error("no line");
  }
  return found;
}

function text(over: Partial<TaskWaitsFor> = {}): string {
  return line(over)
    .parts.map((part) => {
      if (typeof part === "string") return part;
      return "id" in part ? part.id : atName(part.actor);
    })
    .join("");
}

describe("the wait line", () => {
  it.each([
    ["hold", "T-12", "Waits for the hold on T-12"],
    ["dependency", "T-12", "Waits for task T-12"],
    [
      "permission_question",
      "pq-2",
      "Waits for an answer to permission question pq-2",
    ],
    ["ask", "m-210", "Waits for an answer to m-210"],
    ["worker_parked", "web-worker-3", "Waits for parked worker @web-worker-3"],
    ["human_mark", "P-3", "Waits for the human approval of P-3"],
    ["main_approval", "P-3", "Waits for the main agent's approval of P-3"],
    ["review_turn", "P-3", "Waits for the review of P-3"],
    ["integration", "P-3", "Waits for the integration of P-3"],
    ["flow_test", "T-12", "Waits for the flow test of T-12"],
  ] as const)("words a %s", (kind, item, lead) => {
    expect(text({ kind, item })).toBe(
      `${lead} since 5 min ago; next: @web-lead`,
    );
  });

  it("gives the place of an integration in the integration queue", () => {
    expect(
      text({ kind: "integration", item: "P-3", position: 2, next: "fold" }),
    ).toBe(
      "Waits for the integration of P-3, place 2, since 5 min ago; next: fold",
    );
  });

  it("gives the place of the task's worker start in the start queue", () => {
    expect(
      text({ kind: "queue_position", item: "T-12", position: 1, next: "fold" }),
    ).toBe(
      "Waits for a worker start for T-12, place 1, since 5 min ago; next: fold",
    );
  });

  it("words a resume fold owes, which has no place", () => {
    expect(text({ kind: "queue_position", item: "T-12", next: "fold" })).toBe(
      "Waits for the resume of the worker of T-12 since 5 min ago; next: fold",
    );
  });

  it("links an id to its page and names a worker as text", () => {
    expect(line({ kind: "ask", item: "m-210" }).parts[1]).toEqual({
      id: "m-210",
      href: "/p/demo/messages?thread=m-210",
    });
    expect(
      line({ kind: "permission_question", item: "pq-2" }).parts[1],
    ).toEqual({ id: "pq-2", href: "/p/demo/agents?question=pq-2" });
    expect(line({ kind: "worker_parked", item: "ui-1" }).parts[1]).toEqual({
      actor: "ui-1",
    });
  });

  it("names a parked worker whose name reads as an id", () => {
    expect(line({ kind: "worker_parked", item: "r2" }).parts[1]).toEqual({
      actor: "r2",
    });
  });

  it("keeps an item of an unknown id kind as plain text", () => {
    expect(line({ kind: "ask", item: "x-9" }).parts[1]).toBe("x-9");
  });

  it.each([
    ["web-lead", "next: @web-lead", false],
    ["human:ana", "next: @ana", true],
    ["humans", "next: humans", true],
    ["fold", "next: fold", false],
  ])("names %s as the next actor", (next, ending, gold) => {
    expect(text({ next }).endsWith(ending)).toBe(true);
    expect(line({ next }).gold).toBe(gold);
  });

  it("is absent while the task waits for nothing", () => {
    expect(waitLine("demo", { waits_for: null }, NOW)).toBeNull();
  });
});
