import { apiErrorCode } from "@/api/errors";
import type {
  OmpModel,
  RoleEntry,
  RoleSettingsChange,
  WorkerEffort,
  WorkerList,
  WorkerRuntime,
} from "@/api/workers";
import { failureText } from "@/format/failure";
import type { Failure } from "../workers/startLead";
import {
  addLogin,
  DEFAULT_ACCOUNT,
  loginUsed,
  projectAccount,
  providerName,
  providerOf,
  roleAccount,
  runtimeNames,
} from "./accountModel";

/** Model names are shown as the daemon stores them, so a destination never hides a provider, a model or the login. */
export function destination(
  list: Pick<WorkerList, "runtimes">,
  runtime: WorkerRuntime,
  model: string | null,
  account: string,
) {
  const provider = providerOf(list, runtime, model);
  return `${runtimeNames[runtime]} · ${model ?? "Role default"} · ${provider ? providerName(provider) : "Provider follows the model"} · ${loginUsed(runtime, account || DEFAULT_ACCOUNT)}`;
}

/** Whether a role on the runtime must name its model, because the runtime has no role default. */
export function modelEntry(
  list: Pick<WorkerList, "runtimes">,
  runtime: WorkerRuntime,
): { required: boolean } {
  const entry = list.runtimes.find((row) => row.runtime === runtime);
  return { required: entry?.requires_model ?? false };
}

/** The runtimes a role's select offers: those the daemon lists for the role, with a saved runtime outside them kept so the select never hides the saved choice. */
export function runtimeOptions(
  entry: Pick<RoleEntry, "runtime" | "runtime_choices">,
): WorkerRuntime[] {
  return entry.runtime_choices.includes(entry.runtime)
    ? entry.runtime_choices
    : [...entry.runtime_choices, entry.runtime];
}

/** Whether any role can choose omp, so the models omp lists are worth loading. */
export function offersOmp(roles: readonly RoleEntry[]): boolean {
  return roles.some((entry) => entry.runtime_choices.includes("omp"));
}

export interface ModelOption {
  value: string;
  label: string;
}

/** The models omp lists, by provider, with the current model kept even when omp no longer lists it, so the select never hides the saved choice. */
export function ompModelOptions(
  models: readonly OmpModel[],
  current: string | null,
): ModelOption[] {
  const options = models.map((model) => ({
    value: model.selector,
    label: `${providerName(model.provider)} · ${model.name} (${model.selector})${model.priced ? "" : " · cost unknown"}`,
  }));
  if (current && !models.some((model) => model.selector === current)) {
    options.push({ value: current, label: `${current} (not listed by omp)` });
  }
  return options;
}

/** The efforts a role can choose on `runtime`: for omp only those its model lists, once omp listed the model. The saved effort stays in the list even when the model does not list it, so the select never hides the saved choice. */
export function effortOptions(
  list: Pick<WorkerList, "runtimes">,
  runtime: WorkerRuntime,
  model: string | null,
  omp: readonly OmpModel[] | undefined,
  current: WorkerEffort | null,
): ModelOption[] {
  const runtimeEfforts =
    list.runtimes.find((row) => row.runtime === runtime)?.efforts ?? [];
  const listed =
    runtime === "omp"
      ? omp?.find((entry) => entry.selector === model)?.efforts
      : undefined;
  const efforts = listed
    ? runtimeEfforts.filter((effort) => listed.includes(effort))
    : runtimeEfforts;
  const options = [
    { value: "", label: "Default" },
    ...efforts.map((effort) => ({ value: effort, label: effort })),
  ];
  if (current && !efforts.includes(current)) {
    options.push({
      value: current,
      label: `${current} (not taken by this ${runtime === "omp" ? "model" : "runtime"})`,
    });
  }
  return options;
}

/** The effort a role keeps when its runtime changes: its effort while the new runtime takes it, else fold's default, so no effort is chosen for the person. */
export function effortOnRuntime(
  list: Pick<WorkerList, "runtimes">,
  effort: WorkerEffort | null,
  runtime: WorkerRuntime,
): WorkerEffort | null {
  const efforts =
    list.runtimes.find((row) => row.runtime === runtime)?.efforts ?? [];
  return effort && efforts.includes(effort) ? effort : null;
}

/** The effort a role row shows: the draft's, null included, else the saved one; a change without `effort` keeps the role's effort. */
export function shownEffort(
  entry: Pick<RoleEntry, "effort">,
  draft: Pick<RoleSettingsChange, "effort"> | undefined,
): WorkerEffort | null {
  return draft?.effort === undefined ? entry.effort : draft.effort;
}

/** The text an effort select value stands for: an empty value is fold's default. */
export function parseEffort(
  list: Pick<WorkerList, "runtimes">,
  value: string,
): WorkerEffort | null {
  for (const row of list.runtimes) {
    const found = row.efforts.find((effort) => effort === value);
    if (found) return found;
  }
  return null;
}

/** How a role's effort reads next to its destination. */
export function effortText(effort: WorkerEffort | null): string {
  return effort ? `Effort ${effort}` : "Default effort";
}

/** Whether a draft changes anything the person saw: the runtime, the model or the effort. */
export function changesRole(change: RoleSettingsChange): boolean {
  return (
    change.runtime !== change.expected_runtime ||
    change.model !== change.expected_model ||
    change.effort !== change.expected_effort
  );
}

/** A change to a runtime without a role default must name a model before it can be saved. */
export function missingModel(
  list: Pick<WorkerList, "runtimes">,
  change: RoleSettingsChange,
): boolean {
  return modelEntry(list, change.runtime).required && !change.model?.trim();
}

/** The model a role keeps when its runtime changes: its saved model on its saved runtime, else none, so no model is chosen for the person. */
export function modelOnRuntime(
  entry: RoleEntry,
  runtime: WorkerRuntime,
): string | null {
  return runtime === entry.runtime ? entry.model : null;
}

/** The consent a save needs when a change moves new work of a role to another runtime, and so to another data destination; null when no change does. */
export function consentText(
  list: Pick<WorkerList, "runtimes">,
  changes: readonly RoleSettingsChange[],
  roleName: (role: RoleSettingsChange["role"]) => string,
): string | null {
  const moves = changes.filter(
    (change) =>
      change.runtime !== change.expected_runtime ||
      providerOf(list, change.runtime, change.model) !==
        providerOf(list, change.expected_runtime, change.expected_model),
  );
  if (!moves.length) return null;
  const parts = moves.map(
    (change) =>
      `new ${roleName(change.role)} assignments to ${destination(list, change.runtime, change.model, change.expected_account ?? "")}`,
  );
  return `Send the work details, proposal details and diffs of ${parts.join(" and of ")}.`;
}

/** A role can have a valid route on one runtime even when the other login is missing. An omp role without a model has no provider yet, so only its model is missing. */
export function blockedRole(
  list: WorkerList,
  entry: RoleEntry,
  runtime: WorkerRuntime,
  model: string | null = modelOnRuntime(entry, runtime),
): string | null {
  if (entry.model_unavailable)
    return "Check this role’s model in .fold/config.toml before editing.";
  if (
    (entry.role === "reviewer" && list.limits?.reviewer === 0) ||
    (entry.role === "task_worker" &&
      (list.limits?.task_worker === 0 || list.limits?.max_per_area === 0))
  ) {
    return "This role has a worker limit of zero. Raise the limit before enabling it.";
  }
  if (entry.role === "main" && !list.main_supervised)
    return "Main uses your personal session.";
  if (runtime === "omp") {
    if (!entry.runtime_choices.includes("omp"))
      return "This role does not support omp.";
    if (entry.omp_blocked) return entry.omp_blocked;
  }
  return loginBlock(list, runtime, model);
}

/** Why the selected login of the provider that a launch of `model` on `runtime` uses cannot serve it; null when it can. The repair is in Settings → Accounts or on the host. */
export function loginBlock(
  list: WorkerList,
  runtime: WorkerRuntime,
  model: string | null,
): string | null {
  const provider = providerOf(list, runtime, model);
  if (!provider) return null;
  // A provider the project names nowhere yet runs on the harness's own login.
  const view = projectAccount(list, provider);
  if (!view) return null;
  const choice = view.choices.find((row) => row.name === view.account);
  if (!choice || !view.accounts.includes(view.account)) {
    return `Choose an available ${providerName(provider)} login in Accounts.`;
  }
  if (choice.runtimes.length > 0 && !choice.runtimes.includes(runtime)) {
    return `The ${providerName(provider)} account ${view.account} has no ${runtimeNames[runtime]} login. Add one with ${addLogin(view.account, runtime, provider)} on the host, or choose default in Accounts.`;
  }
  return null;
}

/** Why a worker's latest process failed: `exited` ends a process that ran, every other recorded reason a launch; null predates the stored reason. */
function failedText(code: string | null): string {
  if (code === null) return "Failed";
  if (code === "exited") return "Process ended unexpectedly (exited)";
  return `Launch failed (${code})`;
}

/** One agent of a role that a person can repair from the role's settings. */
export interface RoleRepair {
  name: string;
  /** What stopped the agent, in words. */
  reason: string;
  /** What a retry needs first; null when Retry in a new session can run now. */
  blocked: string | null;
  /** The repair is a login: the row links to Accounts. */
  accounts: boolean;
  /** A failed launch can start again in a new session; a wait for a login ends by itself once the login works. */
  retry: boolean;
}

/**
 * The agents of the role whose process failed or whose turn waits for a working login, in the list's order. A failed agent retries in a new session on the assignment's own runtime and model, so the retry waits until that route has a usable login and the project runs.
 */
export function roleRepairs(list: WorkerList, entry: RoleEntry): RoleRepair[] {
  return list.workers.flatMap((worker): RoleRepair[] => {
    if (worker.role !== entry.role) return [];
    const model =
      worker.planned_model ??
      (worker.planned_runtime === entry.runtime ? entry.model : null);
    const login = loginBlock(list, worker.planned_runtime, model);
    // Its work went on without it, so a retry would start work another worker did or does.
    if (worker.state === "failed" && worker.work_moved_on) return [];
    if (worker.state === "failed") {
      const code = worker.failed_reason;
      const blocked =
        login ??
        (list.pause.paused_since !== null ? "The project is paused." : null);
      return [
        {
          name: worker.name,
          reason: failedText(code),
          blocked,
          accounts: login !== null || (code?.startsWith("account_") ?? false),
          retry: true,
        },
      ];
    }
    if (worker.waits_for === "login") {
      return [
        {
          name: worker.name,
          reason:
            "Waits for a working login. fold resumes it once the login works.",
          blocked: login,
          accounts: true,
          retry: false,
        },
      ];
    }
    return [];
  });
}

/** Snapshot both the row being replaced and the actual destination shown to the person. */
export function changeRole(
  list: WorkerList,
  entry: RoleEntry,
  runtime: WorkerRuntime,
  model: string | null,
  effort: WorkerEffort | null = entry.effort,
): RoleSettingsChange {
  return {
    role: entry.role,
    runtime,
    model,
    effort,
    expected_runtime: entry.runtime,
    expected_model: entry.model,
    expected_effort: entry.effort,
    expected_account:
      roleAccount(list, runtime, model)?.account ?? DEFAULT_ACCOUNT,
  };
}

export function conflictingRole(list: WorkerList, change: RoleSettingsChange) {
  const entry = list.roles.find((row) => row.role === change.role);
  return (
    !entry ||
    entry.runtime !== change.expected_runtime ||
    entry.model !== change.expected_model ||
    entry.effort !== change.expected_effort ||
    (roleAccount(list, change.runtime, change.model)?.account ??
      DEFAULT_ACCOUNT) !== change.expected_account ||
    // A login that blocks the chosen omp model is no conflict: another model can lift it.
    blockedRole(
      list,
      entry,
      change.runtime,
      change.runtime === "omp" ? null : change.model,
    ) !== null
  );
}

export function settingsFailure(error: unknown): Failure {
  const code = apiErrorCode(error);
  switch (code) {
    case null:
      return {
        code,
        text: "No response from the daemon. Check the current settings and assignment before trying again.",
      };
    case "stale_version":
    case "main_not_supervised":
      return {
        code,
        text: "The assignment or settings changed. Review the current destination before trying again.",
      };
    case "account_not_found":
    case "invalid_config":
      return {
        code,
        text: "Check the selected login on the host and the role settings in .fold/config.toml, then refresh Accounts.",
      };
    case "account_runtime_mismatch":
      return {
        code,
        text: "The provider's selected account has no login of this role's harness. Add that login to the account on the host, or choose default in Accounts.",
      };
    case "omp_model_not_listed":
      return {
        code,
        text: "omp lists no such model for the selected login. Choose a model from the list, or sign omp in to its provider and refresh.",
      };
    case "omp_effort_not_listed":
      return {
        code,
        text: "omp does not run this model at the chosen effort. Choose an effort the model lists, or the default.",
      };
    case "worker_busy":
      return {
        code,
        text: "The assignment, selection, pause or worker state changed. Refresh Agents, wait until the worker is idle, stopped or failed, and confirm the current destination.",
      };
    case "review_claim_required":
      return {
        code,
        text: "The reviewer does not hold one pending review outside a batch. Ask the review lead to check the assignment.",
      };
    case "invalid_request":
      return {
        code,
        text: "Check the role's model for its runtime, and any task or area model overrides, before saving or applying the role settings.",
      };
    case "project_paused":
      return {
        code,
        text: "The project is paused. Resume it before moving an assignment.",
      };
    default:
      return { code, text: failureText(error) };
  }
}
