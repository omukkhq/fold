import { beforeEach, describe, expect, it, vi } from "vitest";
import { daemon, ok } from "@/test/daemon";
import {
  getCheckLog,
  nextFrom,
  type CheckLogLines,
  type LogRead,
} from "./checkLog";

vi.mock("./client", async () => {
  const { daemon } = await import("@/test/daemon");
  return { api: daemon.api };
});

const read: LogRead = { check: "test", from: 1, to: null, pattern: null };

function page(
  numbers: number[],
  fields: Partial<CheckLogLines> = {},
): CheckLogLines {
  return {
    name: "test",
    position: 0,
    setup: false,
    lines: numbers.map((number) => ({
      number,
      text: `line ${String(number)}`,
    })),
    matches: null,
    more: false,
    total_lines: 500,
    whole: true,
    ...fields,
  };
}

describe("getCheckLog", () => {
  beforeEach(() => {
    daemon.reset();
  });

  it("asks for the command and the first line only when the end and the text are open", async () => {
    daemon.on(
      "GET /api/v1/projects/:slug/check-runs/:id",
      ok({ log_lines: page([1]) }),
    );
    await expect(getCheckLog("demo", "cr-4", read)).resolves.toEqual(page([1]));
    expect(daemon.calls.map((c) => c.path)).toEqual([
      "/api/v1/projects/demo/check-runs/cr-4?check=test&from=1",
    ]);
  });

  it("sends the last line and the text of a bounded search", async () => {
    daemon.on(
      "GET /api/v1/projects/:slug/check-runs/:id",
      ok({ log_lines: page([7]) }),
    );
    await getCheckLog("demo", "cr-4", {
      check: "test",
      from: 5,
      to: 9,
      pattern: "a b",
    });
    expect(daemon.calls[0]?.path).toBe(
      "/api/v1/projects/demo/check-runs/cr-4?check=test&from=5&to=9&pattern=a%20b",
    );
  });

  it("fails when the answer has no lines", async () => {
    daemon.on("GET /api/v1/projects/:slug/check-runs/:id", ok({}));
    await expect(getCheckLog("demo", "cr-4", read)).rejects.toMatchObject({
      code: "daemon_unavailable",
    });
  });
});

describe("nextFrom", () => {
  it("reads a plain log on to its last line, whatever `more` says", () => {
    expect(nextFrom(page([199, 200]), read)).toBe(201);
    expect(nextFrom(page([499, 500]), read)).toBeUndefined();
  });

  it("stops a range at its last line, or at the end of a shorter log", () => {
    const range = { ...read, to: 300 };
    expect(nextFrom(page([200], { more: true }), range)).toBe(201);
    expect(nextFrom(page([300]), range)).toBeUndefined();
    expect(
      nextFrom(page([40], { total_lines: 40 }), { ...read, to: 300 }),
    ).toBeUndefined();
  });

  it("reads more matches only while the daemon says there are more", () => {
    const search = { ...read, pattern: "x" };
    expect(nextFrom(page([3, 9], { more: true }), search)).toBe(10);
    expect(nextFrom(page([3, 9]), search)).toBeUndefined();
  });

  it("ends on an empty page", () => {
    expect(nextFrom(page([], { more: true }), read)).toBeUndefined();
  });
});
