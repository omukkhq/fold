import type {
  ApplyRoleSettingsBody,
  NeedsYouItem,
  RoleSettingsChange,
  WorkerList,
  WorkerRuntime,
} from "@/api/workers";
import {
  DEFAULT_ACCOUNT,
  roleAccount,
  runtimeNames,
} from "@/features/settings/accountModel";
import {
  effortOnRuntime,
  settingsFailure,
} from "@/features/settings/agentModel";
import { restartFailure } from "./restart";
import type { Failure } from "./startLead";

/** The worker of a `runtime_move_failed` item, the runtime and model it ran before the move, and the runtime of the failed move. */
export interface SwitchBackTarget {
  agent: string;
  runtime: WorkerRuntime;
  model: string | null;
  moved: WorkerRuntime | null;
}

/** The target of the item's `switch_back` action; null for an item without it. */
export function switchBackTarget(item: NeedsYouItem): SwitchBackTarget | null {
  if (
    item.kind !== "runtime_move_failed" ||
    !item.actions.some((entry) => entry.action === "switch_back") ||
    !item.agent ||
    !item.from_runtime
  )
    return null;
  return {
    agent: item.agent,
    runtime: item.from_runtime,
    model: item.from_model ?? null,
    moved: item.runtime ?? null,
  };
}

/** The requests of a switch back, in order: the role's settings, the worker's continue with them, and its restart. */
export interface SwitchBackPlan {
  /** Null when the role is back on those settings already, as after a switch back that stopped after its first request. */
  settings: {
    roles: RoleSettingsChange[];
    confirm_provider_change: boolean;
  } | null;
  apply: ApplyRoleSettingsBody;
  /** What the button says happens. */
  label: string;
  description: string;
}

/** The plan of a switch back from the current worker list, or why the person cannot switch back now. The daemon checks each request again, so a list that changed meanwhile ends in a refusal, never in a guessed change. */
export function switchBackPlan(
  target: SwitchBackTarget,
  list: WorkerList | undefined,
): { plan: SwitchBackPlan } | { blocked: string } {
  if (!list?.limits)
    return { blocked: "Wait for current worker and account details." };
  const worker = list.workers.find((row) => row.name === target.agent);
  if (!worker) return { blocked: "The worker is no longer listed." };
  if (worker.state !== "failed")
    return { blocked: "The worker is running again." };
  if (list.pause.paused_since !== null)
    return { blocked: "The project is paused." };
  const entry = list.roles.find((row) => row.role === worker.role);
  const back =
    entry?.runtime === target.runtime && (entry.model ?? null) === target.model;
  if (
    !entry ||
    (target.moved !== null && worker.planned_runtime !== target.moved) ||
    (!back &&
      (entry.runtime !== worker.planned_runtime ||
        (entry.model ?? null) !== (worker.planned_model ?? null)))
  )
    return {
      blocked:
        "The role's settings changed since the move. Review them in Settings → Agents.",
    };
  const account =
    roleAccount(list, target.runtime, target.model)?.account ?? DEFAULT_ACCOUNT;
  const name = runtimeNames[target.runtime];
  const model = target.model === null ? "" : ` with ${target.model}`;
  return {
    plan: {
      settings: back
        ? null
        : {
            roles: [
              {
                role: worker.role,
                runtime: target.runtime,
                model: target.model,
                effort: effortOnRuntime(list, entry.effort, target.runtime),
                expected_runtime: entry.runtime,
                expected_model: entry.model,
                expected_effort: entry.effort,
                expected_account: account,
              },
            ],
            confirm_provider_change: true,
          },
      apply: {
        expected_session: worker.session_id,
        expected_runtime: target.runtime,
        expected_model: target.model,
        expected_account: account,
      },
      label: `Switch back to ${name}`,
      description: `Sets the role back to ${name}${model} on the ${account} account and starts @${target.agent} again there in a new session.`,
    },
  };
}

/** The request of a switch back that the daemon refused. */
export type SwitchBackStep = "settings" | "apply" | "restart";

/** A refusal of one request of a switch back, with that request. */
export class SwitchBackError extends Error {
  readonly step: SwitchBackStep;
  readonly error: unknown;

  constructor(step: SwitchBackStep, error: unknown) {
    super(`switch back stopped at ${step}`);
    this.step = step;
    this.error = error;
  }
}

/** The calls a switch back makes, in the order it makes them. */
export interface SwitchBackCalls {
  settings: (body: NonNullable<SwitchBackPlan["settings"]>) => Promise<unknown>;
  apply: (body: ApplyRoleSettingsBody) => Promise<unknown>;
  restart: () => Promise<unknown>;
}

/** Runs the switch back one request after the other, through the same requests as Settings → Agents and Restart worker; the first refusal stops it. */
export async function runSwitchBack(
  plan: SwitchBackPlan,
  calls: SwitchBackCalls,
): Promise<void> {
  const step = async (name: SwitchBackStep, call: () => Promise<unknown>) => {
    try {
      await call();
    } catch (error) {
      throw new SwitchBackError(name, error);
    }
  };
  const settings = plan.settings;
  if (settings !== null) await step("settings", () => calls.settings(settings));
  await step("apply", () => calls.apply(plan.apply));
  await step("restart", calls.restart);
}

/** A refused switch back, worded for its request and code. A refusal after the role changed says so, since the role keeps its new settings. */
export function switchBackFailure(error: unknown): Failure {
  if (!(error instanceof SwitchBackError)) return settingsFailure(error);
  if (error.step === "settings") return settingsFailure(error.error);
  const failure =
    error.step === "restart"
      ? restartFailure(error.error)
      : settingsFailure(error.error);
  return {
    code: failure.code,
    text: `The role is back on its earlier settings, but the worker did not start again. ${failure.text}`,
  };
}
