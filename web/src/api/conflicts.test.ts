import { afterEach, describe, expect, it, vi } from "vitest";
import { errorReply, stubFetch } from "../test/stubFetch";
import { getConflictReport } from "./conflicts";
import { isApiError } from "./errors";

afterEach(() => {
  vi.unstubAllGlobals();
});

const EMPTY = {
  conflicts: 0,
  proposals: 0,
  touched: 0,
  paths: [],
  conflict_only_versions: 0,
  wait_ms: null,
  live: [],
  more_live: 0,
};

describe("the conflict report route", () => {
  it("reads the report of the project", async () => {
    const calls = stubFetch({
      "GET /api/v1/projects/demo/conflicts": { body: EMPTY },
    });
    expect(await getConflictReport("demo")).toEqual(EMPTY);
    expect(calls.map((call) => `${call.method} ${call.path}`)).toEqual([
      "GET /api/v1/projects/demo/conflicts",
    ]);
  });

  it("rejects with the daemon's code", async () => {
    stubFetch({
      "GET /api/v1/projects/demo/conflicts": errorReply(
        404,
        "project_not_found",
      ),
    });
    await expect(getConflictReport("demo")).rejects.toSatisfy(
      (error: unknown) => isApiError(error, "project_not_found"),
    );
  });
});
