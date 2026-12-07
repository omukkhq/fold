import { describe, expect, it } from "vitest";
import type { CheckResult, CheckRun } from "@/api/proposals";
import { checkRun, proposalSummary } from "@/test/proposals";
import {
  checksFailedNote,
  outcomeText,
  queuedNote,
  reasonText,
  resultOf,
  runReasonLine,
  startWaitLine,
  waitLine,
} from "./checkRuns";

function result(fields: Partial<CheckResult> = {}): CheckResult {
  return {
    name: "test",
    setup: false,
    required: true,
    outcome: "passed",
    exit_code: 0,
    duration_ms: 1200,
    log_bytes: 9,
    log: "all good\n",
    truncated: false,
    flaky: false,
    ...fields,
  };
}

function run(fields: Partial<CheckRun> = {}): CheckRun {
  return {
    id: "cr-4",
    stage: "proposal",
    purpose: "create_proposal",
    task: "T-3",
    version: null,
    base: "r7",
    state: "passed",
    reason: null,
    created_at: 1,
    finished_at: 2,
    batch: null,
    results: [result()],
    ...fields,
  };
}

describe("outcomeText", () => {
  it("names each outcome with its exit code and time", () => {
    expect(outcomeText(result())).toBe("passed · 1.2 s");
    expect(outcomeText(result({ outcome: "failed", exit_code: 4 }))).toBe(
      "failed · exit 4 · 1.2 s",
    );
    expect(
      outcomeText(
        result({ outcome: "failed", exit_code: null, duration_ms: 40 }),
      ),
    ).toBe("failed · 40 ms");
    expect(outcomeText(result({ outcome: "timed_out" }))).toBe(
      "timed out · 1.2 s",
    );
    expect(outcomeText(result({ outcome: "skipped", required: false }))).toBe(
      "skipped: no changed file matches its pattern · not required",
    );
    expect(outcomeText(result({ outcome: "not_run" }))).toBe(
      "not run: the setup failed",
    );
  });
});

describe("reasonText", () => {
  it("has a sentence for every reason", () => {
    for (const reason of [
      "check_failed",
      "setup_failed",
      "checks_file_invalid",
      "files_changed",
      "workspace_changed",
      "refused",
      "daemon_stopped",
      "superseded",
      "fold_failed",
      "killed",
      "no_build_slot",
      "cancelled",
    ] as const) {
      expect(reasonText(reason)).not.toBe("");
    }
    expect(reasonText("fold_failed")).toContain("integrate again");
    expect(reasonText("killed")).toContain("out of memory");
  });
});

describe("resultOf", () => {
  it("finds a result by its name in a run read with its logs", () => {
    const read = run({ results: [result(), result({ name: "e2e" })] });
    expect(resultOf(read, "e2e")?.name).toBe("e2e");
    expect(resultOf(read, "none")).toBeUndefined();
    expect(resultOf(undefined, "e2e")).toBeUndefined();
  });
});

describe("queuedNote and checksFailedNote", () => {
  const open = proposalSummary("P-3");
  const queued = { integration_queued: true };

  it("says a queued integration waits for its checks while the proposal is open", () => {
    expect(queuedNote(proposalSummary("P-3", queued))).toMatch(/^Queued:/);
    expect(queuedNote(open)).toBeNull();
    expect(
      queuedNote(proposalSummary("P-3", { ...queued, state: "integrated" })),
    ).toBeNull();
    expect(
      queuedNote(proposalSummary("P-3", { ...queued, checks_failed: true })),
    ).toBeNull();
  });

  it("says failed integration checks send the proposal back to its author", () => {
    expect(checksFailedNote(open)).toBeNull();
    expect(
      checksFailedNote(
        proposalSummary("P-3", { checks_failed: true, current_version: 2 }),
      ),
    ).toBe(
      "The integration checks of v2 failed on the merge with main. The author sends a new version.",
    );
    expect(
      checksFailedNote(
        proposalSummary("P-3", { checks_failed: true, state: "closed" }),
      ),
    ).toBeNull();
  });
});

describe("runReasonLine", () => {
  function run(fields: Partial<CheckRun>): CheckRun {
    return checkRun(1, { reason: null, cancelled_by: null, ...fields });
  }

  it("names who cancelled a cancelled run", () => {
    expect(
      runReasonLine(run({ reason: "cancelled", cancelled_by: "human:ana" })),
    ).toEqual(["Cancelled by ", { actor: "human:ana" }]);
    expect(
      runReasonLine(run({ reason: "cancelled", cancelled_by: "daemon-lead" })),
    ).toEqual(["Cancelled by ", { actor: "daemon-lead" }]);
  });

  function cancelled(cancel_cause: CheckRun["cancel_cause"]): CheckRun {
    return run({
      reason: "cancelled",
      cancelled_by: "daemon-lead",
      cancel_cause,
    });
  }

  it("names the stopped worker and who stopped it", () => {
    expect(
      runReasonLine(
        cancelled({ kind: "worker_stop", worker: "core-worker-42" }),
      ),
    ).toEqual([
      "Cancelled by the stop of ",
      { actor: "core-worker-42" },
      " by ",
      { actor: "daemon-lead" },
    ]);
  });

  it("names who paused the project", () => {
    expect(
      runReasonLine(cancelled({ kind: "project_pause", worker: null })),
    ).toEqual([
      "Cancelled by the pause of the project by ",
      { actor: "daemon-lead" },
    ]);
  });

  const plain = ["Cancelled by ", { actor: "daemon-lead" }];

  it("names only the canceller without a cause", () => {
    expect(runReasonLine(cancelled(null))).toEqual(plain);
    expect(runReasonLine(cancelled(undefined))).toEqual(plain);
  });

  it("names only the canceller for a worker stop without a worker", () => {
    expect(
      runReasonLine(cancelled({ kind: "worker_stop", worker: null })),
    ).toEqual(plain);
  });

  it("names only the canceller for a kind this build does not know", () => {
    const later = cancelled(null);
    Object.assign(later, { cancel_cause: { kind: "later", worker: "w" } });
    expect(runReasonLine(later)).toEqual(plain);
  });

  it("ignores a cause on a run that was not cancelled", () => {
    const cause = { kind: "project_pause", worker: null } as const;
    expect(
      runReasonLine(
        run({ reason: "killed", cancelled_by: "x", cancel_cause: cause }),
      ),
    ).toEqual([reasonText("killed")]);
    expect(runReasonLine(run({ cancel_cause: cause }))).toBeNull();
  });

  it("shows only the reason text for a cancelled run without a name", () => {
    expect(runReasonLine(run({ reason: "cancelled" }))).toEqual([
      reasonText("cancelled"),
    ]);
    expect(
      runReasonLine(run({ reason: "cancelled", cancelled_by: undefined })),
    ).toEqual([reasonText("cancelled")]);
  });

  it("ignores a name on a run with another reason", () => {
    expect(
      runReasonLine(run({ reason: "killed", cancelled_by: "human:ana" })),
    ).toEqual([reasonText("killed")]);
  });

  it("gives nothing for a run with no reason", () => {
    expect(runReasonLine(run({}))).toBeNull();
  });
});

describe("waitLine", () => {
  it("names the build slot wait of a running run", () => {
    expect(
      waitLine(run({ state: "running", waiting_for_build_slot_since: 5 })),
    ).toBe("Waits for a free build slot on the machine.");
  });

  it("is null while the run does not wait for a slot", () => {
    expect(waitLine(run({ state: "running" }))).toBeNull();
    expect(
      waitLine(run({ state: "running", waiting_for_build_slot_since: null })),
    ).toBeNull();
    expect(
      waitLine(run({ state: "running", waiting_for_memory_since: 5 })),
    ).toBeNull();
  });

  it("is null once the run ended", () => {
    expect(
      waitLine(run({ state: "passed", waiting_for_build_slot_since: 5 })),
    ).toBeNull();
  });
});

describe("startWaitLine", () => {
  it("names the wait for a build slot and the wait for memory of a running run", () => {
    expect(
      startWaitLine(run({ state: "running", waiting_for_build_slot_since: 5 })),
    ).toBe("Waits for a free build slot on the machine.");
    expect(
      startWaitLine(run({ state: "running", waiting_for_memory_since: 5 })),
    ).toBe("Waits for free memory on the machine before its commands start.");
  });

  it("is null while the run waits for nothing, and once it ended", () => {
    expect(startWaitLine(run({ state: "running" }))).toBeNull();
    expect(
      startWaitLine(
        run({
          state: "running",
          waiting_for_memory_since: null,
          waiting_for_build_slot_since: null,
        }),
      ),
    ).toBeNull();
    expect(
      startWaitLine(run({ state: "failed", waiting_for_memory_since: 5 })),
    ).toBeNull();
  });
});
