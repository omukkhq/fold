import { apiErrorCode } from "@/api/errors";
import type {
  AccountProvider,
  ProviderAccount,
  WorkerList,
  WorkerRuntime,
} from "@/api/workers";
import { failureText } from "@/format/failure";
import type { Failure } from "../workers/startLead";

/** The reserved account that stands for the own login of whichever harness a role runs on. */
export const DEFAULT_ACCOUNT = "default";

/** The provider of every Claude Code role and of the project's `account`. */
export const ANTHROPIC = "anthropic";

export const runtimeNames: Record<WorkerRuntime, string> = {
  claude: "Claude Code",
  omp: "omp",
};

const knownProviders: Readonly<Record<string, string>> = {
  anthropic: "Anthropic",
  openai: "OpenAI",
  "openai-codex": "OpenAI Codex",
};

/** A provider's display name; a provider fold has no name for shows omp's id. */
export function providerName(provider: AccountProvider): string {
  return knownProviders[provider] ?? provider;
}

/** The provider whose account a launch of `model` on `runtime` uses: the daemon names it for Claude Code, and an omp model names it before its first `/`. */
export function providerOf(
  workers: Pick<WorkerList, "runtimes">,
  runtime: WorkerRuntime,
  model: string | null | undefined,
): AccountProvider | null {
  const fixed = workers.runtimes.find(
    (entry) => entry.runtime === runtime,
  )?.provider;
  if (fixed) return fixed;
  const slash = model?.indexOf("/") ?? -1;
  return model && slash > 0 ? model.slice(0, slash) : null;
}

/** The providers the project or the host names, in the daemon's order. */
export function providers(
  workers: Pick<WorkerList, "providers">,
): AccountProvider[] {
  return workers.providers.map((entry) => entry.provider);
}

/** Never substitute one provider's login for another's, or for an unreadable config. */
export function projectAccount(
  workers: WorkerList,
  provider: AccountProvider | null,
): ProviderAccount | null {
  if (workers.limits === null || provider === null) return null;
  return workers.providers.find((entry) => entry.provider === provider) ?? null;
}

/** The runtimes of the roles whose model goes to the provider. */
export function runtimesOf(
  workers: WorkerList,
  provider: AccountProvider,
): WorkerRuntime[] {
  return projectAccount(workers, provider)?.runtimes ?? [];
}

/** The selection that a launch of `model` on `runtime` takes. */
export function roleAccount(
  workers: WorkerList,
  runtime: WorkerRuntime,
  model: string | null | undefined,
): ProviderAccount | null {
  return projectAccount(workers, providerOf(workers, runtime, model));
}

/** The login a role on `runtime` runs on with the provider's `account`: `default` is the harness's own login. */
export function loginUsed(runtime: WorkerRuntime, account: string): string {
  if (account !== DEFAULT_ACCOUNT) return account;
  return runtime === "claude" ? "Claude Code's own login" : "omp's own login";
}

/** The providers whose workers wait for a login or a usage limit, which a switch of that provider's account can end. */
export function waitingProviders(workers: WorkerList): Set<AccountProvider> {
  const waiting = new Set<AccountProvider>();
  for (const worker of workers.workers) {
    if (worker.waits_for !== "login" && worker.waits_for !== "usage_limit")
      continue;
    const provider = worker.route
      ? providerOf(workers, worker.route.runtime, worker.route.model)
      : providerOf(workers, worker.planned_runtime, worker.planned_model);
    if (provider) waiting.add(provider);
  }
  return waiting;
}

export interface AccountOption {
  value: string;
  label: string;
}

/** Keep the displayed name even if a host change removed it from the available choices. A provider with logins of both harnesses names each login's harness. */
export function accountOptions(
  view: ProviderAccount,
  shown = view.account,
): AccountOption[] {
  const harnesses = new Set(
    view.choices.flatMap((choice) => (choice.runtime ? [choice.runtime] : [])),
  );
  const options = view.accounts.map((name) => {
    const harness = view.choices.find(
      (choice) => choice.name === name,
    )?.runtime;
    return {
      value: name,
      label:
        harness && harnesses.size > 1
          ? `${name} (${runtimeNames[harness]} login)`
          : name,
    };
  });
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
  view: ProviderAccount,
  pending: string | undefined,
): string {
  return pending ?? view.account;
}

/** The host command that adds a login of `provider` for omp. */
function ompLogin(provider: AccountProvider): string {
  return `fld account login <name> --provider ${provider} --runtime omp`;
}

/** The note under the select: while a choice is saved, what a change does, or how to add a first login of your own. */
export function accountHint(
  view: ProviderAccount,
  pending: boolean,
  provider: AccountProvider = ANTHROPIC,
): string {
  if (pending) {
    return "Saving…";
  }
  const account = view.account;
  const unusable = view.choices.find(
    (choice) => choice.name === account && !choice.usable,
  );
  if (unusable) {
    return `${account} is a login of ${unusable.runtime ? runtimeNames[unusable.runtime] : "another harness"}, which not every role on ${providerName(provider)} can use. Choose default or a login of the roles' harness.`;
  }
  if (provider !== ANTHROPIC) {
    if (!view.accounts.includes(account)) {
      return `${account} is unavailable. Choose default for omp's own login, or run ${ompLogin(provider)} on the host, then refresh.`;
    }
    return `default is omp's own login for ${providerName(provider)}. To add a separate login, run ${ompLogin(provider)} on the host. Changing it can start a fresh session for the same assignment.`;
  }
  if (!view.accounts.includes(account)) {
    return account === DEFAULT_ACCOUNT
      ? "The default login is unavailable. Run claude auth login on the host, or choose another account."
      : `${account} is unavailable. Check fld account list on the host. Choose another account or run fld account login <new-name> on Linux, then refresh and select the new name.`;
  }
  if (view.accounts.every((name) => name === DEFAULT_ACCOUNT)) {
    return "Only the default login is available: Claude Code's own login for Claude Code roles, omp's own login for omp roles. To add a separate sign-in on Linux, run fld account login <name> on the host.";
  }
  return "A worker can finish its turn on the previous account. A switch can start a new session with the same assignment. A project pause stays in effect.";
}

/** A refused choice, worded for its code. */
export function accountFailure(
  error: unknown,
  provider: AccountProvider = ANTHROPIC,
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
        text: `That account is unavailable. Check fld account list${provider === ANTHROPIC ? "" : ` --provider ${provider}`} on the host and choose an available account in Settings.`,
      };
    case "account_runtime_mismatch":
      return {
        code,
        text: `That login belongs to another harness than a role on ${providerName(provider)}. Choose default or a login of that role's harness.`,
      };
    case "omp_model_not_listed":
      return {
        code,
        text: "omp lists no such model for the selected login. Choose a model that omp lists, or select the login that holds it.",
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
