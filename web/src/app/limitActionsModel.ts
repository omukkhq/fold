import type {
  AccountProvider,
  ChoiceLogin,
  ProviderAccount,
  WorkerList,
  WorkerRole,
  WorkerRuntime,
} from "@/api/workers";
import { formatAsOfMinute, formatTimeZone } from "@/format/time";
import { DEFAULT_ACCOUNT, providerOf } from "../features/settings/accountModel";
import { RESET_UNKNOWN } from "./needsYouModel";

/** One entry of the Switch account list: the account a choice makes the project's, its words, and why it cannot be chosen. */
export interface SwitchItem {
  account: string;
  label: string;
  /** What a choice of the entry means, such as `Eligible · new session`; empty while the choices are unknown. */
  hint: string;
  /** The daemon does not offer the entry; its hint names why. */
  disabled: boolean;
}

/** The login of `runtime` that the account `name` holds; `default` holds none that fold registers. */
function loginOf(
  view: ProviderAccount,
  name: string,
  runtime: WorkerRuntime,
): ChoiceLogin | undefined {
  return view.choices
    .find((choice) => choice.name === name)
    ?.logins.find((login) => login.runtime === runtime);
}

/** A separate login has its own configuration folder, so a change into or out of one starts a new session for the same assignment: a named native Claude Code login, and every omp login. A change between setup tokens and Claude Code's own login keeps the folder. */
export function startsNewSession(
  view: ProviderAccount,
  from: string,
  to: string,
): boolean {
  if (from === to) return false;
  return view.runtimes.some((runtime) => {
    if (runtime === "omp") return true;
    const separate = (name: string) =>
      name !== DEFAULT_ACCOUNT &&
      loginOf(view, name, runtime)?.kind === "native";
    return separate(from) || separate(to);
  });
}

/** Why the daemon does not offer a choice of the provider: the host disabled or drains one of its logins, or a role here has no working login on it. */
function excludedReason(view: ProviderAccount, name: string): string {
  const logins = view.runtimes.map((runtime) => loginOf(view, name, runtime));
  if (logins.some((login) => login?.status.state === "disabled"))
    return "Disabled";
  if (logins.some((login) => login?.status.state === "draining"))
    return "Draining";
  return "Needs sign-in";
}

/** What a choice of an offered account means: whether fold verified each login a role here uses, and whether the agents get a new session. */
function eligibleHint(view: ProviderAccount, name: string): string {
  const verified = view.runtimes.every((runtime) => {
    const login = loginOf(view, name, runtime);
    return login === undefined || login.status.verified_at !== null;
  });
  const session = startsNewSession(view, view.account, name)
    ? "new session"
    : "same session";
  return `${verified ? "Eligible" : "Not verified"} · ${session}`;
}

/**
 * The entries of the one Switch account list of the usage-limit line and of the refused-login line. The daemon decides which accounts a switch may choose, in its order; the provider's other choices follow as disabled entries with the reason, so a person sees which login needs a sign-in. Null without an offered account, which leaves the control out. Without `view`, while the choices load, the entries have no hint.
 */
export function switchItems(
  accounts: readonly string[],
  view: ProviderAccount | null = null,
): SwitchItem[] | null {
  if (accounts.length === 0) {
    return null;
  }
  const offered = accounts.map((account) => ({
    account,
    label: account,
    hint: view === null ? "" : eligibleHint(view, account),
    disabled: false,
  }));
  if (view === null) return offered;
  const excluded = view.choices
    .filter(
      (choice) =>
        choice.name !== view.account && !accounts.includes(choice.name),
    )
    .map((choice) => ({
      account: choice.name,
      label: choice.name,
      hint: excludedReason(view, choice.name),
      disabled: true,
    }));
  return [...offered, ...excluded];
}

/** The words of the list's opener. */
export const SWITCH_ACCOUNT = "Switch account";

/** The words of the opener while the daemon has not answered a switch. */
export function switchPendingLabel(account: string): string {
  return `Switching to ${account}…`;
}

const ROLE_NOUNS: Record<WorkerRole, [string, string]> = {
  task_worker: ["task worker", "task workers"],
  reviewer: ["reviewer", "reviewers"],
  area_lead: ["lead", "leads"],
  review_lead: ["lead", "leads"],
  main: ["main agent", "main agents"],
};

const NOUN_ORDER = ["task worker", "lead", "reviewer", "main agent", "agent"];

/** `2 task workers and 1 lead`: the agents by kind, in a fixed order. */
function kindsText(roles: readonly (WorkerRole | null)[]): string {
  const counts = new Map<string, { one: string; many: string; n: number }>();
  for (const role of roles) {
    const [one, many] = role === null ? ["agent", "agents"] : ROLE_NOUNS[role];
    const entry = counts.get(one) ?? { one, many, n: 0 };
    entry.n += 1;
    counts.set(one, entry);
  }
  const parts = Array.from(counts.values())
    .sort((a, b) => NOUN_ORDER.indexOf(a.one) - NOUN_ORDER.indexOf(b.one))
    .map(
      (entry) => `${String(entry.n)} ${entry.n === 1 ? entry.one : entry.many}`,
    );
  const last = parts.pop() ?? "";
  return parts.length === 0 ? last : `${parts.join(", ")} and ${last}`;
}

/** The agents of `provider` that wait for a login or a usage limit, in the list's order. */
export function waitingAgents(
  list: WorkerList,
  provider: AccountProvider,
): string[] {
  return list.workers
    .filter(
      (worker) =>
        (worker.waits_for === "login" || worker.waits_for === "usage_limit") &&
        (worker.route
          ? providerOf(list, worker.route.runtime, worker.route.model)
          : providerOf(list, worker.planned_runtime, worker.planned_model)) ===
          provider,
    )
    .map((worker) => worker.name);
}

/**
 * `2 task workers and 1 lead wait. 3 reviewers still work.`: the waiting agents by kind, then the agents whose process runs on the same provider without a wait, which the incident does not stop. Null without a waiting agent.
 */
export function limitCounts(
  list: WorkerList | undefined,
  provider: AccountProvider,
  waiting: readonly string[],
): string | null {
  if (waiting.length === 0) return null;
  const roleOf = (name: string) =>
    list?.workers.find((worker) => worker.name === name)?.role ?? null;
  const waits = `${kindsText(waiting.map(roleOf))} ${waiting.length === 1 ? "waits" : "wait"}.`;
  if (list === undefined) return waits;
  const working = list.workers.filter(
    (worker) =>
      worker.route?.running === true &&
      worker.waits_for === null &&
      !waiting.includes(worker.name) &&
      providerOf(list, worker.route.runtime, worker.route.model) === provider,
  );
  if (working.length === 0) return waits;
  return `${waits} ${kindsText(working.map((worker) => worker.role))} still ${working.length === 1 ? "works" : "work"}.`;
}

/** The reset of the provider's usage-limit waits: Claude Code's own words when a message gave them, else the earliest reset instant in local time with its time zone, else `Reset time unknown`. Null when no agent of the provider waits for a usage limit, as for a refused login. */
export function waitingReset(
  list: WorkerList,
  provider: AccountProvider,
  now: number,
): string | null {
  const waits = list.workers.filter(
    (worker) =>
      worker.waits_for === "usage_limit" &&
      waitingAgents(list, provider).includes(worker.name),
  );
  if (waits.length === 0) return null;
  const words = waits.find((worker) => worker.wait_reset !== null)?.wait_reset;
  if (words) return `resets ${words}`;
  const instants = waits.flatMap((worker) =>
    worker.wait_resets_at === null ? [] : [worker.wait_resets_at],
  );
  if (instants.length === 0) return RESET_UNKNOWN;
  const first = Math.min(...instants);
  return `resets at ${formatAsOfMinute(now, first)} ${formatTimeZone(first)}`;
}

/** Whether an agent of the provider waits for a working login, which a reset does not end. */
export function waitsForLogin(
  list: WorkerList,
  provider: AccountProvider,
): boolean {
  const waiting = waitingAgents(list, provider);
  return list.workers.some(
    (worker) => worker.waits_for === "login" && waiting.includes(worker.name),
  );
}

/** What waiting means for the incident: fold tries the waiting turns on the same login again by itself, so waiting needs no action. `reset` is null without a usage-limit wait; with both kinds of wait, both ends are named. */
export function waitText(
  selected: string,
  reset: string | null,
  login: boolean,
): string {
  if (login && reset !== null) {
    return `To wait, do nothing. fold tries the usage-limit turns on ${selected} again after the reset (${reset}), and the login turns when the ${selected} login works.`;
  }
  if (login) {
    return `To wait, do nothing. fold tries the waiting turns again when the ${selected} login works.`;
  }
  return `To wait, do nothing. fold tries the waiting turns on ${selected} again after the reset${reset === null ? "" : ` (${reset})`}.`;
}
