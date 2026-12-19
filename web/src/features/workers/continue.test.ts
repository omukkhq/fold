import { describe, expect, it } from "vitest";
import { ApiError } from "@/api/errors";
import { continueFailure } from "./continue";

function refusal(code: string): ApiError {
  return new ApiError(code, `refused: ${code}`);
}

describe("continueFailure", () => {
  it("words each refusal by its code", () => {
    expect(continueFailure(refusal("invalid_request")).text).toContain(
      "did not stop at a spend limit",
    );
    expect(continueFailure(refusal("worker_busy")).text).toContain(
      "works on a turn now",
    );
    expect(continueFailure(refusal("project_paused")).text).toContain(
      "Resume them first",
    );
    expect(continueFailure(refusal("worker_limit_reached")).text).toContain(
      "Stop one first",
    );
    expect(continueFailure(refusal("worker_process_not_found")).text).toBe(
      "fold runs no process for this worker.",
    );
    expect(continueFailure(refusal("internal_error")).code).toBe(
      "internal_error",
    );
  });
});
