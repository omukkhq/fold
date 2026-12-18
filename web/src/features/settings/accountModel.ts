import { apiErrorCode } from "@/api/errors";
import type {
  AccountProvider,
  ProviderAccount,
  WorkerList,
  WorkerRuntime,
} from "@/api/workers";
import { failureText } from "@/format/failure";
import type { Failure } from "../workers/startLead";

/** The reserved account that stands for Claude Code's own login, which the daemon lists first when the host has that login. */
export const DEFAULT_ACCOUNT = "default";

export const runtimeNames: Record<WorkerRuntime, string> = {
  claude: "Claude Code",
  omp: "omp",
};

export const providerNames: Record<AccountProvider, string> = {
  anthropic: "Anthropic",
  openai: "OpenAI",
};

/** The daemon pairs each runtime with the provider whose selected account its launches use. */
export function providerOf(
  workers: Pick<WorkerList, "runtimes">,
  runtime: WorkerRuntime,
): AccountProvider | null {
  return (
    workers.runtimes.find((entry) => entry.runtime === runtime)?.provider ??
    null
  );
}

/** The providers that some runtime uses, in the daemon's order. */
export function providers(
  workers: Pick<WorkerList, "runtimes">,
): AccountProvider[] {
  return [...new Set(workers.runtimes.map((entry) => entry.provider))];
}

/** The runtimes whose launches use the provider's selected account. */
export function runtimesOf(
  workers: Pick<WorkerList, "runtimes">,
  provider: AccountProvider,
): WorkerRuntime[] {
  return workers.runtimes
    .filter((entry) => entry.provider === provider)
    .map((entry) => entry.runtime);
}

/** Never substitute one provider's login for another's, or for an unreadable config. */
export function projectAccount(
  workers: WorkerList,
  provider: AccountProvider | null,
): ProviderAccount | null {
  if (workers.limits === null || provider === null) return null;
  return provider === "openai" ? workers.openai_account : workers.account;
}

/** The selection that a launch on `runtime` takes. */
export function runtimeAccount(
  workers: WorkerList,
  runtime: WorkerRuntime,
): ProviderAccount | null {
  return projectAccount(workers, providerOf(workers, runtime));
}

/** The providers whose workers wait for a login or a usage limit, which a switch of that provider's account can end. */
export function waitingProviders(workers: WorkerList): Set<AccountProvider> {
  const waiting = new Set<AccountProvider>();
  for (const worker of workers.workers) {
    if (worker.waits_for !== "login" && worker.waits_for !== "usage_limit")
      continue;
    const provider = providerOf(
      workers,
      worker.route?.runtime ?? worker.planned_runtime,
    );
    if (provider) waiting.add(provider);
  }
  return waiting;
}

export interface AccountOption {
  value: string;
  label: string;
}

/** Keep the displayed name even if a host change removed it from the available choices. */
export function accountOptions(
  view: ProviderAccount,
  shown = view.account ?? "",
): AccountOption[] {
  const options = view.accounts.map((name) => ({ value: name, label: name }));
  if (!shown) {
    options.unshift({ value: "", label: "Not selected" });
  } else if (!view.accounts.includes(shown)) {
    options.push({
      value: shown,
      label: shown === view.account ? `${shown} (unavailable)` : shown,
    });
  }
  return options;
}

/** The select's value: the choice under way while one is saved, else the project's account. `pending` is `undefined` when no choice is under way. */
export function shownValue(
  view: ProviderAccount,
  pending: string | undefined,
): string {
  return pending ?? view.account ?? "";
}

/** The note under the select: while a choice is saved, what a change does, or how to add a first account of your own. */
export function accountHint(
  view: ProviderAccount,
  pending: boolean,
  provider: AccountProvider = "anthropic",
): string {
  if (pending) {
    return "Saving…";
  }
  if (provider === "openai") {
    if (!view.account || !view.accounts.includes(view.account)) {
      const problem = view.account ? `${view.account} is unavailable. ` : "";
      return `${problem}Choose a named OpenAI login. To connect one, run fld account login <name> --provider openai on the host, then refresh.`;
    }
    return "Changing it can start a fresh session for the same assignment. Selection does not confirm remaining quota.";
  }
  const account = view.account ?? DEFAULT_ACCOUNT;
  if (!view.accounts.includes(account)) {
    return account === DEFAULT_ACCOUNT
      ? "The default login is unavailable. Run claude auth login on the host, or choose another account."
      : `${account} is unavailable. Check fld account list on the host. Choose another account or run fld account login <new-name> on Linux, then refresh and select the new name.`;
  }
  if (view.accounts.every((name) => name === DEFAULT_ACCOUNT)) {
    return "Only the default Claude Code login is available. To add a separate sign-in on Linux, run fld account login <name> on the host.";
  }
  return "A worker can finish its turn on the previous account. A switch can start a new session with the same assignment. A project pause stays in effect.";
}

/** A refused choice, worded for its code. */
export function accountFailure(
  error: unknown,
  provider: AccountProvider = "anthropic",
): Failure {
  const code = apiErrorCode(error);
  switch (code) {
    case null:
      return {
        code,
        text: "No response from the daemon. Check the selected account before you try again.",
      };
    case "stale_version":
      return {
        code,
        text: "The selection changed. Review the current account before choosing again.",
      };
    case "account_not_found":
      return {
        code,
        text: `That account is unavailable. Check fld account list${provider === "openai" ? " --provider openai" : ""} on the host and choose an available account in Settings.`,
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
