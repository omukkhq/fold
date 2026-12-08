import { useQueries, useQuery } from "@tanstack/react-query";
import { Copy } from "lucide-react";
import { useState } from "react";
import type { CheckRun } from "@/api/proposals";
import { checkRunQuery } from "@/api/queries";
import { HrefLink } from "@/app/HrefLink";
import { Chip } from "@/components/badge/Chip";
import { Button } from "@/components/button/Button";
import { Id } from "@/components/id/Id";
import { Tooltip } from "@/components/overlay/Tooltip";
import { copyOutcome, type CopyState } from "@/components/mono/commitCopy";
import { EmptyPanel } from "@/components/states/EmptyPanel";
import { ErrorBanner } from "@/components/states/ErrorBanner";
import { Skeleton } from "@/components/states/Skeleton";
import { IdText } from "@/components/text/IdText";
import { formatSize } from "@/features/requests/present";
import { cn } from "@/lib/cn";
import { ActorText } from "@/people/ActorText";
import { focusRing } from "@/lib/focus";
import { runTime } from "./checkRunTime";
import {
  outcomeText,
  resultOf,
  runReasonLine,
  startWaitLine,
  waitLine,
} from "./checkRuns";
import {
  broke,
  chosenStep,
  firstError,
  runSteps,
  runDetail,
  runTitle,
  stepMeta,
  waitingItem,
  withLiveRuns,
  type RunItem,
} from "./runList";
import { OUTCOME_ICONS, RUN_ICONS, RUNNING_STEP } from "./checkIcons";
import { LogBox } from "./LogBox";
import { FailedLog, LiveLog, ReadFailure } from "./LogViews";
import { endLog, type LogViewKey } from "./logView";
import { StopRunButton } from "./StopRunButton";
import { showsStop } from "./stopRun";

function CopyLog({ log }: { log: string }) {
  const [state, setState] = useState<CopyState>("idle");
  return (
    <span className="inline-flex items-center gap-8">
      <Button
        size="sm"
        icon={<Copy aria-hidden="true" size={14} />}
        onClick={() => {
          void copyOutcome(log, navigator.clipboard).then(setState);
        }}
      >
        Copy log
      </Button>
      {state === "idle" ? null : (
        <span role="status" className="text-13 text-text-2">
          {state === "copied" ? "Copied." : "The browser refused the copy."}
        </span>
      )}
    </span>
  );
}

function RunWait({ run }: { run: CheckRun }) {
  const line = waitLine(run);
  if (line === null) return null;
  return (
    <p role="status" className="px-6 text-14 text-text-2">
      {line}
    </p>
  );
}

function RunReason({ run }: { run: CheckRun }) {
  const line = runReasonLine(run);
  if (line === null) return null;
  return (
    <p className="px-6 text-14 text-text">
      <ActorText segments={line} />
    </p>
  );
}

function RunTimeLabel({ run, now }: { run: CheckRun; now: number }) {
  const time = runTime(run, now);
  return (
    <Tooltip content={time.tooltip}>
      <span
        tabIndex={0}
        className={cn("ml-auto text-13 text-text-2", focusRing)}
      >
        {time.label}
      </span>
    </Tooltip>
  );
}

function LogPanel({
  slug,
  item,
  step,
}: {
  slug: string;
  item: RunItem;
  step: string;
}) {
  const query = useQuery(checkRunQuery(slug, item.run.id));
  const [view, setView] = useState<LogViewKey>("end");
  const listed = resultOf(item.run, step);
  const result = resultOf(query.data, step);
  const running =
    !result &&
    query.data?.state === "running" &&
    query.data.running?.name === step
      ? query.data.running
      : null;
  const spec = listed ? OUTCOME_ICONS[listed.outcome] : RUNNING_STEP;
  const Icon = spec.icon;
  const outcome = listed
    ? outcomeText(listed)
    : running
      ? `running · ${formatSize(running.log_bytes)} of output`
      : "running";
  const failed = result !== undefined && broke(result);
  const end = result ? endLog(result) : null;
  const error = end ? firstError(end.lines) : null;
  const showsEnd = !failed || view === "end";
  const stored =
    !end || end.lines.length === 0 ? (
      <EmptyPanel title="No log is stored">
        fold keeps no output of this command.
      </EmptyPanel>
    ) : (
      <LogBox text={end} anchors />
    );
  return (
    <section
      aria-label={`Log of ${step}`}
      className="flex min-w-0 flex-1 flex-col gap-12"
    >
      <div className="flex flex-wrap items-center gap-x-12 gap-y-6">
        <Icon
          aria-hidden="true"
          size={16}
          className={cn("shrink-0", spec.className)}
        />
        <h2 className="font-mono text-16 font-regular text-text">{step}</h2>
        <span className="text-13 text-text-2">
          <IdText text={`${outcome} · ${runDetail(item)}`} />
        </span>
        {showsEnd ? (
          <span className="flex flex-wrap items-center gap-8 md:ml-auto">
            {error === null ? null : (
              <Button
                size="sm"
                onClick={() => {
                  document
                    .getElementById(`log-line-${String(error)}`)
                    ?.scrollIntoView({ block: "center" });
                }}
              >
                Jump to first error
              </Button>
            )}
            {result && result.log !== "" ? <CopyLog log={result.log} /> : null}
          </span>
        ) : null}
      </div>
      {query.isPending ? (
        <Skeleton />
      ) : !query.data ? (
        <ReadFailure error={query.error} onRetry={() => void query.refetch()} />
      ) : (
        <>
          {query.isError ? (
            <ErrorBanner
              title="The newest output could not be read."
              message="The log below may be behind."
              onRetry={() => void query.refetch()}
              className="rounded-m"
            />
          ) : null}
          {running ? (
            <LiveLog
              slug={slug}
              run={item.run.id}
              running={running}
              wait={startWaitLine(query.data)}
            />
          ) : failed ? (
            <FailedLog
              slug={slug}
              run={item.run.id}
              check={step}
              view={view}
              onView={setView}
              end={stored}
            />
          ) : (
            stored
          )}
        </>
      )}
    </section>
  );
}

/** The log area of a running run that has no command yet: it shows what the run waits for. */
function WaitPanel({ item }: { item: RunItem }) {
  const line = startWaitLine(item.run);
  return (
    <section
      aria-label={`Log of ${item.run.id}`}
      className="flex min-w-0 flex-1 flex-col gap-12"
    >
      <EmptyPanel title="No command has started">
        {line ?? "The run has not started a command yet."}
      </EmptyPanel>
    </section>
  );
}

export interface CheckRunsViewProps {
  slug: string;
  /** At least one run, newest first. */
  items: readonly RunItem[];
  /** The run and step the address names; without them the view opens the running step of the newest run in progress, else the failed step of the newest failed run when no passed run is newer than it, else the newest run. */
  search: { run?: string; step?: string };
  /** The address of a step of a run, which the step rows link to. */
  stepHref: (run: string, step: string) => string;
  now: number;
  /** The signed-in human; null before the name prompt is answered. */
  human: string | null;
}

/** Each run with its steps on one side, and the log of the chosen step across the rest of the width. The Checks tab of a proposal and the screen of one check run both show runs through it. */
export function CheckRunsView({
  slug,
  items,
  search,
  stepHref,
  now,
  human,
}: CheckRunsViewProps) {
  const reads = useQueries({
    queries: items
      .filter((item) => item.run.state === "running")
      .map((item) => checkRunQuery(slug, item.run.id)),
    combine: (results) =>
      new Map(
        results.flatMap((result) =>
          result.data ? [[result.data.id, result.data] as const] : [],
        ),
      ),
  });
  const shown = withLiveRuns(items, reads);
  const chosen = chosenStep(shown, search);
  const chosenItem = shown.find((item) => item.run.id === chosen?.run);
  const waiting = chosen === null ? waitingItem(shown, search) : undefined;
  return (
    <div className="flex min-w-0 flex-col gap-24 px-16 pt-20 pb-28 md:px-24 lg:flex-row lg:items-start">
      <nav
        aria-label="Check runs"
        className="flex min-w-0 flex-col gap-12 lg:w-history lg:shrink-0"
      >
        {shown.map((item) => {
          const spec = RUN_ICONS[item.run.state];
          const Icon = spec.icon;
          return (
            <section
              key={item.run.id}
              aria-label={`${runTitle(item)} ${item.run.id}`}
              data-state={item.run.state}
              className="flex flex-col gap-6 rounded-m bg-surface px-10 pt-12 pb-10"
            >
              <div className="flex flex-wrap items-center gap-8 px-6">
                <Icon
                  role="img"
                  aria-label={spec.label}
                  size={16}
                  className={cn("shrink-0", spec.className)}
                />
                <h3 className="text-15 font-semibold text-text">
                  {runTitle(item)}
                </h3>
                <Id className="text-13 text-text-2">{item.run.id}</Id>
                {item.run.state === "running" ? <Chip>running</Chip> : null}
                <RunTimeLabel run={item.run} now={now} />
              </div>
              <RunReason run={item.run} />
              <RunWait run={item.run} />
              {showsStop(item.run, human) ? (
                <StopRunButton slug={slug} run={item.run.id} />
              ) : null}
              <ul className="flex flex-col gap-2">
                {runSteps(item.run).map(({ name, result }) => {
                  const step = result
                    ? OUTCOME_ICONS[result.outcome]
                    : RUNNING_STEP;
                  const StepIcon = step.icon;
                  const current =
                    chosen?.run === item.run.id && chosen.step === name;
                  return (
                    <li key={name}>
                      <HrefLink
                        href={stepHref(item.run.id, name)}
                        aria-current={current ? "true" : undefined}
                        data-outcome={result?.outcome ?? "running"}
                        className={cn(
                          "flex items-center gap-8 rounded-s px-8 py-6 hover:bg-sunken",
                          current && step.selected,
                          focusRing,
                        )}
                      >
                        <StepIcon
                          aria-hidden="true"
                          size={14}
                          className={cn("shrink-0", step.className)}
                        />
                        <span className="min-w-0 flex-1 truncate font-mono text-13 text-text">
                          {name}
                        </span>
                        <span className="shrink-0 text-13 text-text-2">
                          {result ? stepMeta(result) : "running"}
                        </span>
                      </HrefLink>
                    </li>
                  );
                })}
              </ul>
            </section>
          );
        })}
        {items.length > 1 ? (
          <p className="px-6 text-13 leading-normal text-text-2">
            Newest run first. The running step of the newest run in progress
            opens on its own, else the failed step of a failed run when no
            passed run is newer, else the newest run.
          </p>
        ) : null}
      </nav>
      {chosen && chosenItem ? (
        <LogPanel
          key={`${chosen.run}:${chosen.step}`}
          slug={slug}
          item={chosenItem}
          step={chosen.step}
        />
      ) : waiting ? (
        <WaitPanel item={waiting} />
      ) : null}
    </div>
  );
}
