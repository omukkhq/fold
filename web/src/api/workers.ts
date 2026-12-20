import { api } from "./client";
import { expectOk, unwrap } from "./result";
import type { components } from "./schema";

type Schemas = components["schemas"];

export type WorkerProcess = Schemas["WorkerProcessEntry"];
export type WorkerRole = Schemas["WorkerRole"];
export type WorkerState = Schemas["WorkerProcessState"];
export type AreaEntry = Schemas["AreaEntry"];
export type WorkerList = Schemas["WorkerList"];
export type QueuedStartEntry = Schemas["QueuedStartEntry"];
export type RoleEntry = Schemas["RoleEntry"];
export type StartWorkerBody = Schemas["StartWorkerBody"];
export type RestartWorkerBody = Schemas["RestartWorkerBody"];
export type PreviousSession = Schemas["PreviousSessionEntry"];
export type WorkerQuestion = Schemas["WorkerQuestionEntry"];
export type QuestionAnswer = Schemas["QuestionAnswer"];
export type Behavior = Schemas["Behavior"];
export type NeedsYouItem = Schemas["NeedsYouEntry"];
export type NeedsYouKind = Schemas["NeedsYouItemKind"];
export type NeedsYouList = Schemas["NeedsYouList"];
export type NeedsYouPerson = Schemas["NeedsYouPerson"];
export type WorkerOutput = Schemas["WorkerOutput"];
export type ProjectAccount = Schemas["ProjectAccountEntry"];
export type ProviderAccount = Schemas["ProviderAccountsEntry"];
export type AccountChoice = Schemas["AccountChoiceEntry"];
export type AccountSwitch = Schemas["AccountSwitchEntry"];
export type SwitchOutcome = Schemas["SwitchOutcomeEntry"];
export type ChoiceLogin = Schemas["ChoiceLoginEntry"];
export type LoginState = Schemas["LoginStateEntry"];
export type VerifyLoginBody = Schemas["VerifyLoginBody"];
export type VerifiedLogin = Schemas["VerifiedLoginEntry"];
/** A provider id as omp names it, such as `anthropic` or `openai-codex`. */
export type AccountProvider = string;
export type OmpModel = Schemas["OmpModelEntry"];
export type OmpModelList = Schemas["OmpModelList"];
export type RuntimeEntry = Schemas["RuntimeEntry"];
export type WorkerRuntime = Schemas["WorkerRuntime"];
export type WorkerEffort = Schemas["WorkerEffort"];
export type RoleSettingsChange = Schemas["RoleSettingsChange"];
export type ApplyRoleSettingsBody = Schemas["ApplyRoleSettingsBody"];
export type SetupPreflightAnswer = Schemas["SetupPreflightAnswer"];
export type TeamMode = Schemas["TeamModeName"];
export type TeamModeEntry = Schemas["TeamModeEntry"];

/** The areas in name order and every worker fold runs or ran, in start order. */
export function listWorkers(
  slug: string,
  signal?: AbortSignal,
): Promise<WorkerList> {
  return unwrap(
    api.GET("/api/v1/projects/{slug}/workers", {
      signal,
      params: { path: { slug } },
    }),
  );
}

/** The chat models omp lists for the host's logins, which an omp role can name. */
export function listOmpModels(
  slug: string,
  signal?: AbortSignal,
): Promise<OmpModelList> {
  return unwrap(
    api.GET("/api/v1/projects/{slug}/omp-models", {
      signal,
      params: { path: { slug } },
    }),
  );
}

/** Only names cross the wire. The expectation guards a selection that changed meanwhile. */
export function setProjectAccount(
  slug: string,
  body: Schemas["SetProjectAccountBody"],
): Promise<ProviderAccount> {
  return unwrap(
    api.PUT("/api/v1/projects/{slug}/account", {
      params: { path: { slug } },
      body,
    }),
  );
}

/** Starts again only the named agents that failed after the provider's latest saved selection; one that is no longer failed is left as it is. */
export function retryAccountSwitch(
  slug: string,
  body: Schemas["RetryAccountSwitchBody"],
): Promise<ProviderAccount> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/account/retry", {
      params: { path: { slug } },
      body,
    }),
  );
}

/** Checks one login now; a Claude Code check is a paid model turn, so the body carries the person's confirmation. The answer comes after the check. */
export function verifyLogin(
  slug: string,
  body: VerifyLoginBody,
): Promise<VerifiedLogin> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/account/verify", {
      params: { path: { slug } },
      body,
    }),
  );
}

export function setAgentSettings(
  slug: string,
  body: Schemas["SetAgentSettingsBody"],
) {
  return unwrap(
    api.PUT("/api/v1/projects/{slug}/agent-settings", {
      params: { path: { slug } },
      body,
    }),
  );
}

/** A named human chooses who starts the task workers; the answer is the mode after the choice. */
export function setTeamMode(
  slug: string,
  mode: TeamMode,
): Promise<TeamModeEntry> {
  return unwrap(
    api.PUT("/api/v1/projects/{slug}/team-mode", {
      params: { path: { slug } },
      body: { mode },
    }),
  );
}

export function applyRoleSettings(
  slug: string,
  name: string,
  body: ApplyRoleSettingsBody,
) {
  return expectOk(
    api.POST("/api/v1/projects/{slug}/workers/{name}/apply-settings", {
      params: { path: { slug, name } },
      body,
    }),
  );
}

/** A named human starts an area lead or the review lead. Rejects with the daemon's codes, such as `area_has_lead` or `worker_limit_reached`. */
export function startWorker(
  slug: string,
  body: StartWorkerBody,
): Promise<WorkerProcess> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/workers", {
      params: { path: { slug } },
      body,
    }),
  );
}

/** A named human stops a worker; it answers with the worker after the stop. Rejects with `worker_process_not_found` or `human_name_required`. */
export function stopWorker(slug: string, name: string): Promise<WorkerProcess> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/workers/{name}/stop", {
      params: { path: { slug, name } },
    }),
  );
}

/** Continues a worker that stopped at a spend limit in its own session, once the limit is raised. */
export function continueWorker(
  slug: string,
  name: string,
): Promise<WorkerProcess> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/workers/{name}/continue", {
      params: { path: { slug, name } },
    }),
  );
}

/** A restart keeps the assignment's runtime. Applying changed role settings is a separate action. */
export function restartWorker(
  slug: string,
  name: string,
  body: RestartWorkerBody,
): Promise<WorkerProcess> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/workers/{name}/restart", {
      params: { path: { slug, name } },
      body,
    }),
  );
}

/** The open permission questions, oldest first. */
export async function listWorkerQuestions(
  slug: string,
  signal?: AbortSignal,
): Promise<WorkerQuestion[]> {
  const { items } = await unwrap(
    api.GET("/api/v1/projects/{slug}/worker-questions", {
      signal,
      params: { path: { slug } },
    }),
  );
  return items;
}

/** A named human allows or denies a tool call; it answers with the question and its answer. Rejects with `permission_question_closed` when the question already has its answer or its worker stopped. */
export function answerWorkerQuestion(
  slug: string,
  id: string,
  behavior: Behavior,
): Promise<WorkerQuestion> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/worker-questions/{id}/answer", {
      params: { path: { slug, id } },
      body: { behavior },
    }),
  );
}

/** Every item that waits for a human, oldest first, with the items grouped by the person who answers them. */
export async function listNeedsYou(
  slug: string,
  signal?: AbortSignal,
): Promise<NeedsYouList> {
  return unwrap(
    api.GET("/api/v1/projects/{slug}/needs-you", {
      signal,
      params: { path: { slug } },
    }),
  );
}

/** A named human runs the `[setup]` of main's `fold-checks.toml` again in the background; it answers with the revision the setup runs on. Rejects with `setup_preflight_running` or `invalid_request` with reason `no_setup`. */
export function runSetupPreflightAgain(
  slug: string,
): Promise<SetupPreflightAnswer> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/setup-preflight/runs", {
      params: { path: { slug } },
    }),
  );
}

/** A named human lets task workers start although the newest setup preflight failed; it answers with the revision of that preflight. Rejects with `invalid_request` with reason `no_failed_preflight`. */
export function overrideSetupPreflight(
  slug: string,
): Promise<SetupPreflightAnswer> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/setup-preflight/override", {
      params: { path: { slug } },
    }),
  );
}
