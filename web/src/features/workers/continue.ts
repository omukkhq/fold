import { apiErrorCode } from "@/api/errors";
import { failureText } from "@/format/failure";
import type { Failure } from "./startLead";

/** A refused continue, worded for its code. */
export function continueFailure(error: unknown): Failure {
  const code = apiErrorCode(error);
  switch (code) {
    case "invalid_request":
      return {
        code,
        text: "The worker did not stop at a spend limit. Restart it in a new session if it still needs one.",
      };
    case "worker_busy":
      return {
        code,
        text: "The worker works on a turn now, or changed while fold continued it. Look at its state, then try again.",
      };
    case "project_paused":
      return {
        code,
        text: "The agents of this project are paused. Resume them first, then continue the worker.",
      };
    case "worker_limit_reached":
      return {
        code,
        text: "fold runs as many workers as the project allows. Stop one first, or ask the main agent to raise the limit.",
      };
    case "worker_process_not_found":
      return { code, text: "fold runs no process for this worker." };
    default:
      return { code, text: failureText(error) };
  }
}
