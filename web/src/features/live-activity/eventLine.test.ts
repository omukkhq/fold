import { describe, expect, it } from "vitest";
import type { DurableEvent } from "../../api/events";
import schema from "../../api/schema.d.ts?raw";
import { Bell, BellOff, Check, MessageSquare, X } from "lucide-react";
import { codeParts } from "../../format/codeText";
import { EVENT_TYPES, eventLine } from "./eventLine";

function event(
  type: string,
  over: Partial<Omit<DurableEvent, "type">> = {},
): Omit<DurableEvent, "type"> & { type: string } {
  return {
    seq: 1,
    type,
    actor: "frontend/ui",
    task: "T-12",
    proposal: "P-4",
    workspace: "ws-9",
    revision: "r17",
    data: {},
    created_at: 0,
    ...over,
  };
}

/** The `DurableEventType` union as the generated schema declares it. */
function declaredTypes(): string[] {
  const union = /DurableEventType: ([^;]+);/.exec(schema)?.[1] ?? "";
  return [...union.matchAll(/"([^"]+)"/g)].map((m) => m[1] ?? "");
}

describe("eventLine", () => {
  it("has a line for exactly the stored event types of the generated schema", () => {
    const declared = declaredTypes();
    expect(declared.length).toBeGreaterThan(40);
    expect([...EVENT_TYPES].sort()).toEqual([...declared].sort());
  });

  it.each(EVENT_TYPES)("writes a line for %s with every id present", (type) => {
    const line = eventLine(event(type));
    expect(line.text.length).toBeGreaterThan(0);
    expect(line.icon).toBeTruthy();
  });

  it.each(EVENT_TYPES)(
    "writes a line for %s with no ids and no data",
    (type) => {
      const line = eventLine(
        event(type, {
          task: null,
          proposal: null,
          workspace: null,
          revision: null,
        }),
      );
      expect(line.text).not.toMatch(/null|undefined/);
    },
  );

  it("names the unknown type in a generic line", () => {
    const line = eventLine(event("billing.invoiced"));
    expect(line.text).toBe("event billing.invoiced");
    expect(line.emphasis).toBe(false);
  });

  it("does not take an inherited property for a type", () => {
    expect(eventLine(event("constructor")).text).toBe("event constructor");
  });

  it("distinguishes returned goals and terminal consent from typed approvals", () => {
    expect(
      eventLine(
        event("goal.decided", {
          data: { action: "return", goal: "G-2", version: 3 },
        }),
      ),
    ).toMatchObject({ text: "returned G-2 v3 for changes", emphasis: false });
    const line = (action: string) =>
      eventLine(
        event("plan.decided", {
          data: { action, plan: "sync", version: 2 },
        }),
      );
    expect(line("approve_and_publish")).toMatchObject({
      text: "approved and published sync v2",
      emphasis: true,
    });
    expect(line("terminal_consent")).toMatchObject({
      text: "published sync v2 with terminal consent",
      emphasis: false,
    });
    expect(line("delegated")).toMatchObject({
      text: "published sync v2 under the goal's delegation",
      emphasis: false,
    });
    expect(line("unknown").text).toBe("reviewed sync v2");
  });

  it("names the goal version whose delegation a person granted or withdrew", () => {
    const line = (type: string) =>
      eventLine(event(type, { data: { goal: "G-7", version: 1 } })).text;
    expect(line("goal.delegation_granted")).toBe(
      "granted the delegation of G-7 v1",
    );
    expect(line("goal.delegation_revoked")).toBe(
      "withdrew the delegation of G-7 v1",
    );
  });

  it("names the goal a person paused, resumed or cancelled", () => {
    const line = (type: string) =>
      eventLine(event(type, { data: { goal: "G-7", version: 2 } })).text;
    expect(line("goal.paused")).toBe("paused G-7 v2");
    expect(line("goal.resumed")).toBe("resumed G-7 v2");
    expect(line("goal.cancelled")).toBe("cancelled G-7 v2");
  });

  it("names the task a person moved and the milestone it moved to", () => {
    const moved = eventLine(
      event("milestone.task_transferred", {
        task: "T-4",
        data: { from: "MS-1", milestone: "MS-3", goal: "G-2", version: 1 },
      }),
    );
    expect(moved.text).toBe("moved T-4 to MS-3");
  });

  it("reads review verdicts with the version they reviewed", () => {
    const line = (verdict: unknown) =>
      eventLine(event("review.submitted", { data: { verdict, version: 2 } }));
    expect(line("approve")).toMatchObject({
      text: "approved P-4 v2",
      icon: Check,
      emphasis: true,
    });
    expect(line("request_changes")).toMatchObject({
      text: "requested changes on P-4 v2",
      icon: X,
      emphasis: false,
    });
    expect(line("reject")).toMatchObject({
      text: "rejected P-4 v2",
      icon: X,
      emphasis: false,
    });
    expect(line("comment")).toMatchObject({
      text: "commented on P-4 v2",
      icon: MessageSquare,
      emphasis: false,
    });
    expect(
      eventLine(event("review.submitted", { data: { verdict: 7 } })).text,
    ).toBe("commented on P-4");
  });

  it("names the agent and the worker of a refused session", () => {
    const line = (data: DurableEvent["data"]) =>
      eventLine(event("session.bind_refused", { data })).text;
    expect(line({ agent: "main", worker: "web-worker", pid: 4242 })).toBe(
      "refused a session as main from a process of web-worker",
    );
    expect(line({ agent: "main", worker: null })).toBe(
      "refused a session as main from a worker's process",
    );
    expect(line({})).toBe("refused a session from a worker's process");
  });

  it("reads the data a kind carries and falls back without it", () => {
    const line = (type: string, data: DurableEvent["data"] = {}) =>
      eventLine(event(type, { data })).text;
    expect(
      line("task.status_changed", { from: "todo", to: "in_progress" }),
    ).toBe("T-12 moved to In progress");
    expect(
      line("task.status_changed", { from: "review", to: "in_progress" }),
    ).toBe("T-12 back to In progress");
    expect(line("task.status_changed", { to: "done" })).toBe(
      "T-12 moved to Done",
    );
    expect(line("task.status_changed", { to: "shelved" })).toBe(
      "T-12 changed status",
    );
    expect(line("task.status_changed")).toBe("T-12 changed status");
    expect(line("task.blocked_changed", { blocked: true })).toBe(
      "T-12 is blocked",
    );
    expect(line("task.blocked_changed", { blocked: false })).toBe(
      "T-12 is unblocked",
    );
    expect(line("dependency.added", { needs: "T-3" })).toBe("T-12 needs T-3");
    expect(line("dependency.added")).toBe("added a dependency on T-12");
    expect(line("dependency.removed", { needs: "T-3" })).toBe(
      "T-12 no longer needs T-3",
    );
    expect(line("dependency.removed")).toBe("removed a dependency on T-12");
    expect(line("claim.acquired", { kind: "review" })).toBe(
      "claimed the review of P-4",
    );
    expect(line("claim.acquired", { kind: "implementation" })).toBe(
      "claimed T-12",
    );
    expect(line("claim.released", { kind: "review" })).toBe(
      "released the review of P-4",
    );
    expect(line("claim.released")).toBe("released T-12");
    expect(line("claim.taken_over", { kind: "review" })).toBe(
      "took over the review of P-4",
    );
    expect(line("claim.taken_over", { kind: "implementation" })).toBe(
      "took over T-12",
    );
    expect(line("claim.needs_person", { kind: "implementation" })).toBe(
      "the stale claim on T-12 waits for a person",
    );
    expect(line("claim.needs_person", { kind: "review" })).toBe(
      "the stale review claim on P-4 waits for a person",
    );
    expect(line("claim.renewed", { task: "T-12", agent: "web-worker" })).toBe(
      "web-worker renewed its stale claim on T-12",
    );
    expect(
      line("worker.parked", {
        agent: "web-worker",
        by: "web-lead",
        wait_for: "my go",
      }),
    ).toBe("parked web-worker to wait for its go");
    expect(
      line("worker.start_queued", { role: "task_worker", position: 2 }),
    ).toBe("queued the start of a task worker at place 2");
    expect(line("worker.start_queued", { name: "web-worker" })).toBe(
      "queued the start of web-worker",
    );
    expect(line("worker.start_queued")).toBe("queued the start of a worker");
    expect(
      line("worker.queued_start_dropped", {
        name: "web-worker",
        reason: "task_claimed",
      }),
    ).toBe(
      "dropped the queued start of web-worker: another worker claimed its task",
    );
    expect(
      line("worker.queued_start_dropped", {
        role: "reviewer",
        reason: "unknown",
      }),
    ).toBe("dropped the queued start of a reviewer");
    expect(line("workspace.created", { kind: "review", version: 2 })).toBe(
      "checked out P-4 v2 in ws-9",
    );
    expect(line("workspace.created", { kind: "task" })).toBe(
      "created ws-9 on T-12",
    );
    expect(
      line("checkpoint.recorded", { checkpoint: "ck-31", kind: "explicit" }),
    ).toBe("recorded ck-31 on T-12");
    expect(
      line("checkpoint.recorded", { checkpoint: "ck-31", kind: "auto" }),
    ).toBe("auto checkpoint ck-31 on T-12");
    expect(line("checkpoint.recorded")).toBe("recorded a checkpoint on T-12");
    expect(line("checkpoint.restored", { checkpoint: "ck-2" })).toBe(
      "restored ck-2 in ws-9",
    );
    expect(line("checkpoint.pruned", { checkpoint: "ck-3" })).toBe(
      "pruned ck-3 in ws-9",
    );
    expect(
      eventLine(
        event("checkpoint.pruned", {
          workspace: null,
          data: { checkpoint: "ck-3" },
        }),
      ).text,
    ).toBe("pruned ck-3");
    expect(line("checkpoint.pruned")).toBe("pruned a checkpoint in ws-9");
    expect(line("changeset.recorded", { changeset: "C-9" })).toBe(
      "recorded C-9 on T-12",
    );
    expect(line("proposal.version_added", { version: 2 })).toBe(
      "added v2 to P-4",
    );
    expect(line("proposal.version_added")).toBe("added a version to P-4");
    expect(line("proposal.human_edited", { version: 3 })).toBe(
      "edited P-4 as v3",
    );
    expect(line("proposal.human_edited")).toBe("edited P-4");
    expect(line("proposal.reviewer_fixed", { version: 3 })).toBe(
      "fixed P-4 in review as v3",
    );
    expect(line("proposal.reviewer_fixed")).toBe("fixed P-4 in review");
    expect(line("proposal.review_fix_pending", { version: 3 })).toBe(
      "holds a review fix of v3 of P-4 until the author's turn ends",
    );
    expect(
      line("proposal.review_fix_dropped", {
        version: 3,
        reason: "new_version",
      }),
    ).toBe(
      "dropped a review fix of v3 of P-4: the author sent a new version first",
    );
    expect(
      line("proposal.review_fix_dropped", {
        version: 3,
        reason: "worker_busy",
      }),
    ).toBe("dropped a review fix of v3 of P-4");
    expect(line("proposal.lane_refresh_ended", { version: 3 })).toBe(
      "ended the lane refresh hold of v3 of P-4",
    );
    expect(line("proposal.lane_refresh_ended")).toBe(
      "ended the lane refresh hold of P-4",
    );
    expect(
      line("review.scope_chosen", { scope: "full", version: 3, reason: "API" }),
    ).toBe("chose a full review of P-4 v3");
    expect(line("review.scope_chosen")).toBe("chose the review scope of P-4");
    expect(line("proposal.review_again_requested", { version: 3 })).toBe(
      "sent v3 of P-4 for review again",
    );
    expect(line("proposal.review_again_requested")).toBe(
      "sent P-4 for review again",
    );
    expect(
      line("proposal.author_changed", {
        reason: "taken_over",
        from: "frontend",
        to: "backend",
      }),
    ).toBe("took over P-4 from frontend");
    expect(line("proposal.author_changed")).toBe("took over P-4");
    expect(line("message.sent", { message: "m-31" })).toBe("sent m-31 on T-12");
    expect(line("message.acknowledged", { ids: ["m-31"] })).toBe(
      "acknowledged m-31",
    );
    expect(line("message.acknowledged", { ids: ["m-30", "m-31", 4] })).toBe(
      "acknowledged 2 messages",
    );
    expect(line("message.acknowledged")).toBe("acknowledged a message");
    const human = (data: DurableEvent["data"]) =>
      eventLine(event("message.acknowledged", { actor: "human:tanim", data }))
        .text;
    expect(human({ ids: ["m-31"] })).toBe("read m-31");
    expect(human({ ids: ["m-30", "m-31"] })).toBe("read 2 messages");
    expect(human({})).toBe("read a message");
    expect(
      line("message.ask_closed", { message: "m-31", reason: "dismissed" }),
    ).toBe("marked m-31 answered");
    expect(line("message.ask_closed", { reason: "answered_elsewhere" })).toBe(
      "recorded that an ask was answered elsewhere",
    );
    expect(line("message.ask_reopened", { message: "m-31" })).toBe(
      "reopened m-31",
    );
    expect(line("message.ask_reopened")).toBe("reopened an ask");
    expect(line("request.created", { request: "RQ-4" })).toBe("created RQ-4");
    expect(line("request.created")).toBe("created a request");
    expect(line("request.claimed", { request: "RQ-4" })).toBe("claimed RQ-4");
    expect(line("request.claimed", { request: "RQ-4", taken_over: true })).toBe(
      "took over RQ-4",
    );
    expect(line("request.released", { request: "RQ-4" })).toBe("released RQ-4");
    expect(
      line("request.draft_submitted", { request: "RQ-4", version: 2 }),
    ).toBe("drafted RQ-4 v2");
    expect(
      line("request.changes_requested", { request: "RQ-4", version: 1 }),
    ).toBe("requested changes on RQ-4 v1");
    expect(
      line("request.approved", { request: "RQ-4", tasks: ["T-12", "T-13", 5] }),
    ).toBe("approved RQ-4 as T-12, T-13");
    expect(line("request.approved")).toBe("approved a request");
    expect(line("request.closed", { request: "RQ-4" })).toBe("closed RQ-4");
    expect(line("request.escalated", { request: "RQ-4" })).toBe(
      "escalated RQ-4",
    );
    expect(
      line("review.batch_created", {
        batch: "rb-3",
        members: [{ proposal: "P-3" }, { proposal: "P-4" }],
      }),
    ).toBe("batched 2 proposals for review as rb-3");
    expect(line("review.batch_created")).toBe("started a review batch");
    expect(line("review.batch_submitted", { batch: "rb-3" })).toBe(
      "reviewed rb-3",
    );
    expect(line("review.batch_closed", { batch: "rb-3" })).toBe("closed rb-3");
    expect(
      line("review.plan_created", { plan: "rp-2", awaited: ["T-7", "T-8"] }),
    ).toBe("made rp-2, waiting for T-7, T-8");
    expect(line("review.plan_created", { plan: "rp-2" })).toBe("made rp-2");
    expect(line("review.plan_changed")).toBe("changed a review plan");
    expect(line("review.plan_joined", { plan: "rp-2" })).toBe(
      "P-4 joined rp-2",
    );
    expect(
      line("review.plan_left", { plan: "rp-2", reason: "depends_on_member" }),
    ).toBe("T-12 left rp-2: depends on member");
    expect(line("review.plan_left", { plan: "rp-2" })).toBe("T-12 left rp-2");
    expect(line("review.plan_wait_ended", { plan: "rp-2" })).toBe(
      "the wait of rp-2 ended",
    );
    expect(line("review.plan_started", { plan: "rp-2", batch: "rb-4" })).toBe(
      "started rp-2 as rb-4",
    );
    expect(line("review.plan_started", { plan: "rp-2", batch: null })).toBe(
      "started rp-2 for one reviewer",
    );
    expect(line("review.plan_ended", { plan: "rp-2" })).toBe("ended rp-2");
    expect(line("area.defined", { area: "web", label: "ui" })).toBe(
      "defined web over label ui",
    );
    expect(line("area.defined")).toBe("defined an area");
    expect(line("area.updated", { area: "design" })).toBe(
      "changed the profile of design",
    );
    expect(line("area.updated")).toBe("changed the profile of an area");
    expect(line("workers.limits_changed")).toBe("changed the worker limits");
    expect(line("workers.roles_changed")).toBe(
      "changed the runtime, model or effort for new assignments",
    );
    expect(
      line("experiment.started", {
        experiment: "X-2",
        role: "task_worker",
        variable: "cache_ttl",
      }),
    ).toBe("started X-2 on the cache ttl of task workers");
    expect(line("experiment.started", {})).toBe("started an experiment");
    expect(
      line("experiment.decided", { experiment: "X-2", decision: "adopt" }),
    ).toBe("decided to adopt the treatment of X-2");
    expect(
      line("experiment.decided", { experiment: "X-2", decision: "reject" }),
    ).toBe("decided to reject the treatment of X-2");
    expect(line("experiment.decided", {})).toBe("decided an experiment");
    expect(line("team_mode.changed", { mode: "compact" })).toBe(
      "turned on the compact team: the main agent may start task workers",
    );
    expect(line("team_mode.changed", { mode: "standard" })).toBe(
      "chose the standard team: area leads start task workers",
    );
    expect(line("team_mode.changed", {})).toBe("changed the team mode");
    expect(line("knowledge.recorded", { entry: "K-2", kind: "rule" })).toBe(
      "proposed the project rule K-2",
    );
    expect(
      line("knowledge.recorded", { entry: "K-1", kind: "observation" }),
    ).toBe("recorded the observation K-1");
    expect(line("knowledge.recorded", {})).toBe("recorded an observation");
    expect(line("knowledge.recorded", { kind: "rule" })).toBe(
      "proposed a project rule",
    );
    for (const [action, wanted] of [
      ["verify", "verified K-1"],
      ["reject", "rejected K-1"],
      ["retire", "retired K-1"],
      ["supersede", "superseded K-1"],
      ["other", "decided K-1"],
    ]) {
      expect(line("knowledge.decided", { entry: "K-1", action })).toBe(wanted);
    }
    expect(
      line("knowledge.decided", {
        entry: "K-1",
        action: "supersede",
        superseded_by: "K-3",
      }),
    ).toBe("superseded K-1 with K-3");
    expect(line("knowledge.decided", {})).toBe("decided an entry");
    expect(line("knowledge.switched", { enabled: true })).toBe(
      "turned knowledge on for the agents",
    );
    expect(line("knowledge.switched", { enabled: false })).toBe(
      "turned knowledge off for the agents",
    );
    expect(line("worker.route_planned", { agent: "review-1" })).toBe(
      "pinned the current role settings to review-1 for its next start",
    );
    expect(line("project.paused")).toBe("paused every agent of the project");
    expect(line("project.resumed")).toBe("resumed the agents of the project");
    expect(line("task.reported")).toBe(
      "reported T-12 finished for a lead check",
    );
    expect(line("task.sent_back")).toBe("sent T-12 back to its task worker");
    expect(line("flow_test.recorded", { result: "passed" })).toBe(
      "recorded a passed flow test of T-12",
    );
    expect(line("flow_test.recorded", { result: "failed" })).toBe(
      "recorded a failed flow test of T-12",
    );
    expect(line("flow_test.recorded")).toBe("recorded a flow test of T-12");
    expect(line("task.hold_set")).toBe("put T-12 on hold");
    expect(line("task.hold_cleared")).toBe("took T-12 off hold");
    expect(
      line("worker.resumed", {
        agent: "web-worker",
        reason: "sent_back",
        resumed: true,
      }),
    ).toBe("resumed web-worker for the send-back of T-12");
    expect(
      line("worker.resumed", {
        agent: "reviewer",
        reason: "new_version",
        version: 2,
        resumed: true,
      }),
    ).toBe("resumed reviewer to review v2 of P-4");
    expect(
      line("worker.resumed", { agent: "reviewer", reason: "new_version" }),
    ).toBe("resumed reviewer to review a new version of P-4");
    expect(
      line("worker.resumed", {
        agent: "reviewer",
        reason: "new_version",
        version: 3,
        resumed: false,
      }),
    ).toBe("restarted reviewer in a new session to review v3 of P-4");
    expect(
      line("worker.started", { agent: "web-worker", role: "task_worker" }),
    ).toBe("started web-worker as task worker");
    // A stored event keeps the role value it was written with.
    expect(
      line("worker.started", { agent: "web-coder", role: "task_coder" }),
    ).toBe("started web-coder as task worker");
    expect(
      line("worker.started", { agent: "web-lead", role: "area_lead" }),
    ).toBe("started web-lead as area lead");
    expect(line("worker.started", { agent: "web-worker", resumed: true })).toBe(
      "resumed web-worker",
    );
    expect(line("worker.started")).toBe("started a worker");
    expect(line("worker.stopped", { agent: "web-worker" })).toBe(
      "stopped web-worker",
    );
    expect(line("worker.failed", { agent: "web-worker" })).toBe(
      "web-worker failed",
    );
    expect(line("worker.model_unreachable", { agent: "web-lead" })).toBe(
      "web-lead cannot reach the model",
    );
    expect(line("workers.account_changed", { old: null, new: "work-a" })).toBe(
      "selected the project account work-a",
    );
    expect(line("workers.account_changed", { old: "work-a", new: null })).toBe(
      "selected the project account default",
    );
    expect(
      line("worker.route_bound", {
        agent: "web-lead",
        role: "area_lead",
        runtime: "claude",
        account: "work-b",
        fresh_session: true,
      }),
    ).toBe("launched web-lead with Claude Code on work-b in a new session");
    expect(
      line("worker.route_bound", {
        agent: "web-lead",
        runtime: "claude",
        account: "default",
        fresh_session: false,
      }),
    ).toBe("launched web-lead with Claude Code on default");
    expect(
      line("worker.waiting", { agent: "web-lead", reason: "network" }),
    ).toBe(
      "the turn of web-lead could not reach the model; fold runs it again",
    );
    expect(
      line("worker.waiting", {
        agent: "web-lead",
        reason: "usage_limit",
        limit: "weekly",
      }),
    ).toBe("the turn of web-lead reached the weekly limit; fold runs it again");
    expect(line("worker.waiting", { agent: "web-lead", reason: "login" })).toBe(
      "the turn of web-lead had its login refused; fold runs it again",
    );
    expect(
      line("worker.wait_ended", { agent: "web-lead", reason: "network" }),
    ).toBe("the turn of web-lead waits no more");
    expect(
      line("worker.stalled", {
        agent: "web-worker",
        reason: "silent",
        minutes: 12,
        told: ["web-lead"],
      }),
    ).toBe("saw no activity from web-worker for 12 min and told web-lead");
    expect(
      line("worker.stalled", {
        agent: "web-worker",
        reason: "long_call",
        call: "command",
        minutes: 20,
        told: [],
      }),
    ).toBe(
      "saw a command of web-worker that has run for 20 min; no agent can act, so it waits for a person",
    );
    expect(
      line("worker.stalled", {
        agent: "web-worker",
        reason: "long_call",
        call: "tool",
        minutes: 20,
        told: ["main"],
      }),
    ).toBe("saw a call of web-worker that has run for 20 min and told main");
    expect(
      line("worker.stalled", {
        agent: "web-worker",
        reason: "stopped",
        told: ["web-lead"],
      }),
    ).toBe("saw web-worker stopped without a report and told web-lead");
    expect(
      line("worker.stalled", {
        agent: "web-worker",
        reason: "failed",
        told: ["web-lead"],
      }),
    ).toBe("saw web-worker failed without a report and told web-lead");
    expect(
      line("worker.repeating", {
        agent: "web-worker",
        tool: "get_task",
        code: "task_not_found",
        count: 3,
      }),
    ).toBe(
      "saw web-worker repeat a refused get_task call 3 times and told its lead",
    );
    expect(line("worker.repeating", {})).toBe(
      "saw a worker repeat a refused call and told its lead",
    );
    expect(line("worker.refreshed", { agent: "web-lead", handoff: true })).toBe(
      "gave web-lead a fresh context with its hand-off note",
    );
    expect(
      line("worker.refreshed", { agent: "web-lead", handoff: false }),
    ).toBe("gave web-lead a fresh context");
    expect(
      line("worker.refreshed", {
        agent: "web-lead",
        handoff: false,
        requested: true,
      }),
    ).toBe("started web-lead again in a new session");
    expect(
      line("worker.refreshed", {
        agent: "web-lead",
        handoff: true,
        reason: "runtime_changed",
      }),
    ).toBe("moved web-lead to a new session on its new runtime");
    expect(
      line("worker.resumed", {
        agent: "web-worker",
        reason: "changes",
        resumed: true,
      }),
    ).toBe("resumed web-worker for changes to P-4");
    expect(
      line("worker.resumed", {
        agent: "web-worker",
        reason: "conflict",
        resumed: false,
      }),
    ).toBe("restarted web-worker in a new session for the conflict on P-4");
    expect(
      line("worker.resumed", {
        agent: "web-worker",
        reason: "checks",
        resumed: true,
      }),
    ).toBe("resumed web-worker for the failed integration checks of P-4");
    expect(
      line("worker.resumed", {
        agent: "web-worker",
        reason: "checks",
        stage: "proposal",
        resumed: true,
      }),
    ).toBe("resumed web-worker for the failed checks of T-12");
    expect(
      line("worker.resumed", {
        agent: "web-lead",
        reason: "session_lost",
        resumed: false,
      }),
    ).toBe("restarted web-lead in a new session");
    expect(
      line("worker.permission_asked", { agent: "web-worker", tool: "Bash" }),
    ).toBe("web-worker asked to use Bash");
    expect(line("worker.permission_asked")).toBe(
      "a worker asked to use a tool",
    );
    expect(
      line("worker.permission_answered", {
        agent: "web-worker",
        tool: "Bash",
        behavior: "deny",
      }),
    ).toBe("denied Bash for web-worker");
    expect(line("worker.permission_answered", { behavior: "allow" })).toBe(
      "allowed a tool for a worker",
    );
    expect(line("proposal.opened", { version: 1 })).toBe(
      "opened P-4 v1 for T-12",
    );
  });

  it("names the reopened task and never the user's words", () => {
    const line = eventLine(
      event("task.reopened", {
        data: { user_words: "T-12 is not done, open it again" },
      }),
    );
    expect(line.text).toBe("reopened T-12");
  });

  it("falls back to a plain noun when an id is missing", () => {
    const bare = {
      task: null,
      proposal: null,
      workspace: null,
      revision: null,
    };
    expect(eventLine(event("proposal.opened", bare)).text).toBe(
      "opened a proposal",
    );
    expect(eventLine(event("proposal.opened")).text).toBe(
      "opened P-4 for T-12",
    );
    expect(eventLine(event("proposal.integrated", bare)).text).toBe(
      "integrated a proposal into main",
    );
    expect(eventLine(event("proposal.integrated")).text).toBe(
      "integrated P-4 into main as r17",
    );
    expect(eventLine(event("integration.succeeded", bare)).text).toBe(
      "integration succeeded",
    );
    expect(eventLine(event("integration.succeeded")).text).toBe(
      "integration succeeded as r17",
    );
    const direct = { data: { kind: "direct", changeset: "C-40" } };
    expect(eventLine(event("integration.succeeded", direct)).text).toBe(
      "integrated direct change C-40 with the user's OK as r17",
    );
    expect(
      eventLine(
        event("integration.succeeded", {
          ...bare,
          data: { kind: "direct" },
        }),
      ).text,
    ).toBe("integrated a direct change with the user's OK");
    expect(
      eventLine(event("integration.succeeded", { data: { kind: "pull" } }))
        .text,
    ).toBe("integration succeeded as r17");
    expect(eventLine(event("main.advanced", bare)).text).toBe("main advanced");
    expect(eventLine(event("main.advanced")).text).toBe("main advanced to r17");
    expect(eventLine(event("git.commit_failed", bare)).text).toBe(
      "writing the Git commit failed",
    );
    expect(eventLine(event("git.commit_failed")).text).toBe(
      "writing the Git commit of r17 failed",
    );
    expect(eventLine(event("git.committed", bare)).text).toBe(
      "wrote a Git commit",
    );
    expect(eventLine(event("git.committed")).text).toBe(
      "wrote the Git commit of r17",
    );
    expect(eventLine(event("git.outside_commits")).text).toBe(
      "the Git branch has commits fold did not write",
    );
    expect(eventLine(event("git.uncommitted_changes")).text).toBe(
      "the project folder has changes that are not recorded; run `fld record`",
    );
    expect(
      eventLine(event("git.uncommitted_changes", { data: { staged: true } }))
        .text,
    ).toBe(
      "the Git index holds a staged change on a file main changed; run `git restore --staged` on it",
    );
    expect(
      eventLine(
        event("git.uncommitted_changes", {
          data: { staged: false, held: ["README.md", 7] },
        }),
      ).text,
    ).toBe(
      "the project folder waits on your changes to README.md that are not recorded; run `fld record`, or take them back",
    );
    expect(
      eventLine(
        event("git.uncommitted_changes", {
          data: { held: ["a.md", "b.md"], held_count: 52 },
        }),
      ).text,
    ).toBe(
      "the project folder waits on your changes to a.md, b.md and 50 more that are not recorded; run `fld record`, or take them back",
    );
    expect(
      eventLine(event("git.uncommitted_changes", { data: { held: "a.md" } }))
        .text,
    ).toBe(
      "the project folder has changes that are not recorded; run `fld record`",
    );
    const moved = eventLine(
      event("git.head_moved", {
        data: { hint: "run `git switch main` in the project folder" },
      }),
    ).text;
    expect(moved).toBe(
      "the Git branch changed in a way fold did not make; run `git switch main` in the project folder",
    );
    expect(codeParts(moved)).toContainEqual({ code: "git switch main" });
    expect(eventLine(event("git.head_moved", { data: {} })).text).toBe(
      "the Git branch changed in a way fold did not make; the project folder waits",
    );
    expect(
      eventLine(
        event("git.attention_cleared", { data: { kind: "head_moved" } }),
      ).text,
    ).toBe("the Git branch is back where fold left it");
    expect(
      eventLine(
        event("git.attention_cleared", { data: { kind: "outside_commits" } }),
      ).text,
    ).toBe("the Git branch has no commits fold did not write");
    expect(
      eventLine(
        event("git.attention_cleared", {
          data: { kind: "uncommitted_changes" },
        }),
      ).text,
    ).toBe("the project folder follows main again");
  });

  it("writes a line for each step of a human change", () => {
    expect(eventLine(event("human_change.recorded"))).toMatchObject({
      text: "recorded a change of the project folder as r17",
      emphasis: true,
    });
    expect(
      eventLine(event("human_change.recorded", { revision: null })).text,
    ).toBe("recorded a change of the project folder");
    expect(eventLine(event("human_change.conflicted")).text).toBe(
      "recorded a change of the project folder that conflicts with main; main did not move",
    );
    expect(eventLine(event("human_change.resolved")).text).toBe(
      "resolved the change of the project folder in r17",
    );
    expect(
      eventLine(event("human_change.resolved", { revision: null })).text,
    ).toBe("resolved the change of the project folder");
    expect(eventLine(event("human_change.withdrawn")).text).toBe(
      "took back the change of the project folder that waited for the main agent",
    );
    expect(
      eventLine(
        event("human_change.withdrawn", {
          data: { reset: true, workspace_abandoned: true },
        }),
      ).text,
    ).toBe(
      "took back the change of the project folder that waited for the main agent with fld reset, and closed its merge workspace",
    );
    expect(
      eventLine(
        event("human_change.withdrawn", {
          data: { restore: true, workspace_abandoned: false },
        }),
      ).text,
    ).toBe(
      "took back the change of the project folder that waited for the main agent with fld restore",
    );
    expect(
      eventLine(
        event("human_change.withdrawn", {
          data: { reset: true, workspace_abandoned: false },
        }),
      ).text,
    ).toBe(
      "took back the change of the project folder that waited for the main agent with fld reset",
    );
  });

  it("writes a line for each step of a stash", () => {
    expect(
      eventLine(event("stash.pushed", { data: { file_count: 2 } })).text,
    ).toBe("stashed 2 files of the project folder");
    expect(eventLine(event("stash.pushed")).text).toBe(
      "stashed changes of the project folder",
    );
    expect(
      eventLine(event("stash.applied", { data: { file_count: 1 } })).text,
    ).toBe("unstashed 1 file into the project folder");
    expect(
      eventLine(
        event("stash.conflicted", {
          data: { conflicted: ["a.txt"], conflicted_count: 3 },
        }),
      ).text,
    ).toBe(
      "unstashed changes that conflict with the project folder in a.txt and 2 more; the entry stays",
    );
    expect(eventLine(event("stash.conflicted")).text).toBe(
      "unstashed changes that conflict with the project folder; the entry stays",
    );
    expect(eventLine(event("stash.dropped")).text).toBe(
      "fixed the conflict of the unstash; the stash entry is dropped",
    );
    expect(
      eventLine(event("stash.dropped", { data: { task: "T-9" } })).text,
    ).toBe("recorded the conflict of the unstash on main; T-9 fixes it");
    expect(
      eventLine(
        event("stash.discarded", {
          data: { stash: "stash@{1}", file_count: 2, dropped: 1 },
        }),
      ).text,
    ).toBe("dropped stash@{1} with 2 files from the stash");
    expect(
      eventLine(event("stash.discarded", { data: { dropped: 3 } })).text,
    ).toBe("dropped 3 entries of the stash");
    expect(
      eventLine(event("stash.discarded", { data: { dropped: 1 } })).text,
    ).toBe("dropped 1 entry of the stash");
    expect(eventLine(event("stash.discarded")).text).toBe(
      "dropped entries of the stash",
    );
  });

  it("names the files a worker changed in the project folder and how each change ended", () => {
    expect(
      eventLine(
        event("folder.agent_changed", {
          data: {
            agents: ["reviewer-35"],
            paths: ["README.md"],
            path_count: 27,
          },
        }),
      ).text,
    ).toBe(
      "found README.md and 26 more of the project folder changed while reviewer-35 worked",
    );
    expect(eventLine(event("folder.agent_changed")).text).toBe(
      "found files of the project folder that changed while an agent worked",
    );
    const ended = (how: string, path_count?: number) =>
      eventLine(
        event("folder.agent_change_cleared", { data: { how, path_count } }),
      ).text;
    expect(ended("restored", 27)).toBe(
      "put 27 files that an agent changed aside in the stash",
    );
    expect(ended("ignored", 1)).toBe(
      "took 1 file that an agent changed as the human's own",
    );
    expect(ended("recorded", 2)).toBe("recorded 2 files that an agent changed");
    expect(ended("settled")).toBe(
      "saw the files that an agent changed hold main's version again",
    );
  });

  it("names the shared files that changed while a worker worked and their dismissal", () => {
    expect(
      eventLine(
        event("shared.changed", {
          data: {
            agent: "web-worker",
            paths: ["design/home.pen"],
            path_count: 1,
          },
        }),
      ).text,
    ).toBe(
      "found design/home.pen of the shared files changed while web-worker worked",
    );
    expect(eventLine(event("shared.changed")).text).toBe(
      "found shared files that changed while an agent worked",
    );
    expect(eventLine(event("shared.changes_dismissed")).text).toBe(
      "dismissed the changes of shared files",
    );
  });

  it("names the paths a human shared with workers or stopped sharing", () => {
    const changed = (data: Record<string, unknown>) =>
      eventLine(event("shared.paths_changed", { data })).text;
    expect(changed({ added: ["design/", "docs/spec.pdf"], removed: [] })).toBe(
      "shared design/, docs/spec.pdf with workers, read-only",
    );
    expect(changed({ added: [], removed: ["notes.md"] })).toBe(
      "stopped sharing notes.md",
    );
    expect(changed({ added: ["design/"], removed: ["notes.md"] })).toBe(
      "shared design/ with workers, read-only, and stopped sharing notes.md",
    );
    expect(eventLine(event("shared.paths_changed")).text).toBe(
      "changed the shared paths",
    );
  });

  it("names the shared file a person or the main agent changed", () => {
    expect(
      eventLine(
        event("shared.file_changed", { data: { path: "design/home.pen" } }),
      ).text,
    ).toBe("changed the shared file design/home.pen");
    expect(eventLine(event("shared.file_changed")).text).toBe(
      "changed a shared file",
    );
  });

  it("keeps a backtick in a path from pairing with the marks of a command", () => {
    const line = eventLine(
      event("git.uncommitted_changes", {
        data: { held: ["a`b.md", "c\\d.md"] },
      }),
    );
    expect(codeParts(line.text)).toEqual([
      "the project folder waits on your changes to a`b.md, c\\d.md that are not recorded; run ",
      { code: "fld record" },
      ", or take them back",
    ]);
    const conflicted = eventLine(
      event("stash.conflicted", { data: { conflicted: ["x`y", "z`w"] } }),
    );
    expect(codeParts(conflicted.text)).toEqual([
      "unstashed changes that conflict with the project folder in x`y, z`w; the entry stays",
    ]);
  });
  it("names the task of a check run and how it ended", () => {
    expect(eventLine(event("checks.started")).text).toBe(
      "started the checks of T-12",
    );
    expect(
      eventLine(event("checks.finished", { data: { state: "failed" } })).text,
    ).toBe("ended the checks of T-12: failed");
    expect(eventLine(event("checks.finished", { task: null })).text).toBe(
      "ended the checks of a task",
    );
    expect(eventLine(event("checks.flaky")).text).toBe(
      "marked failed checks of T-12 as flaky",
    );
    expect(
      eventLine(event("checks.repeated_failure", { data: { count: 2 } })).text,
    ).toBe(
      "saw the checks of T-12 fail the same way 2 times and refuses another run of the same files",
    );
    expect(eventLine(event("checks.repeated_failure")).text).toBe(
      "saw the checks of T-12 fail the same way again and refuses another run of the same files",
    );
  });

  it("names the revision and the result of a setup preflight", () => {
    const on = (data: Record<string, unknown>) => ({ revision: "r7", data });
    expect(
      eventLine(event("setup.preflight_finished", on({ result: "failed" })))
        .text,
    ).toBe("ran the setup of fold-checks.toml on r7: failed");
    expect(
      eventLine(event("setup.preflight_finished", on({ result: "no_setup" })))
        .text,
    ).toBe("found no setup in fold-checks.toml on r7");
    expect(
      eventLine(event("setup.preflight_overridden", { revision: null })).text,
    ).toBe("let task workers start despite the failed setup on main");
  });

  it("counts the removed and the unreadable paths of a clean of the check folder", () => {
    const cleaned = (data: Record<string, unknown>) =>
      eventLine(event("checks.dir_cleaned", { data })).text;
    expect(cleaned({ count: 3, unreadable: 0, named: false })).toBe(
      "cleaned the check folder: 3 removed",
    );
    expect(cleaned({ count: 0, unreadable: 2, named: false })).toBe(
      "cleaned the check folder: 0 removed, 2 unreadable",
    );
  });

  it("names the proposal of a queued integration and of its end", () => {
    expect(eventLine(event("integration.queued")).text).toBe(
      "queued the integration of P-4",
    );
    expect(eventLine(event("integration.unqueued")).text).toBe(
      "took the integration of P-4 out of the queue",
    );
    expect(eventLine(event("integration.held", { revision: "r7" })).text).toBe(
      "held the integrations: fold-checks.toml on r7 is not valid",
    );
    expect(eventLine(event("integration.held", { revision: null })).text).toBe(
      "held the integrations: fold-checks.toml on main is not valid",
    );
    const batch = { proposal: null, task: null, data: { batch: "rb-3" } };
    expect(eventLine(event("integration.queued", batch)).text).toBe(
      "queued the integration of rb-3",
    );
    expect(eventLine(event("integration.unqueued", batch)).text).toBe(
      "took the integration of rb-3 out of the queue",
    );
  });

  it("names the batch a proposal integrated with", () => {
    const data = { batch: "rb-3" };
    expect(eventLine(event("proposal.integrated", { data })).text).toBe(
      "integrated P-4 into main with batch rb-3 as r17",
    );
    expect(
      eventLine(event("proposal.integrated", { data, revision: null })).text,
    ).toBe("integrated P-4 into main with batch rb-3");
    expect(eventLine(event("integration.succeeded", { data })).text).toBe(
      "integration succeeded with batch rb-3 as r17",
    );
  });

  it("says how a batch's integration ended and what it published", () => {
    const members = [
      { proposal: "P-3", revision: "r18" },
      { proposal: "P-5", revision: "r19" },
      { proposal: "P-6" },
      "junk",
      null,
      { revision: "r20" },
    ];
    const ended = (data: Record<string, unknown>) =>
      eventLine(event("review.batch_integrated", { data })).text;
    expect(ended({ batch: "rb-3", outcome: "together", members })).toBe(
      "integrated rb-3 together: P-3 as r18, P-5 as r19, P-6",
    );
    expect(ended({ batch: "rb-3", outcome: "together" })).toBe(
      "integrated rb-3",
    );
    expect(ended({ batch: "rb-3", outcome: "one_at_a_time", members })).toBe(
      "the checks of rb-3 failed together, so its members integrated one at a time: P-3 as r18, P-5 as r19, P-6",
    );
    expect(ended({ batch: "rb-3", outcome: "one_at_a_time" })).toBe(
      "the checks of rb-3 failed together, and no member integrated on its own",
    );
    expect(ended({ batch: "rb-3", outcome: "none", members: [] })).toBe(
      "rb-3 had no member to integrate together",
    );
    expect(ended({})).toBe(
      "a review batch had no member to integrate together",
    );
    expect(
      eventLine(event("review.batch_waiting", { data: { batch: "rb-3" } }))
        .text,
    ).toBe("rb-3 waits for a verdict on P-4");
    const waitEnded = (data: Record<string, unknown>) =>
      eventLine(event("review.batch_wait_ended", { data })).text;
    expect(waitEnded({ batch: "rb-3", left: ["P-4", "P-6"] })).toBe(
      "the wait of rb-3 ended; P-4, P-6 left its turn",
    );
    expect(waitEnded({ batch: "rb-3", left: [] })).toBe(
      "the wait of rb-3 ended",
    );
    const ready = (data: Record<string, unknown>) =>
      eventLine(event("review.batch_ready", { data })).text;
    expect(ready({ batch: "rb-3", members: ["P-4", "P-6"] })).toBe(
      "rb-3 is ready: P-4, P-6 integrate together",
    );
    expect(ready({ batch: "rb-3" })).toBe("rb-3 is ready to integrate");
  });

  it("names a notice target's change by its state", () => {
    const changed = (data: Record<string, unknown>, actor = "human:tanim") =>
      eventLine(
        event("notify.target_changed", {
          actor,
          task: null,
          proposal: null,
          workspace: null,
          revision: null,
          data,
        }),
      );
    const target = { target: "nt-3", name: "Team Slack" };
    expect(changed({ ...target, host: false, state: "on" }).text).toBe(
      "changed notice target nt-3 “Team Slack”; it is on",
    );
    expect(changed({ ...target, host: true, state: "on" }, "fold").text).toBe(
      "turned host notice target nt-3 “Team Slack” on again",
    );
    expect(changed({ ...target, host: false, state: "off" }).text).toBe(
      "changed notice target nt-3 “Team Slack”; it is off",
    );
    expect(changed({ ...target, state: "gone" }, "fold").text).toBe(
      "turned off notice target nt-3 “Team Slack”: its receiver is gone",
    );
    expect(changed({ ...target, state: "failing" }, "fold").text).toBe(
      "turned off notice target nt-3 “Team Slack” after its sends failed",
    );
    expect(changed({ ...target, state: "removed" }).text).toBe(
      "removed notice target nt-3 “Team Slack”",
    );
    expect(changed({}).text).toBe("changed notice target");
    expect(changed({ ...target, state: "on" }).icon).toBe(Bell);
    expect(changed({ ...target, state: "failing" }).icon).toBe(BellOff);
  });

  it("marks integrations, main moves, request approvals, recorded human changes and batch integrations as emphasised, review approvals by their verdict", () => {
    const emphasised = EVENT_TYPES.filter(
      (type) => eventLine(event(type)).emphasis,
    );
    expect(emphasised).toEqual([
      "proposal.integrated",
      "integration.succeeded",
      "main.advanced",
      "request.approved",
      "human_change.recorded",
      "review.batch_integrated",
    ]);
  });
});

describe("checks.finished of a serial lane member", () => {
  it("names the lane and the fixer when the checks failed", () => {
    expect(
      eventLine(
        event("checks.finished", {
          data: { state: "failed", lane: "migrations", fixer: "reviewer" },
        }),
      ).text,
    ).toBe(
      "integration checks of P-4 failed after lane migrations moved; @reviewer fixes it",
    );
  });

  it("says a reviewer fixes it when no fixer is named, and falls back to the task", () => {
    expect(
      eventLine(
        event("checks.finished", {
          proposal: null,
          data: { state: "failed", lane: "migrations" },
        }),
      ).text,
    ).toBe(
      "integration checks of T-12 failed after lane migrations moved; a reviewer fixes it",
    );
  });

  it("keeps the plain line for a passed run of a lane and for a run without a lane", () => {
    expect(
      eventLine(
        event("checks.finished", {
          data: { state: "passed", lane: "migrations" },
        }),
      ).text,
    ).toBe("ended the checks of T-12: passed");
    expect(
      eventLine(event("checks.finished", { data: { state: "failed" } })).text,
    ).toBe("ended the checks of T-12: failed");
  });
});
