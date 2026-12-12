import { describe, expect, it } from "vitest";
import { checkResult, checkRun } from "@/test/proposals";
import {
  allRuns,
  chosenStep,
  firstError,
  isErrorLine,
  logLines,
  openingStep,
  runDetail,
  runningItem,
  runSteps,
  runTitle,
  stepMeta,
  waitingItem,
  withLiveRuns,
} from "./runList";

const failedV1 = checkRun(82, {
  state: "failed",
  created_at: 100,
  results: [
    checkResult("setup"),
    checkResult("web", { outcome: "failed", exit_code: 2 }),
    checkResult("docker", { outcome: "not_run" }),
  ],
});
const passedV4 = checkRun(83, {
  created_at: 400,
  results: [checkResult("setup"), checkResult("web")],
});
const integrationV4 = checkRun(84, {
  stage: "integration",
  version: 4,
  base: "r52",
  created_at: 500,
  results: [checkResult("setup")],
});

describe("allRuns", () => {
  it("lists every run once, newest first, with the version it checked", () => {
    const items = allRuns(
      new Map([
        [1, [failedV1]],
        [4, [integrationV4, passedV4]],
        [3, [integrationV4]],
      ]),
    );
    expect(items.map((i) => [i.run.id, i.version, runTitle(i)])).toEqual([
      ["cr-84", 4, "v4 integration checks on r52"],
      ["cr-83", 4, "v4 proposal checks"],
      ["cr-82", 1, "v1 proposal checks"],
    ]);
  });

  it("orders runs of the same time by number", () => {
    const a = checkRun(5, { created_at: 1 });
    const b = checkRun(6, { created_at: 1 });
    expect(allRuns(new Map([[1, [a, b]]])).map((i) => i.run.id)).toEqual([
      "cr-6",
      "cr-5",
    ]);
  });
});

describe("the run of main's direct change", () => {
  const run = checkRun(91, {
    stage: "integration",
    purpose: "integrate_direct",
    version: null,
    base: "r9",
  });

  it("is titled by the direct change and carries no version in its detail", () => {
    expect(runTitle({ run, version: null })).toBe(
      "direct change integration checks on r9",
    );
    expect(runDetail({ run, version: null })).toBe("run cr-91, base r9");
  });

  it("names the version of every other run in its detail", () => {
    expect(runDetail({ run: checkRun(92), version: 3 })).toBe(
      "run cr-92 on v3, base r7",
    );
  });
});

describe("a run read alone that names no version", () => {
  it("names no version in its title or its detail", () => {
    const proposal = checkRun(93, { base: "r9" });
    expect(runTitle({ run: proposal, version: null })).toBe("proposal checks");
    expect(runDetail({ run: proposal, version: null })).toBe(
      "run cr-93, base r9",
    );
    const integration = checkRun(94, {
      stage: "integration",
      purpose: "integrate",
      base: "r9",
    });
    expect(runTitle({ run: integration, version: null })).toBe(
      "integration checks on r9",
    );
  });
});

describe("runTitle", () => {
  it("titles the run of a batch by the batch, whichever member's page shows it", () => {
    const run = checkRun(90, {
      stage: "integration",
      purpose: "integrate",
      version: 3,
      base: "r9",
      batch: "rb-2",
    });
    expect(runTitle({ run, version: 2 })).toBe(
      "batch rb-2 integration checks on r9",
    );
    expect(runTitle({ run: { ...run, batch: null }, version: 3 })).toBe(
      "v3 integration checks on r9",
    );
  });
});

describe("chosenStep", () => {
  const items = allRuns(
    new Map([
      [1, [failedV1]],
      [4, [passedV4]],
    ]),
  );

  it("opens the step the address names, or the opening step of its run", () => {
    expect(chosenStep(items, { run: "cr-83", step: "web" })).toEqual({
      run: "cr-83",
      step: "web",
    });
    expect(chosenStep(items, { run: "cr-83", step: "lint" })).toEqual({
      run: "cr-83",
      step: "setup",
    });
    expect(chosenStep(items, { run: "cr-99" })).toEqual({
      run: "cr-83",
      step: "setup",
    });
  });

  describe("with a run in progress beside an older failed run", () => {
    const running = checkRun(90, {
      state: "running",
      created_at: 900,
      finished_at: null,
      results: [checkResult("setup")],
      running: {
        name: "web",
        position: 1,
        setup: false,
        log: "compiling\n",
        log_bytes: 10,
      },
    });
    const both = allRuns(
      new Map([
        [1, [failedV1]],
        [2, [running]],
      ]),
    );

    it("opens the running step, not the older failed one", () => {
      expect(chosenStep(both, {})).toEqual({ run: "cr-90", step: "web" });
    });

    it("opens the newest running run when two run", () => {
      const older = checkRun(89, {
        state: "running",
        created_at: 800,
        finished_at: null,
        results: [],
        running: {
          name: "docker",
          position: 1,
          setup: false,
          log: "",
          log_bytes: 0,
        },
      });
      const items = allRuns(new Map([[2, [older, running, failedV1]]]));
      expect(chosenStep(items, {})).toEqual({ run: "cr-90", step: "web" });
    });

    it("opens no step while the run in progress has no command yet", () => {
      const waiting = { ...running, results: [], running: null };
      const items = allRuns(
        new Map([
          [1, [failedV1]],
          [2, [waiting]],
        ]),
      );
      expect(chosenStep(items, {})).toBeNull();
      expect(runningItem(items)?.run.id).toBe("cr-90");
      expect(runningItem(allRuns(new Map([[1, [failedV1]]])))).toBeUndefined();
    });

    it("waits on the run the address names, and on none when that run has ended", () => {
      const named = checkRun(89, {
        state: "running",
        created_at: 800,
        finished_at: null,
        results: [],
      });
      const waiting = { ...running, results: [], running: null };
      const items = allRuns(new Map([[2, [named, waiting, failedV1]]]));
      expect(waitingItem(items, {})?.run.id).toBe("cr-90");
      expect(waitingItem(items, { run: "cr-89" })?.run.id).toBe("cr-89");
      expect(waitingItem(items, { run: "cr-82" })).toBeUndefined();
      expect(waitingItem(items, { run: "cr-99" })?.run.id).toBe("cr-90");
    });

    it("still opens what the address names", () => {
      expect(chosenStep(both, { run: "cr-82" })).toEqual({
        run: "cr-82",
        step: "web",
      });
      expect(chosenStep(both, { run: "cr-82", step: "setup" })).toEqual({
        run: "cr-82",
        step: "setup",
      });
      expect(chosenStep(both, { run: "cr-90", step: "setup" })).toEqual({
        run: "cr-90",
        step: "setup",
      });
    });

    it("keeps the run once it has passed, and does not jump to the older failure", () => {
      const ended = allRuns(
        new Map([
          [1, [failedV1]],
          [2, [{ ...running, state: "passed" as const, running: null }]],
        ]),
      );
      expect(chosenStep(ended, {})).toEqual({ run: "cr-90", step: "setup" });
    });

    it("opens the failed step of the run once it has failed", () => {
      const ended = allRuns(
        new Map([
          [1, [failedV1]],
          [
            2,
            [
              {
                ...running,
                state: "failed" as const,
                running: null,
                results: [
                  checkResult("setup"),
                  checkResult("web", { outcome: "failed", exit_code: 1 }),
                ],
              },
            ],
          ],
        ]),
      );
      expect(chosenStep(ended, {})).toEqual({ run: "cr-90", step: "web" });
    });
  });

  it("opens the newer passed run, not an older failed run", () => {
    expect(chosenStep(items, {})).toEqual({ run: "cr-83", step: "setup" });
  });

  it("opens a failed run that no passed run is newer than", () => {
    const failedLater = checkRun(95, {
      state: "failed",
      created_at: 600,
      results: [checkResult("setup", { outcome: "failed", exit_code: 1 })],
    });
    const later = allRuns(
      new Map([
        [1, [failedV1]],
        [4, [passedV4]],
        [5, [failedLater]],
      ]),
    );
    expect(chosenStep(later, {})).toEqual({ run: "cr-95", step: "setup" });
  });

  describe("with a newest run that stopped without a verdict", () => {
    const stopped = checkRun(96, {
      state: "stopped",
      created_at: 700,
      results: [
        checkResult("setup"),
        checkResult("web", { outcome: "not_run" }),
      ],
    });

    it("opens the stopped run when a passed run is newer than the failure", () => {
      const runs = allRuns(
        new Map([
          [1, [failedV1]],
          [4, [passedV4]],
          [5, [stopped]],
        ]),
      );
      expect(chosenStep(runs, {})).toEqual({ run: "cr-96", step: "setup" });
    });

    it("opens the failed run when no passed run is newer than it", () => {
      const passedFirst = checkRun(81, { created_at: 50 });
      const runs = allRuns(
        new Map([
          [1, [passedFirst, failedV1]],
          [5, [stopped]],
        ]),
      );
      expect(chosenStep(runs, {})).toEqual({ run: "cr-82", step: "web" });
    });
  });

  it("opens the newest run's first step when no run failed, and nothing without runs", () => {
    const passed = allRuns(new Map([[4, [passedV4]]]));
    expect(chosenStep(passed, {})).toEqual({ run: "cr-83", step: "setup" });
    expect(chosenStep([], {})).toBeNull();
    expect(openingStep(checkRun(1, { results: [] }))).toBeNull();
  });
});

describe("a running run", () => {
  const running = { name: "web", position: 1, setup: false };
  const live = checkRun(90, {
    state: "running",
    finished_at: null,
    results: [checkResult("setup")],
    running: { ...running, log: "", log_bytes: 0 },
  });

  it("lists the command that runs after the ended ones", () => {
    expect(runSteps(live).map((s) => [s.name, s.result !== null])).toEqual([
      ["setup", true],
      ["web", false],
    ]);
  });

  it("lists no command twice, and none for a run that ended", () => {
    const ended = { ...live, results: [checkResult("web")] };
    expect(runSteps(ended)).toHaveLength(1);
    expect(runSteps({ ...live, state: "passed" })).toHaveLength(1);
    expect(runSteps({ ...live, running: null })).toHaveLength(1);
  });

  it("opens at the running command, else at the one that broke", () => {
    expect(openingStep(live)).toEqual({ run: "cr-90", step: "web" });
    const failed = {
      ...live,
      results: [checkResult("setup", { outcome: "failed" })],
    };
    expect(openingStep(failed)).toEqual({ run: "cr-90", step: "setup" });
  });

  it("stays at the command that just ended until the next one runs", () => {
    const between = {
      ...live,
      running: null,
      results: [checkResult("setup"), checkResult("web")],
    };
    expect(openingStep(between)).toEqual({ run: "cr-90", step: "web" });
    expect(openingStep({ ...between, results: [] })).toBeNull();
  });

  it("opens the command the address names while it runs", () => {
    const items = allRuns(new Map([[4, [live]]]));
    expect(chosenStep(items, { run: "cr-90", step: "web" })).toEqual({
      run: "cr-90",
      step: "web",
    });
  });

  it("takes a running run's own read, and keeps an ended run as listed", () => {
    const listed = allRuns(
      new Map([[4, [{ ...live, results: [], running: null }, passedV4]]]),
    );
    const shown = withLiveRuns(
      listed,
      new Map([
        ["cr-90", live],
        ["cr-83", live],
      ]),
    );
    expect(
      shown.map((i) => [i.run.id, i.version, i.run.results.length]),
    ).toEqual([
      ["cr-90", 4, 1],
      ["cr-83", 4, 2],
    ]);
    expect(withLiveRuns(listed, new Map())).toEqual(listed);
  });
});

describe("log lines", () => {
  it("numbers the lines and marks the errors", () => {
    const lines = logLines(
      "Checked 279 files.\nError: ENOTEMPTY\n46 passed, 0 failed\n ERR_PNPM_RECURSIVE_RUN_FIRST_FAIL\n\n",
    );
    expect(lines).toEqual([
      { n: 1, text: "Checked 279 files.", error: false },
      { n: 2, text: "Error: ENOTEMPTY", error: true },
      { n: 3, text: "46 passed, 0 failed", error: false },
      { n: 4, text: " ERR_PNPM_RECURSIVE_RUN_FIRST_FAIL", error: true },
    ]);
    expect(firstError(lines)).toBe(2);
    expect(firstError(lines.slice(0, 1))).toBeNull();
    expect(logLines("\n")).toEqual([]);
  });

  it("reads the usual failure words", () => {
    expect(isErrorLine("thread 'x' panicked at src/a.rs")).toBe(true);
    expect(isErrorLine("✕ renders the board")).toBe(true);
    expect(isErrorLine("test result: FAILED. 1 passed")).toBe(true);
    expect(isErrorLine("no errors found")).toBe(false);
    expect(isErrorLine("compiling errorless")).toBe(false);
  });
});

describe("stepMeta", () => {
  it("says how a step ended in a few words", () => {
    expect(stepMeta(checkResult("a"))).toBe("1.2 s");
    expect(stepMeta(checkResult("a", { duration_ms: 290 }))).toBe("290 ms");
    expect(
      stepMeta(checkResult("a", { outcome: "failed", exit_code: 2 })),
    ).toBe("exit 2 · 1.2 s");
    expect(
      stepMeta(checkResult("a", { outcome: "failed", exit_code: null })),
    ).toBe("1.2 s");
    expect(stepMeta(checkResult("a", { outcome: "timed_out" }))).toBe(
      "timed out · 1.2 s",
    );
    expect(stepMeta(checkResult("a", { outcome: "skipped" }))).toBe("skipped");
    expect(stepMeta(checkResult("a", { outcome: "not_run" }))).toBe("not run");
  });
});
