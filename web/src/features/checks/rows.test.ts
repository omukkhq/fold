import { describe, expect, it } from "vitest";
import { listedRun, queuedRun, RUN_T0 } from "@/test/checkRuns";
import {
  durationText,
  hasRunning,
  kindText,
  queuePlace,
  queueTimes,
  queueWaitParts,
  queuedKey,
  rowTitle,
  runNote,
  subjectParts,
  subjectText,
} from "./rows";

const MINUTE = 60_000;

describe("subjectParts", () => {
  it("names a batch first, since its run is stored on one member", () => {
    const parts = subjectParts({
      batch: "rb-2",
      proposal: "P-9",
      version: 1,
      task: "T-9",
    });
    expect(subjectText(parts)).toBe("batch rb-2");
    expect(parts[1]).toEqual({ id: "rb-2", kind: "batch" });
  });

  it("names a direct change by its changeset", () => {
    expect(
      subjectText(
        subjectParts({ changeset: "C-824", version: null, task: null }),
      ),
    ).toBe("C-824 direct change");
  });

  it("names a proposal with its version and task, or the task alone", () => {
    expect(
      subjectText(
        subjectParts({
          batch: null,
          proposal: "P-358",
          version: 1,
          task: "T-367",
        }),
      ),
    ).toBe("P-358 v1 · T-367");
    expect(
      subjectText(
        subjectParts({ batch: null, proposal: "P-358", version: null }),
      ),
    ).toBe("P-358");
    expect(
      subjectText(subjectParts({ batch: null, version: null, task: "T-2" })),
    ).toBe("T-2");
    expect(subjectParts({ batch: null, version: null })).toEqual([]);
  });
});

describe("rowTitle", () => {
  it("takes the title, else the task title, else the ids", () => {
    expect(rowTitle(listedRun(1))).toBe("Add the Checks tab");
    expect(rowTitle(listedRun(1, { title: null }))).toBe("A Checks tab");
    expect(
      rowTitle(
        listedRun(1, {
          title: null,
          task_title: null,
          task: null,
          changeset: "C-8",
        }),
      ),
    ).toBe("C-8 direct change");
  });
});

describe("kindText", () => {
  it("joins the stage and the purpose", () => {
    expect(
      kindText({ stage: "integration", purpose: "integrate_direct" }),
    ).toBe("Integration checks · Direct change");
  });
});

describe("runNote", () => {
  it("names the failed checks and the reason", () => {
    expect(
      runNote(
        listedRun(1, {
          state: "failed",
          reason: "check_failed",
          failed_checks: ["unit", "lint"],
        }),
      ),
    ).toEqual(["Failed: unit, lint · a required check failed"]);
  });

  it("gives the reason alone, the cancel with its actor, or nothing", () => {
    expect(
      runNote(listedRun(1, { state: "stopped", reason: "daemon_stopped" })),
    ).toEqual(["the daemon stopped during the run"]);
    expect(
      runNote(
        listedRun(1, {
          state: "failed",
          reason: "cancelled",
          cancelled_by: "human:ana",
          cancel_cause: { kind: "project_pause", worker: null },
        }),
      ),
    ).toEqual([
      "Cancelled by the pause of the project by ",
      { actor: "human:ana" },
    ]);
    expect(runNote(listedRun(1))).toBeNull();
    expect(
      runNote(listedRun(1, { state: "failed", failed_checks: ["setup"] })),
    ).toEqual(["Failed: setup"]);
  });
});

describe("durationText", () => {
  it("gives the length of an ended run and the time so far of a running one", () => {
    expect(durationText(listedRun(1), RUN_T0)).toBe("500 ms");
    const running = listedRun(1, { state: "running", finished_at: null });
    expect(durationText(running, running.created_at + 3 * MINUTE)).toBe(
      "3 min",
    );
    expect(
      durationText(
        listedRun(1, { state: "stopped", finished_at: null }),
        RUN_T0,
      ),
    ).toBeNull();
  });

  it("knows when a row counts with the clock", () => {
    expect(hasRunning([listedRun(1)])).toBe(false);
    expect(hasRunning([listedRun(1), listedRun(2, { state: "running" })])).toBe(
      true,
    );
  });
});

describe("queued rows", () => {
  it("names the place in its queue", () => {
    expect(queuePlace(queuedRun({ position: 2 }))).toBe(
      "2nd in the automatic integration queue",
    );
    expect(queuePlace(queuedRun({ queue: "direct" }))).toBe(
      "1st in the direct change queue",
    );
    expect(queuePlace(queuedRun({ queue: "manual", position: 3 }))).toBe(
      "3rd in the integration requests",
    );
  });

  it("says why it waits and for what", () => {
    expect(queueWaitParts(queuedRun())).toEqual(["Starts next"]);
    expect(
      queueWaitParts(queuedRun({ wait: "behind_run", behind_run: "cr-9" })),
    ).toEqual(["Waits for run ", { id: "cr-9", kind: "checkrun" }]);
    expect(queueWaitParts(queuedRun({ wait: "behind_run" }))).toEqual([
      "Waits for the integration run that goes now",
    ]);
    expect(
      queueWaitParts(queuedRun({ wait: "behind_queue", ahead: "P-2" })),
    ).toEqual(["Waits behind ", { id: "P-2", kind: "proposal" }]);
    expect(
      queueWaitParts(queuedRun({ wait: "behind_queue", ahead: "rb-3" })),
    ).toEqual(["Waits behind ", { id: "rb-3", kind: "batch" }]);
    expect(queueWaitParts(queuedRun({ wait: "behind_queue" }))).toEqual([
      "Waits for its turn",
    ]);
    expect(queueWaitParts(queuedRun({ wait: "main_checks_invalid" }))).toEqual([
      "Waits for a valid fold-checks.toml on main",
    ]);
  });

  it("gives the request time and the estimated start when it has them", () => {
    expect(queueTimes(queuedRun(), RUN_T0)).toEqual([]);
    expect(
      queueTimes(
        queuedRun({
          requested_at: RUN_T0 - 3 * MINUTE,
          estimated_start: RUN_T0 + 10 * MINUTE,
        }),
        RUN_T0,
      ),
    ).toEqual(["requested 3 min ago", "starts in about 10 min"]);
    expect(
      queueTimes(queuedRun({ estimated_start: RUN_T0 - 1 }), RUN_T0),
    ).toEqual(["starts any moment"]);
  });

  it("keys a row by its subject", () => {
    expect(queuedKey(queuedRun())).toBe("P-4");
    expect(queuedKey(queuedRun({ batch: "rb-2" }))).toBe("rb-2");
    expect(
      queuedKey(queuedRun({ proposal: null, task: null, changeset: "C-9" })),
    ).toBe("C-9");
    expect(queuedKey(queuedRun({ proposal: null }))).toBe("T-3");
    expect(queuedKey(queuedRun({ proposal: null, task: null }))).toBe("");
  });
});
