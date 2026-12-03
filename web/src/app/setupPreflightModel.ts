import { apiErrorCode, apiErrorReason } from "@/api/errors";
import type { NeedsYouItem } from "@/api/workers";
import { failureText } from "@/format/failure";
import type { Failure } from "@/features/workers/startLead";

export type SetupAction = "run_setup_again" | "let_starts_continue";

/** What the line of a failed setup preflight shows under its words. */
export interface SetupView {
  /** The end of the setup's log; null when the daemon has no output to show. */
  log: string | null;
  /** The actions the daemon lists for the item, in its order. */
  actions: readonly SetupAction[];
}

export interface SetupButton {
  action: SetupAction;
  label: string;
  pendingLabel: string;
}

const BUTTONS: Readonly<Record<SetupAction, Omit<SetupButton, "action">>> = {
  run_setup_again: {
    label: "Run setup again",
    pendingLabel: "Starting the setup…",
  },
  let_starts_continue: {
    label: "Let starts continue",
    pendingLabel: "Letting starts continue…",
  },
};

export function setupView(
  item: Pick<NeedsYouItem, "log" | "actions">,
): SetupView {
  const log = item.log ?? "";
  return {
    log: log.trim() === "" ? null : log,
    actions: item.actions.flatMap(({ action }) =>
      action === "run_setup_again" || action === "let_starts_continue"
        ? [action]
        : [],
    ),
  };
}

/** The buttons of the line. Both routes need a named human, so a browser that names none gets no button. */
export function setupButtons(
  actions: readonly SetupAction[],
  human: string | null,
): SetupButton[] {
  return human === null
    ? []
    : actions.map((action) => ({ action, ...BUTTONS[action] }));
}

/** What the daemon did, once it accepted the action. A run only starts here: its result changes the item. */
export function setupDone(action: SetupAction, revision: string): string {
  return action === "run_setup_again"
    ? `fold started the setup of main ${revision} again. A pass ends this item.`
    : `Task workers can start although the setup of main ${revision} failed.`;
}

const REFUSED_REQUESTS: Readonly<Record<string, string>> = {
  no_setup:
    "`fold-checks.toml` on main has no valid `[setup]`, so fold has nothing to run.",
  no_failed_preflight:
    "The newest setup run did not fail, or a person already let the starts continue.",
};

/** A refused action, worded for its code. */
export function setupFailure(error: unknown): Failure {
  const code = apiErrorCode(error);
  switch (code) {
    case "setup_preflight_running":
      return {
        code,
        text: "The setup runs now. Wait for its result.",
      };
    case "invalid_request":
      return {
        code,
        text:
          REFUSED_REQUESTS[apiErrorReason(error) ?? ""] ?? failureText(error),
      };
    default:
      return { code, text: failureText(error) };
  }
}
