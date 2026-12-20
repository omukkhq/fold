import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { RefreshCw } from "lucide-react";
import { useState } from "react";
import { apiErrorCode } from "@/api/errors";
import { setKnowledgeSwitch } from "@/api/knowledge";
import { keys } from "@/api/keys";
import { ompModelsQuery, workersQuery } from "@/api/queries";
import {
  type OmpModelList,
  type RoleEntry,
  type RoleSettingsChange,
  type WorkerList,
  setAgentSettings,
  setTeamMode,
} from "@/api/workers";
import { HrefLink } from "@/app/HrefLink";
import { Button } from "@/components/button/Button";
import { Checkbox, Select, TextField } from "@/components/form/controls";
import { FailurePanel } from "@/components/states/FailurePanel";
import { Skeleton } from "@/components/states/Skeleton";
import { useLiveStatus } from "@/live/status";
import { projectPath } from "@/routes/paths";
import { ErrorNote } from "../workers/parts";
import { MODELS } from "../workers/startLead";
import { roleName } from "../workers/team";
import { roleAccount, runtimeNames } from "./accountModel";
import {
  blockedRole,
  changeRole,
  changesRole,
  conflictingRole,
  consentText,
  destination,
  effortOnRuntime,
  effortOptions,
  effortText,
  loginBlock,
  missingModel,
  modelEntry,
  modelOnRuntime,
  ompModelOptions,
  parseEffort,
  roleRepairs,
  settingsFailure,
  shownEffort,
} from "./agentModel";
import { AccountsLink, AgentRepairs } from "./AgentRepairs";
import {
  COMPACT_TEAM_HINT,
  COMPACT_TEAM_LABEL,
  KNOWLEDGE_HINT,
  KNOWLEDGE_LABEL,
  knowledgeText,
  teamModeFor,
  teamModeText,
} from "./teamModel";
import { useAnyAccountPending } from "./useAccountSelection";

function RoleRow({
  slug,
  list,
  entry,
  draft,
  disabled,
  repairLocked,
  omp,
  onChange,
}: {
  slug: string;
  list: WorkerList;
  entry: RoleEntry;
  draft?: RoleSettingsChange;
  disabled: boolean;
  /** A repair of an agent waits for a signed-in person and current details. */
  repairLocked: boolean;
  /** The models omp lists, `undefined` while they load. */
  omp: OmpModelList | undefined;
  onChange: (change: RoleSettingsChange) => void;
}) {
  const name = roleName(entry.role);
  if (entry.role === "main" && !list.main_supervised) {
    return (
      <p className="text-15 text-text">
        Main · Personal session · Your preferences
      </p>
    );
  }
  const runtime = draft?.runtime ?? entry.runtime;
  const model = draft ? draft.model : entry.model;
  const effort = shownEffort(entry, draft);
  const entryOf = modelEntry(list, runtime);
  const reviewer = entry.role === "reviewer";
  const blocked = blockedRole(list, entry, runtime, model);
  // An omp model names the provider, so a login of that provider must never lock the model that chose it.
  const structural =
    runtime === "omp" ? blockedRole(list, entry, runtime, null) : blocked;
  const other = runtime === "omp" ? "claude" : "omp";
  const alternative = reviewer ? blockedRole(list, entry, other) : null;
  const conflict = draft && conflictingRole(list, draft);
  const areaOverrides =
    entry.role === "area_lead" || entry.role === "task_worker"
      ? list.areas.flatMap((area) =>
          area.model ? [`${area.name}: ${area.model}`] : [],
        )
      : [];
  return (
    <div className="flex min-w-0 flex-col gap-6 wrap-anywhere">
      <div className="grid grid-cols-1 items-end gap-10 sm:grid-cols-3">
        <Select
          label={`${name} runtime`}
          disabled={disabled || !reviewer || (!!blocked && !!alternative)}
          value={runtime}
          onChange={(event) => {
            const next = event.target.value === "omp" ? "omp" : "claude";
            onChange(
              changeRole(
                list,
                entry,
                next,
                modelOnRuntime(entry, next),
                effortOnRuntime(list, effort, next),
              ),
            );
          }}
        >
          <option
            value="claude"
            disabled={runtime !== "claude" && !!alternative}
          >
            Claude Code
          </option>
          {reviewer ? (
            <option value="omp" disabled={runtime !== "omp" && !!alternative}>
              omp
            </option>
          ) : null}
        </Select>
        {entryOf.required &&
        !entry.model_unavailable &&
        runtime === "omp" &&
        omp?.models.length ? (
          <Select
            label={`${name} model`}
            hint="The models omp lists for the host's logins. The provider follows the model."
            disabled={disabled || !!structural}
            value={model ?? ""}
            onChange={(event) => {
              onChange(
                changeRole(
                  list,
                  entry,
                  runtime,
                  event.target.value || null,
                  effort,
                ),
              );
            }}
          >
            <option value="">Choose a model</option>
            {ompModelOptions(omp.models, model).map((option) => (
              <option key={option.value} value={option.value}>
                {option.label}
              </option>
            ))}
          </Select>
        ) : entryOf.required && !entry.model_unavailable ? (
          <TextField
            label={`${name} model`}
            hint={
              runtime === "omp"
                ? `Required for omp as provider/id. ${omp === undefined ? "Loading the models omp lists…" : (omp.problem ?? "omp lists no models for the host's logins.")}`
                : `Required for ${runtimeNames[runtime]}.`
            }
            disabled={disabled || !!structural}
            value={model ?? ""}
            spellCheck={false}
            autoComplete="off"
            onChange={(event) => {
              onChange(
                changeRole(
                  list,
                  entry,
                  runtime,
                  event.target.value || null,
                  effort,
                ),
              );
            }}
          />
        ) : (
          <Select
            label={`${name} model`}
            disabled={disabled || !!blocked}
            value={model ?? ""}
            onChange={(event) => {
              onChange(
                changeRole(
                  list,
                  entry,
                  runtime,
                  event.target.value || null,
                  effort,
                ),
              );
            }}
          >
            {entry.model_unavailable ? (
              <option value="">Unavailable</option>
            ) : (
              <>
                <option value="">Role default</option>
                {MODELS.map((alias) => (
                  <option key={alias} value={alias}>
                    {alias}
                  </option>
                ))}
                {entry.model &&
                entry.runtime === runtime &&
                !MODELS.some((alias) => alias === entry.model) ? (
                  <option value={entry.model}>{entry.model}</option>
                ) : null}
              </>
            )}
          </Select>
        )}
        {entry.model_unavailable ? null : (
          <Select
            label={`${name} effort`}
            hint="The reasoning effort fold passes at each start, restart or resume."
            disabled={disabled || !!structural}
            value={effort ?? ""}
            onChange={(event) => {
              onChange(
                changeRole(
                  list,
                  entry,
                  runtime,
                  model,
                  parseEffort(list, event.target.value),
                ),
              );
            }}
          >
            {effortOptions(list, runtime, model, omp?.models, effort).map(
              (option) => (
                <option key={option.value} value={option.value}>
                  {option.label}
                </option>
              ),
            )}
          </Select>
        )}
      </div>
      {areaOverrides.length ? (
        <p className="text-13 text-text-2">
          Area model overrides: {areaOverrides.join(", ")}
        </p>
      ) : null}
      {blocked ? (
        <div className="flex flex-wrap items-baseline gap-x-12 gap-y-4">
          <p className="text-14 text-warn">{blocked}</p>
          {loginBlock(list, runtime, model) === null ? null : (
            <AccountsLink slug={slug} />
          )}
        </div>
      ) : null}
      <AgentRepairs
        slug={slug}
        repairs={roleRepairs(list, entry)}
        disabled={repairLocked}
      />
      {alternative && alternative !== blocked ? (
        <p className="text-14 text-text-2">
          {runtimeNames[other]} unavailable: {alternative}
        </p>
      ) : null}
      {draft ? (
        <p className="text-14 text-text">
          Changed ·{" "}
          {destination(list, runtime, model, draft.expected_account ?? "")} ·{" "}
          {effortText(effort)}
        </p>
      ) : null}
      {conflict ? (
        <p className="text-14 text-warn">
          Now saved:{" "}
          {destination(
            list,
            entry.runtime,
            entry.model,
            roleAccount(list, entry.runtime, entry.model)?.account ?? "",
          )}
        </p>
      ) : null}
    </div>
  );
}

/** The checkbox shows the saved mode until the daemon answers, so a save never looks done before it is. */
function TeamModeRow({
  slug,
  list,
  locked,
}: {
  slug: string;
  list: WorkerList;
  locked: boolean;
}) {
  const client = useQueryClient();
  const save = useMutation({
    mutationFn: (checked: boolean) => setTeamMode(slug, teamModeFor(checked)),
    onSettled: () => client.invalidateQueries({ queryKey: keys.workers(slug) }),
  });
  return (
    <div className="flex min-w-0 flex-col gap-6">
      <Checkbox
        label={COMPACT_TEAM_LABEL}
        hint={COMPACT_TEAM_HINT}
        checked={list.team.mode === "compact"}
        disabled={locked || save.isPending}
        onCheckedChange={(checked) => {
          save.mutate(checked);
        }}
      />
      <p role="status" className="text-14 text-text-2">
        {save.isPending ? "Saving the team mode…" : teamModeText(list.team)}
      </p>
      {save.isError ? (
        <ErrorNote failure={settingsFailure(save.error)} />
      ) : null}
    </div>
  );
}

/** Like the team mode, the checkbox shows the saved setting until the daemon answers. */
function KnowledgeRow({
  slug,
  list,
  locked,
}: {
  slug: string;
  list: WorkerList;
  locked: boolean;
}) {
  const client = useQueryClient();
  const save = useMutation({
    mutationFn: (checked: boolean) => setKnowledgeSwitch(slug, checked),
    onSettled: () =>
      Promise.all([
        client.invalidateQueries({ queryKey: keys.workers(slug) }),
        client.invalidateQueries({ queryKey: keys.knowledge(slug) }),
      ]),
  });
  return (
    <div className="flex min-w-0 flex-col gap-6">
      <Checkbox
        label={KNOWLEDGE_LABEL}
        hint={KNOWLEDGE_HINT}
        checked={list.knowledge.enabled}
        disabled={locked || save.isPending}
        onCheckedChange={(checked) => {
          save.mutate(checked);
        }}
      />
      <p role="status" className="text-14 text-text-2">
        {save.isPending
          ? "Saving the knowledge setting…"
          : knowledgeText(list.knowledge)}
      </p>
      {save.isError ? (
        <ErrorNote failure={settingsFailure(save.error)} />
      ) : null}
    </div>
  );
}

export function AgentPanel({
  slug,
  canWrite,
  className,
}: {
  slug: string;
  canWrite: boolean;
  className: string;
}) {
  const workers = useQuery(workersQuery(slug));
  const client = useQueryClient();
  const reconnecting = useLiveStatus().state === "reconnecting";
  const accountPending = useAnyAccountPending(slug);
  const ompModels = useQuery({
    ...ompModelsQuery(slug),
    enabled: workers.data?.roles.some((entry) => entry.role === "reviewer"),
  });
  const [changes, setChanges] = useState<RoleSettingsChange[]>([]);
  const [confirmed, setConfirmed] = useState(false);
  const save = useMutation({
    mutationFn: () =>
      setAgentSettings(slug, {
        roles: changes,
        confirm_provider_change: confirmed,
      }),
    onSuccess: () => {
      setChanges([]);
    },
    onSettled: () => {
      setConfirmed(false);
      return Promise.all([
        client.invalidateQueries({ queryKey: keys.workers(slug) }),
        client.invalidateQueries({ queryKey: keys.needsYou(slug) }),
      ]);
    },
  });
  if (workers.isPending) return <Skeleton />;
  const list = workers.data;
  if (!list || !list.limits || !list.roles.length) {
    return (
      <FailurePanel
        title={
          workers.isError
            ? "Could not load the role settings"
            : "Role settings unknown"
        }
        text={
          workers.isError
            ? settingsFailure(workers.error).text
            : "fold could not read .fold/config.toml. Check the file, then try again."
        }
        code={apiErrorCode(workers.error)}
        action={
          <Button
            icon={<RefreshCw aria-hidden="true" size={16} />}
            pending={workers.isFetching}
            pendingLabel="Loading role settings…"
            onClick={() => void workers.refetch()}
          >
            Try again
          </Button>
        }
      />
    );
  }
  const locked =
    !canWrite ||
    workers.isFetching ||
    workers.isStale ||
    workers.isError ||
    reconnecting ||
    save.isPending ||
    accountPending;
  const conflict = changes.some((change) => conflictingRole(list, change));
  const blockedChange = changes.some((change) => {
    const entry = list.roles.find((row) => row.role === change.role);
    return (
      !entry || blockedRole(list, entry, change.runtime, change.model) !== null
    );
  });
  const consent = consentText(list, changes, roleName);
  const unnamed = changes.filter((change) => missingModel(list, change));
  const update = (next: RoleSettingsChange[]) => {
    setConfirmed(false);
    save.reset();
    setChanges(next.filter(changesRole));
  };
  return (
    <div className={`${className} wrap-anywhere`}>
      <TeamModeRow
        slug={slug}
        list={list}
        locked={
          !canWrite || workers.isFetching || workers.isError || reconnecting
        }
      />
      <KnowledgeRow
        slug={slug}
        list={list}
        locked={
          !canWrite || workers.isFetching || workers.isError || reconnecting
        }
      />
      {list.roles.map((entry) => (
        <RoleRow
          key={entry.role}
          slug={slug}
          entry={entry}
          list={list}
          draft={changes.find((change) => change.role === entry.role)}
          disabled={locked || conflict}
          repairLocked={
            !canWrite || workers.isFetching || workers.isError || reconnecting
          }
          omp={
            ompModels.isError
              ? { models: [], problem: "fold could not list omp's models." }
              : ompModels.data
          }
          onChange={(change) => {
            update([
              ...changes.filter((row) => row.role !== entry.role),
              change,
            ]);
          }}
        />
      ))}
      {conflict && !save.isPending ? (
        <div className="flex flex-col items-start gap-8">
          <p role="alert" className="text-14 text-warn">
            Settings or accounts changed. Review the current choices before
            saving your edits.
          </p>
          <Button
            size="sm"
            disabled={locked}
            onClick={() => {
              update(
                changes.flatMap((change) => {
                  const current = list.roles.find(
                    (entry) => entry.role === change.role,
                  );
                  return current
                    ? [
                        changeRole(
                          list,
                          current,
                          change.runtime,
                          change.model,
                          change.effort,
                        ),
                      ]
                    : [];
                }),
              );
            }}
          >
            Review latest choices
          </Button>
        </div>
      ) : consent ? (
        <Checkbox
          checked={confirmed}
          disabled={locked}
          onCheckedChange={setConfirmed}
          label={consent}
        />
      ) : null}
      <div className="flex flex-wrap items-center gap-12">
        <Button
          variant="primary"
          disabled={
            locked ||
            !changes.length ||
            conflict ||
            blockedChange ||
            unnamed.length > 0 ||
            (consent !== null && !confirmed)
          }
          pending={save.isPending}
          pendingLabel="Saving agent settings…"
          onClick={() => {
            save.mutate();
          }}
        >
          Save changes
        </Button>
        {changes.length ? (
          <Button
            disabled={save.isPending}
            onClick={() => {
              update([]);
            }}
          >
            Discard changes
          </Button>
        ) : null}
        <HrefLink
          href={projectPath(slug, "agents")}
          className="text-14 text-text underline underline-offset-2"
        >
          View assignments in Agents
        </HrefLink>
      </div>
      {unnamed.length ? (
        <p className="text-14 text-text-2">
          Enter a model for{" "}
          {unnamed.map((change) => roleName(change.role)).join(", ")}.
        </p>
      ) : null}
      <p role="status" className="text-14 text-text-2 empty:hidden">
        {reconnecting || workers.isError
          ? "Updates paused. Check the settings after reconnecting."
          : workers.isFetching
            ? "Refreshing settings…"
            : save.isSuccess
              ? "Role settings saved for new assignments."
              : null}
      </p>
      {save.isError ? (
        <ErrorNote failure={settingsFailure(save.error)} />
      ) : null}
    </div>
  );
}
