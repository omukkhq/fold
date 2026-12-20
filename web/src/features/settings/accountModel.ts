import { apiErrorCode } from "@/api/errors";
import type {
  AccountProvider,
  AccountSwitch,
  ChoiceLogin,
  ProviderAccount,
  SwitchOutcome,
  VerifiedLogin,
  VerifyLoginBody,
  WorkerList,
  WorkerRuntime,
} from "@/api/workers";
import type { ChipTone } from "@/components/badge/chips";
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

/** The login a role on `runtime` runs on with the provider's `account`: `default` is the harness's own login, and a named account gives each harness its own login of it. */
export function loginUsed(runtime: WorkerRuntime, account: string): string {
  if (account !== DEFAULT_ACCOUNT)
    return `${account} (${runtimeNames[runtime]})`;
  return runtime === "claude" ? "Claude Code's own login" : "omp's own login";
}

/** The host command that adds the login of `runtime` to the account `account` of `provider`. */
export function addLogin(
  account: string,
  runtime: WorkerRuntime,
  provider: AccountProvider,
): string {
  return runtime === "claude"
    ? `fld account login ${account}`
    : `fld account login ${account} --provider ${provider} --runtime omp`;
}

/** The logins an account holds, in words: "Claude Code login", "omp login" or both. */
function loginsLabel(runtimes: readonly WorkerRuntime[]): string {
  const names = runtimes.map((runtime) => runtimeNames[runtime]);
  return `${names.join(" and ")} ${names.length > 1 ? "logins" : "login"}`;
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

/** Keep the displayed name even if a host change removed it from the available choices. While the provider's accounts hold different logins, each names the logins it holds. */
export function accountOptions(
  view: ProviderAccount,
  shown = view.account,
): AccountOption[] {
  const kinds = new Set(
    view.choices
      .filter((choice) => choice.runtimes.length > 0)
      .map((choice) => choice.runtimes.join(" ")),
  );
  const options = view.accounts.map((name) => {
    const runtimes =
      view.choices.find((choice) => choice.name === name)?.runtimes ?? [];
    return {
      value: name,
      label:
        runtimes.length > 0 && kinds.size > 1
          ? `${name} (${loginsLabel(runtimes)})`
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
  const missing = unusable
    ? view.runtimes.find((runtime) => !unusable.runtimes.includes(runtime))
    : undefined;
  if (unusable && missing) {
    return `${account} has no ${runtimeNames[missing]} login, which a role on ${providerName(provider)} runs on. Add one with ${addLogin(account, missing, provider)} on the host, or choose default.`;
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
        text: `That account has no login of the harness that a role on ${providerName(provider)} runs on. Add that login on the host, or choose default.`,
      };
    case "omp_model_not_listed":
      return {
        code,
        text: "omp lists no such model for the selected login. Choose a model that omp lists, or select the login that holds it.",
      };
    case "invalid_account_name":
      return { code, text: "The daemon refused the account's name." };
    case "account_disabled":
      return {
        code,
        text: "The host disabled that login. Choose another login, or ask the host operator to run fld account enable after a check.",
      };
    case "account_draining":
      return {
        code,
        text: "The host drains that login, so nothing new starts on it. Choose another login.",
      };
    case "account_token_rejected":
      return {
        code,
        text: "The provider refused the login. Sign in again on the host, or give it a new token, then verify it again.",
      };
    case "paid_check_unconfirmed":
      return {
        code,
        text: "The check of a Claude Code login is a paid turn. Confirm it to verify the login.",
      };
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

/** The outcome of one agent, in words. */
export const outcomeNames: Record<SwitchOutcome, string> = {
  pending: "Pending",
  applied: "Moved",
  failed: "Failed",
};

const resultNames: Record<AccountSwitch["result"], string> = {
  pending: "Pending",
  applied: "Applied",
  partially_applied: "Partially applied",
  failed: "Failed",
};

/** What the provider's latest saved selection achieved: the result's name and the agents whose latest launch bound the selection, out of those it concerns. Null without a saved selection in force. */
export function switchSummary(view: ProviderAccount): string | null {
  const change = view.switch;
  if (!change) return null;
  const total = change.agents.length;
  if (total === 0)
    return `${resultNames[change.result]} · no managed agent uses ${providerName(view.provider)}`;
  const count = (outcome: SwitchOutcome) =>
    change.agents.filter((agent) => agent.outcome === outcome).length;
  const parts = [
    `${String(count("applied"))} of ${String(total)} moved to ${view.account}`,
  ];
  if (count("pending") > 0)
    parts.push(`${String(count("pending"))} at the next safe boundary`);
  if (count("failed") > 0) parts.push(`${String(count("failed"))} failed`);
  return `${resultNames[change.result]} · ${parts.join(" · ")}`;
}

/** The progress of the provider's latest selection while it is pending, partly applied or failed; null without one or once it is applied. */
export function switchProgress(view: ProviderAccount): string | null {
  if (!view.switch || view.switch.result === "applied") return null;
  return switchSummary(view);
}

/** The agents a retry starts again: only those that failed after the selection. */
export function retryTargets(view: ProviderAccount): string[] {
  return (view.switch?.agents ?? [])
    .filter((agent) => agent.outcome === "failed")
    .map((agent) => agent.name);
}

/** The login Switch back selects: the one the latest saved selection replaced, while it is still a usable choice and not the current one. */
export function switchBackTarget(view: ProviderAccount): string | null {
  const previous = view.switch?.previous ?? null;
  if (previous === null || previous === view.account) return null;
  return view.accounts.includes(previous) ? previous : null;
}

/** One agent's line: its name, its outcome and, for a failure, the reason the daemon stored. */
export function outcomeLine(agent: AccountSwitch["agents"][number]): string {
  const reason =
    agent.outcome === "failed" && agent.reason ? ` (${agent.reason})` : "";
  return `@${agent.name}: ${outcomeNames[agent.outcome]}${reason}`;
}

/** How fold holds each kind of login, in the words Settings shows. */
export const loginKindNames: Record<ChoiceLogin["kind"], string> = {
  setup_token: "Stored setup token",
  native: "Claude Code login",
  omp: "omp login",
};

export interface LoginRow {
  /** Unique within the provider: the account name and the harness. */
  key: string;
  account: string;
  login: ChoiceLogin;
}

/** Each login of the provider's named choices, in choice order; `default` has no registration fold verifies. */
export function loginRows(view: ProviderAccount): LoginRow[] {
  return view.choices.flatMap((choice) =>
    choice.logins.map((login) => ({
      key: `${choice.name}:${login.runtime}`,
      account: choice.name,
      login,
    })),
  );
}

export interface LoginBadge {
  text: string;
  tone: ChipTone;
}

/** The state of a login: gold where a person must act, such as a login fold has not verified or agents waiting on it, red when fold makes no call with it. */
export function loginBadges(
  login: ChoiceLogin,
  waiting = 0,
  signIn = false,
): LoginBadge[] {
  const badges: LoginBadge[] = [
    login.status.verified_at === null
      ? { text: "Not verified", tone: "warn" }
      : { text: "Verified", tone: "ok" },
  ];
  if (login.status.state === "draining") {
    badges.push({ text: "Draining", tone: "warn" });
  } else if (login.status.state === "disabled") {
    badges.push({ text: "Disabled", tone: "bad" });
  }
  // Gold only when a person must sign in; fold retries a usage-limit wait by itself.
  if (waiting > 0) {
    badges.push({
      text: `Waiting · ${String(waiting)}`,
      tone: signIn ? "warn" : "neutral",
    });
  }
  return badges;
}

export interface LoginUse {
  /** Agents whose process runs on the login without a wait. */
  running: string[];
  /** Agents whose turn waits for the login or for its usage limit. */
  waiting: string[];
  /** Some of `waiting` wait for a working login, which a person must sign in again for. */
  signIn: boolean;
}

/** The agents whose latest launch of `runtime` on the provider ran on `account`: the login a turn ran on, never the project's current selection. */
export function loginUse(
  list: WorkerList,
  provider: AccountProvider,
  account: string,
  runtime: WorkerRuntime,
): LoginUse {
  const use: LoginUse = { running: [], waiting: [], signIn: false };
  for (const worker of list.workers) {
    const route = worker.route;
    if (
      !route ||
      route.account !== account ||
      route.runtime !== runtime ||
      providerOf(list, route.runtime, route.model) !== provider
    )
      continue;
    if (worker.waits_for === "login" || worker.waits_for === "usage_limit") {
      use.waiting.push(worker.name);
      if (worker.waits_for === "login") use.signIn = true;
    } else if (route.running) {
      use.running.push(worker.name);
    }
  }
  return use;
}

/** `Selected work-b · Running on work-a (2), work-b (1)`: the selection beside the logins the provider's live processes run on, which can differ until each agent reaches a safe boundary. */
export function selectedVsRunning(
  list: WorkerList,
  view: ProviderAccount,
): string {
  const counts = new Map<string, number>();
  for (const worker of list.workers) {
    const route = worker.route;
    if (
      !route?.running ||
      providerOf(list, route.runtime, route.model) !== view.provider
    )
      continue;
    counts.set(route.account, (counts.get(route.account) ?? 0) + 1);
  }
  const selected = `Selected ${view.account}`;
  if (counts.size === 0) return `${selected} · No agent runs`;
  const on = Array.from(counts)
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([account, count]) => `${account} (${String(count)})`)
    .join(", ");
  return `${selected} · Running on ${on}`;
}

/** A disabled login comes back only through `fld account enable` on the host, which checks it first. */
export function canVerify(login: ChoiceLogin): boolean {
  return login.status.state !== "disabled";
}

export function verifyLabel(login: ChoiceLogin): string {
  return login.status.verified_at === null ? "Verify" : "Verify again";
}

/** What the person confirms before a paid check; `null` for a check that sends no prompt. */
export function paidCheckText(
  account: string,
  login: ChoiceLogin,
): string | null {
  if (!login.paid_check) return null;
  return `fold checks ${account} with one small Claude Code turn. The turn is paid from that login's subscription. A passed check shows that the provider answered, not that the login has capacity left.`;
}

export function verifyBody(
  provider: AccountProvider,
  row: LoginRow,
  confirmed: boolean,
): VerifyLoginBody {
  return {
    provider,
    account: row.account,
    runtime: row.login.runtime,
    confirm_paid: confirmed && row.login.paid_check,
  };
}

/** The line after a check: why it could not tell, or that it passed. */
export function verifyResult(account: string, result: VerifiedLogin): string {
  if (result.unchecked !== null) {
    return `${account} is still Not verified: ${result.unchecked}.`;
  }
  return result.status.verified_at === null
    ? `${account} is still Not verified.`
    : `${account} is verified.`;
}
