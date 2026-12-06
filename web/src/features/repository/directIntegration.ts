import type { components } from "@/api/schema";

export type DirectIntegration = components["schemas"]["DirectIntegrationView"];

/** What the group says of main's direct change. `warn` is true only while the change waits for a person. `chip` is the label beside the title, `status` the words after `a direct change on main` in the detail line, and `checkRun` the run that the `running` and `failed` states name. */
export interface DirectIntegrationText {
  warn: boolean;
  chip: string;
  status: string | null;
  checkRun: string | null;
}

const FAILED: Record<
  components["schemas"]["DirectIntegrationFailure"],
  Omit<DirectIntegrationText, "checkRun">
> = {
  checks_failed: {
    warn: false,
    chip: "checks failed",
    status: "waits for the main agent",
  },
};

const WAITING: DirectIntegrationText = {
  warn: true,
  chip: "waits for the user's OK",
  status: "not submitted yet",
  checkRun: null,
};

/** The text of main's direct change by its integration state. A change with no stored check run and no queued submit waits for the user's OK. A queued change, or one whose checks run or failed, has the user's OK, so no gold marks it; a failed run waits for the main agent. The switch names every state, so a state it lacks fails the type check. */
export function directIntegrationText(
  state: DirectIntegration | null,
): DirectIntegrationText {
  if (state === null) return WAITING;
  switch (state.state) {
    case "none":
      return WAITING;
    case "queued":
      return {
        warn: false,
        chip: "approved, waits for its integration turn",
        status: null,
        checkRun: null,
      };
    case "running":
      return {
        warn: false,
        chip: "integrating, checks run",
        status: null,
        checkRun: state.check_run,
      };
    case "failed":
      return { ...FAILED[state.reason], checkRun: state.check_run };
  }
}
