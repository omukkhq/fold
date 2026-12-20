import * as RadixTabs from "@radix-ui/react-tabs";
import { skipToken, useQuery, useSuspenseQuery } from "@tanstack/react-query";
import { Bot, SearchX, Terminal, UserPlus } from "lucide-react";
import { useState } from "react";
import { boardCards, boardQuery } from "@/api/board";
import { keys } from "@/api/keys";
import {
  agentsQuery,
  reviewBatchesQuery,
  sessionQuery,
  workerQuestionsQuery,
  workersQuery,
} from "@/api/queries";
import { labelsQuery } from "@/api/tasks";
import {
  switchPendingLabel,
  waitingAgents,
  waitingReset,
  waitsForLogin,
} from "@/app/limitActionsModel";
import { HrefLink } from "@/app/HrefLink";
import { LimitActions } from "@/app/LimitActions";
import { SwitchProgress } from "@/app/SwitchProgress";
import { projectPath } from "@/routes/paths";
import { Button } from "@/components/button/Button";
import { TAB_BY_STATE, TAB_LIST } from "@/components/overlay/tabStyles";
import {
  SEGMENT_LIST,
  segmentClasses,
} from "@/components/segments/segmentStyles";
import { ErrorBanner } from "@/components/states/ErrorBanner";
import { ReconnectingBanner } from "@/components/states/ReconnectingBanner";
import { Skeleton } from "@/components/states/Skeleton";
import { CostTab } from "@/features/cost/CostTab";
import { COST_RANGES } from "@/features/cost/cost";
import type { ProviderAccount, WorkerList } from "@/api/workers";
import {
  ANTHROPIC,
  projectAccount,
  providerName,
} from "@/features/settings/accountModel";
import {
  useAccountStatus,
  useAnyAccountPending,
} from "@/features/settings/useAccountSelection";
import { ErrorNote } from "@/features/workers/parts";
import { PermissionPanel } from "@/features/workers/PermissionPanel";
import { StartLeadDialog } from "@/features/workers/StartLeadDialog";
import { StartQueue } from "@/features/workers/StartQueue";
import { TeamTable } from "@/features/workers/TeamTable";
import {
  askingRow,
  filterTeam,
  hasNoLeads,
  isEmptyTeam,
  mainAgentName,
  teamAccounts,
  teamGroups,
} from "@/features/workers/team";
import { teamScopeNote } from "@/features/workers/scope";
import {
  type AgentsSearch,
  costFilter,
  costSearch,
  teamFilter,
  teamSearch,
} from "@/features/workers/search";
import { TeamFilters } from "@/features/workers/TeamFilters";
import { EmptyPanel } from "@/components/states/EmptyPanel";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import type { WorkerSteps } from "@/live/apply";
import { useLiveRetry } from "@/live/retry";
import { useLiveStatus } from "@/live/status";
import { useNow } from "@/live/useNow";

const NO_STEPS: WorkerSteps = {};

/** The selection of one provider other than Anthropic, with its own switch under way. */
function ProviderLine({
  slug,
  view,
  stale,
}: {
  slug: string;
  view: ProviderAccount;
  stale: boolean;
}) {
  const status = useAccountStatus(slug, view.provider);
  return (
    <p>
      {providerName(view.provider)} · {stale ? "Last selection" : "Selected"}{" "}
      <span className="font-semibold text-text">{view.account}</span>
      {view.accounts.includes(view.account)
        ? null
        : " · Not available on this host"}
      <span role="status">
        {status.pending !== undefined
          ? ` · ${switchPendingLabel(status.pending)}`
          : null}
      </span>
    </p>
  );
}

/** The switch that a wait of one provider's workers offers, or the refusal of the last one. */
function ProviderSwitch({
  slug,
  list,
  view,
  now,
  named,
  refreshing,
}: {
  slug: string;
  list: WorkerList;
  view: ProviderAccount;
  now: number;
  /** Only a named human retries the failed agents of a switch. */
  named: boolean;
  refreshing: boolean;
}) {
  const status = useAccountStatus(slug, view.provider);
  const waiting = waitingAgents(list, view.provider);
  if (waiting.length > 0 && view.account) {
    const reset = waitingReset(list, view.provider, now);
    return (
      <LimitActions
        key={`${slug}:${view.provider}:${view.account}`}
        slug={slug}
        provider={view.provider}
        selected={view.account}
        accounts={view.accounts.filter((name) => name !== view.account)}
        waiting={waiting}
        wait={{ reset, login: waitsForLogin(list, view.provider) }}
        refreshing={refreshing}
      />
    );
  }
  return (
    <>
      <SwitchProgress
        slug={slug}
        provider={view.provider}
        view={view}
        named={named}
        disabled={refreshing || status.pending !== undefined}
      />
      {status.failure ? <ErrorNote failure={status.failure} /> : null}
    </>
  );
}

export function AgentsScreen({
  slug,
  search,
  onSearch,
}: {
  slug: string;
  search: AgentsSearch;
  onSearch: (next: AgentsSearch) => void;
}) {
  const list = useSuspenseQuery(workersQuery(slug));
  const workers = list.data;
  const selection = projectAccount(workers, ANTHROPIC);
  const others =
    workers.limits === null
      ? []
      : workers.providers.filter((entry) => entry.provider !== ANTHROPIC);
  const live = useLiveStatus();
  const retry = useLiveRetry();
  const account = useAccountStatus(slug, ANTHROPIC);
  const anyPending = useAnyAccountPending(slug);
  const stale =
    live.state === "reconnecting" || list.isRefetchError || list.isStale;
  const { data: agents } = useSuspenseQuery(agentsQuery(slug));
  const now = useNow(true, 30_000);
  const questions = useQuery(workerQuestionsQuery(slug));
  const batches = useQuery(reviewBatchesQuery(slug));
  const board = useQuery(boardQuery(slug));
  const labels = useQuery(labelsQuery(slug));
  const session = useQuery(sessionQuery());
  // Worker steps are written only by the event stream, so this query observes the cache and never fetches.
  const steps = useQuery<WorkerSteps>({
    queryKey: keys.workerSteps(slug),
    queryFn: skipToken,
  });
  const [starting, setStarting] = useState(false);
  const human = session.isError ? null : (session.data?.human ?? null);
  const open = questions.data ?? [];
  const groups = teamGroups({
    workers,
    stale,
    checkingSettings:
      list.isFetching ||
      !questions.isSuccess ||
      questions.isFetching ||
      questions.isStale ||
      anyPending,
    checkingBatches:
      !batches.isSuccess || batches.isFetching || batches.isStale,
    agents,
    questions: open,
    steps: steps.data ?? NO_STEPS,
    batches: batches.data ?? [],
    cards: board.data ? boardCards(board.data) : [],
    labels: labels.data ?? [],
    human,
  });
  const scope = teamScopeNote(agents, workers.workers);
  const filter = teamFilter(search);
  const shown = filterTeam(groups, filter);
  const asking = search.question;
  const tab = search.tab ?? "team";
  const range = search.range ?? "all";
  // Only a named human starts a lead, so the controls wait for a name.
  const startLead =
    human === null
      ? null
      : () => {
          setStarting(true);
        };

  return (
    <div className="flex flex-col">
      <div className="flex flex-col gap-16 px-16 pt-20 pb-24 md:px-24">
        <div className="flex items-start justify-between gap-16">
          <div className="flex flex-col gap-4">
            <h1 className="text-24 leading-tight font-semibold text-text">
              Agents
            </h1>
            <p className="max-w-measure text-15 text-text-2">
              The main agent, the area leads, the review lead and their
              short-lived workers. fold starts, watches and stops every worker;
              the agents decide what to start.
            </p>
          </div>
          {startLead === null ? null : (
            <Button
              icon={<UserPlus aria-hidden="true" size={16} />}
              onClick={startLead}
            >
              Start a lead
            </Button>
          )}
        </div>
        <RadixTabs.Root
          value={tab}
          onValueChange={(value) => {
            onSearch(
              value === "cost"
                ? costSearch(search, costFilter(search))
                : teamSearch({}, teamFilter(search)),
            );
          }}
          className="flex flex-col gap-16"
        >
          <div className="flex flex-wrap items-center justify-between gap-12">
            <RadixTabs.List aria-label="Agents view" className={TAB_LIST}>
              <RadixTabs.Trigger
                value="team"
                className={cn(TAB_BY_STATE, focusRing)}
              >
                Team
              </RadixTabs.Trigger>
              <RadixTabs.Trigger
                value="cost"
                className={cn(TAB_BY_STATE, focusRing)}
              >
                Cost
              </RadixTabs.Trigger>
            </RadixTabs.List>
            {tab === "cost" ? (
              <div role="group" aria-label="Range" className={SEGMENT_LIST}>
                {COST_RANGES.map((option) => (
                  <button
                    key={option.value}
                    type="button"
                    aria-pressed={range === option.value}
                    onClick={() => {
                      onSearch({
                        ...costSearch(search, costFilter(search)),
                        range:
                          option.value === "all" ? undefined : option.value,
                      });
                    }}
                    className={cn(
                      segmentClasses(range === option.value),
                      focusRing,
                    )}
                  >
                    {option.label}
                  </button>
                ))}
              </div>
            ) : (
              <HrefLink
                href={`${projectPath(slug, "settings")}#agents`}
                className={cn(
                  "text-14 text-text underline underline-offset-2",
                  focusRing,
                )}
              >
                Role settings
              </HrefLink>
            )}
          </div>
          <RadixTabs.Content
            value="team"
            className={cn("flex flex-col gap-16", focusRing)}
          >
            {live.state === "reconnecting" ? (
              <ReconnectingBanner
                shown="worker accounts"
                asOf={list.dataUpdatedAt}
                now={now}
                retryAt={live.retryAt ?? undefined}
                onRetry={retry}
              />
            ) : null}
            {list.isRefetchError ? (
              <ErrorBanner
                title="Could not refresh workers."
                message="The account and process details may be out of date."
                onRetry={() => void list.refetch()}
              />
            ) : null}
            <div className="flex flex-col gap-4 text-14 wrap-anywhere text-text-2">
              <p>
                {selection === null ? (
                  "Selection unknown · Check .fold/config.toml"
                ) : (
                  <>
                    Anthropic · {stale ? "Last selection" : "Selected"}{" "}
                    <span className="font-semibold text-text">
                      {selection.account}
                    </span>
                    {selection.account &&
                    selection.accounts.includes(selection.account)
                      ? null
                      : " · Not available on this host"}
                  </>
                )}
                {workers.pause.paused_since !== null
                  ? " · Project paused"
                  : null}
                <span role="status">
                  {account.pending !== undefined
                    ? ` · ${switchPendingLabel(account.pending)}`
                    : null}
                </span>
                {list.isFetching && account.pending === undefined
                  ? " · Refreshing worker status…"
                  : null}
              </p>
              {others.map((view) => (
                <ProviderLine
                  key={view.provider}
                  slug={slug}
                  view={view}
                  stale={stale}
                />
              ))}
              <p>
                Worker accounts and launch models show how fold started the
                process. They do not confirm the provider login or the model
                that answered.{" "}
                <HrefLink
                  href={`${projectPath(slug, "settings")}#accounts`}
                  className={cn(
                    "text-text underline underline-offset-2",
                    focusRing,
                  )}
                >
                  Manage accounts
                </HrefLink>
              </p>
            </div>
            {[...(selection ? [selection] : []), ...others].map((view) => (
              <ProviderSwitch
                key={view.provider}
                slug={slug}
                list={workers}
                view={view}
                now={now}
                named={human !== null}
                refreshing={stale || list.isFetching}
              />
            ))}
            {isEmptyTeam(groups) ? (
              <EmptyTeam onStartLead={startLead} />
            ) : (
              <div className="flex flex-col gap-16">
                <StartQueue queue={workers.queue} now={now} />
                <TeamFilters
                  accounts={teamAccounts(groups)}
                  filter={filter}
                  onFilter={(next) => {
                    onSearch(teamSearch(search, next));
                  }}
                />
                <div className="flex flex-col gap-16 lg:flex-row lg:items-start">
                  {shown.length === 0 ? (
                    <EmptyPanel
                      icon={SearchX}
                      title="No agents match the filters"
                      className="min-w-0 flex-1"
                      action={
                        <Button
                          onClick={() => {
                            onSearch(teamSearch(search, {}));
                          }}
                        >
                          Clear filters
                        </Button>
                      }
                    >
                      Choose another account or show every agent.
                    </EmptyPanel>
                  ) : (
                    <TeamTable
                      slug={slug}
                      groups={shown}
                      human={human}
                      noLeads={hasNoLeads(groups)}
                      mainName={mainAgentName(groups)}
                      onStartLead={startLead}
                    />
                  )}
                  {asking === undefined ? null : (
                    <PermissionPanel
                      key={asking}
                      slug={slug}
                      id={asking}
                      open={open}
                      row={askingRow(groups, open, asking)}
                      human={human}
                      now={now}
                      onClose={() => {
                        onSearch(teamSearch({}, filter));
                      }}
                    />
                  )}
                </div>
                {scope === null ? null : (
                  <p className="text-13 text-text-2">{scope}</p>
                )}
              </div>
            )}
          </RadixTabs.Content>
          <RadixTabs.Content value="cost" className={focusRing}>
            {tab === "cost" ? (
              <CostTab
                slug={slug}
                range={range}
                filter={costFilter(search)}
                onFilter={(next) => {
                  onSearch(costSearch(search, next));
                }}
              />
            ) : null}
          </RadixTabs.Content>
        </RadixTabs.Root>
        <StartLeadDialog
          slug={slug}
          open={starting}
          onOpenChange={setStarting}
          areas={workers.areas}
          roles={workers.roles}
          labels={labels.data ?? []}
        />
      </div>
    </div>
  );
}

function EmptyTeam({ onStartLead }: { onStartLead: (() => void) | null }) {
  return (
    <section
      aria-label="No agents yet"
      className="flex flex-col items-center gap-12 rounded-m bg-surface px-24 py-40 text-center"
    >
      <Bot aria-hidden="true" size={28} className="text-text-2" />
      <h2 className="text-18 leading-tight font-semibold text-text">
        No agents yet
      </h2>
      <p className="max-w-measure text-15 text-text-2">
        The main agent is your own Claude Code session. Run this in a terminal
        of the project, then ask it to plan the work. It starts the leads.
      </p>
      <p className="flex items-center gap-10 rounded-m bg-fill px-14 py-8">
        <Terminal aria-hidden="true" size={16} className="text-text-2" />
        <code className="font-mono text-14 text-text">fld claude</code>
      </p>
      {onStartLead === null ? null : (
        <div className="flex items-center gap-10">
          <span className="text-13 text-text-2">or</span>
          <Button
            variant="primary"
            icon={<UserPlus aria-hidden="true" size={16} />}
            onClick={onStartLead}
          >
            Start a lead
          </Button>
        </div>
      )}
      <p className="text-13 text-text-2">
        fold stops a worker when its work is done or it has been idle.
      </p>
    </section>
  );
}

export function AgentsPending() {
  return (
    <div className="flex flex-col gap-16 px-24 pt-20 pb-24">
      <Skeleton />
      <Skeleton />
      <Skeleton />
    </div>
  );
}
