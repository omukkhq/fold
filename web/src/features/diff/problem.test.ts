import { describe, expect, it } from "vitest";
import { ApiError } from "@/api/errors";
import {
  COMPARISON_MISSING,
  diffProblem,
  isComparisonMissing,
} from "./problem";

describe("diffProblem", () => {
  it.each(["revision_not_found", "workspace_not_found", "not_found"])(
    "reads %s as a missing state",
    (code) => {
      expect(diffProblem(new ApiError(code, ""))).toBe("missing");
    },
  );

  it("reads a checkpoint without a recorded base by the code and the reason", () => {
    const error = new ApiError("invalid_request", "any words", {
      reason: "no_recorded_base",
    });
    expect(diffProblem(error)).toBe("no_recorded_base");
  });

  it("leaves other failures as load errors", () => {
    expect(diffProblem(new ApiError("invalid_request", "", {}))).toBeNull();
    expect(
      diffProblem(
        new ApiError("invalid_request", "", { reason: "from_required" }),
      ),
    ).toBeNull();
    expect(diffProblem(new ApiError("path_not_in_comparison", ""))).toBeNull();
    expect(diffProblem(new Error("not_found"))).toBeNull();
  });
});

describe("isComparisonMissing", () => {
  it("accepts only the data of the missing comparison", () => {
    expect(isComparisonMissing(COMPARISON_MISSING)).toBe(true);
    expect(isComparisonMissing(undefined)).toBe(false);
    expect(isComparisonMissing({ project: "missing" })).toBe(false);
    expect(isComparisonMissing("diff")).toBe(false);
  });
});
