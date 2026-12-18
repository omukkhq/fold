import { apiErrorCode } from "@/api/errors";
import type {
  OmpModel,
  RoleEntry,
  RoleSettingsChange,
  WorkerList,
  WorkerRuntime,
} from "@/api/workers";
import { failureText } from "@/format/failure";
import type { Failure } from "../workers/startLead";
import {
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
    if (entry.role !== "reviewer") return "Only reviewers support omp.";
    if (entry.omp_blocked) return entry.omp_blocked;
  }
  const provider = providerOf(list, runtime, model);
  if (!provider) return null;
  // A provider the project names nowhere yet runs on the harness's own login.
  const view = projectAccount(list, provider);
  if (!view) return null;
  const choice = view.choices.find((row) => row.name === view.account);
  if (!choice || !view.accounts.includes(view.account)) {
    return `Choose an available ${providerName(provider)} login in Accounts.`;
  }
  if (choice.runtime && choice.runtime !== runtime) {
    return `The ${providerName(provider)} account ${view.account} is a login of ${runtimeNames[choice.runtime]}, which ${runtimeNames[runtime]} cannot use. Choose default or a login of ${runtimeNames[runtime]} for ${providerName(provider)} in Accounts.`;
  }
  return null;
}

/** Snapshot both the row being replaced and the actual destination shown to the person. */
export function changeRole(
  list: WorkerList,
  entry: RoleEntry,
  runtime: WorkerRuntime,
  model: string | null,
): RoleSettingsChange {
  return {
    role: entry.role,
    runtime,
    model,
    expected_runtime: entry.runtime,
    expected_model: entry.model,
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
        text: "The provider's selected account is a login of another harness than this role's runtime. Choose default or a login of the role's harness in Accounts.",
      };
    case "omp_model_not_listed":
      return {
        code,
        text: "omp lists no such model for the selected login. Choose a model from the list, or sign omp in to its provider and refresh.",
      };
    case "worker_busy":
      return {
        code,
        text: "The assignment, selection, pause or worker state changed. Refresh Agents, wait for an idle worker and confirm the current destination.",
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
