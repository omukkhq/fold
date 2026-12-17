import { apiErrorCode } from "@/api/errors";
import type { ProjectAccount, WorkerList } from "@/api/workers";
import { failureText } from "@/format/failure";
import type { Failure } from "../workers/startLead";

/** The reserved account that stands for Claude Code's own login, which the daemon lists first when the host has that login. */
export const DEFAULT_ACCOUNT = "default";

/** When the config cannot be read, the daemon returns no limits and uses a fallback account name, not a selection. */
export function projectAccount(workers: WorkerList): ProjectAccount | null {
  return workers.limits === null ? null : workers.account;
}

export interface AccountOption {
  value: string;
  label: string;
}

/** Keep the displayed name even if a host change removed it from the available choices. */
export function accountOptions(
  view: ProjectAccount,
  shown = view.account,
): AccountOption[] {
  const options = view.accounts.map((name) => ({ value: name, label: name }));
  if (!view.accounts.includes(shown)) {
    options.push({
      value: shown,
      label: shown === view.account ? `${shown} (unavailable)` : shown,
    });
  }
  return options;
}

/** The select's value: the choice under way while one is saved, else the project's account. `pending` is `undefined` when no choice is under way. */
export function shownValue(
  view: ProjectAccount,
  pending: string | undefined,
): string {
  return pending ?? view.account;
}

/** The note under the select: while a choice is saved, what a change does, or how to add a first account of your own. */
export function accountHint(view: ProjectAccount, pending: boolean): string {
  if (pending) {
    return "Saving…";
  }
  if (!view.accounts.includes(view.account)) {
    return view.account === DEFAULT_ACCOUNT
      ? "The default login is unavailable. Run claude auth login on the host, or choose another account."
      : `${view.account} is unavailable. Check fld account list on the host. Choose another account or run fld account login <new-name> on Linux, then refresh and select the new name.`;
  }
  if (view.accounts.every((name) => name === DEFAULT_ACCOUNT)) {
    return "Only the default Claude Code login is available. To add a separate sign-in on Linux, run fld account login <name> on the host.";
  }
  return "A worker can finish its turn on the previous account. A switch can start a new session with the same assignment. A project pause stays in effect.";
}

/** A refused choice, worded for its code. */
export function accountFailure(error: unknown): Failure {
  const code = apiErrorCode(error);
  switch (code) {
    case null:
      return {
        code,
        text: "No response from the daemon. Check the selected account before you try again.",
      };
    case "account_not_found":
      return {
        code,
        text: "That account is unavailable. Check fld account list on the host and choose an available account in Settings.",
      };
    case "invalid_account_name":
      return { code, text: "The daemon refused the account's name." };
    case "invalid_config":
      return {
        code,
        text: "The project's .fold/config.toml is not valid. Fix it, then choose the account again.",
      };
    case "accounts_io":
      return {
        code,
        text: "fold could not read the host's accounts. Check the accounts folder in fold's data folder.",
      };
    case "human_required":
      return { code, text: "Only a signed-in person chooses the account." };
    default:
      return { code, text: failureText(error) };
  }
}
