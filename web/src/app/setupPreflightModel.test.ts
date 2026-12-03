import { describe, expect, it } from "vitest";
import { ApiError } from "@/api/errors";
import {
  setupButtons,
  setupDone,
  setupFailure,
  setupView,
} from "./setupPreflightModel";

describe("setupView", () => {
  it("keeps the log's end and the setup actions in the daemon's order, and leaves out an action of another kind", () => {
    expect(
      setupView({
        log: "$ make setup\nerror: .env not found\n",
        actions: [
          { action: "let_starts_continue" },
          { action: "pause" },
          { action: "run_setup_again" },
        ],
      }),
    ).toEqual({
      log: "$ make setup\nerror: .env not found\n",
      actions: ["let_starts_continue", "run_setup_again"],
    });
  });

  it("has no log when the item has none or only blank lines", () => {
    for (const log of [undefined, null, "", " \n\n"]) {
      expect(setupView({ log, actions: [] })).toEqual({
        log: null,
        actions: [],
      });
    }
  });
});

describe("setupButtons", () => {
  it("labels each listed action, idle and pending", () => {
    expect(
      setupButtons(["run_setup_again", "let_starts_continue"], "tanim"),
    ).toEqual([
      {
        action: "run_setup_again",
        label: "Run setup again",
        pendingLabel: "Starting the setup…",
      },
      {
        action: "let_starts_continue",
        label: "Let starts continue",
        pendingLabel: "Letting starts continue…",
      },
    ]);
  });

  it("gives no button to a browser that names no person, or without an action", () => {
    expect(setupButtons(["run_setup_again"], null)).toEqual([]);
    expect(setupButtons([], "tanim")).toEqual([]);
  });
});

describe("setupDone", () => {
  it("says what the daemon accepted, on which revision of main", () => {
    expect(setupDone("run_setup_again", "r12")).toBe(
      "fold started the setup of main r12 again. A pass ends this item.",
    );
    expect(setupDone("let_starts_continue", "r12")).toBe(
      "Task workers can start although the setup of main r12 failed.",
    );
  });
});

describe("setupFailure", () => {
  const refused = (code: string, reason?: string) =>
    setupFailure(
      new ApiError(code, "", reason === undefined ? {} : { reason }),
    );

  it("words each refusal by its code and reason, never by the message", () => {
    for (const [code, reason, text] of [
      ["setup_preflight_running", undefined, "The setup runs now"],
      ["invalid_request", "no_setup", "no valid `[setup]`"],
      ["invalid_request", "no_failed_preflight", "did not fail"],
      ["invalid_request", "another", "refused the request as written"],
      ["invalid_request", undefined, "refused the request as written"],
      ["human_required", undefined, "signed-in human"],
      ["human_name_required", undefined, "Tell fold your name"],
    ] as const) {
      const failure = refused(code, reason);
      expect(failure.code).toBe(code);
      expect(failure.text).toContain(text);
    }
  });

  it("says that a request without an answer did not reach the daemon", () => {
    expect(setupFailure(new TypeError("fetch failed"))).toEqual({
      code: null,
      text: "The request did not reach the daemon. Try again.",
    });
  });
});
