import * as DropdownMenu from "@radix-ui/react-dropdown-menu";
import {
  useInfiniteQuery,
  type InfiniteData,
  type UseInfiniteQueryResult,
} from "@tanstack/react-query";
import { useRouter } from "@tanstack/react-router";
import {
  ChevronDown,
  Clock,
  Filter,
  ListChecks,
  RefreshCw,
  Search,
} from "lucide-react";
import { useState } from "react";
import type {
  CheckRunList,
  ListedCheckRun,
  QueuedCheckRun,
} from "@/api/checkRuns";
import { apiErrorCode } from "@/api/errors";
import { checkRunListQuery } from "@/api/queries";
import { HrefLink } from "@/app/HrefLink";
import { Chip } from "@/components/badge/Chip";
import { FILTER_COUNT_CLASSES } from "@/components/badge/chips";
import { FilterChips } from "@/components/badge/FilterChips";
import { Button } from "@/components/button/Button";
import { Id } from "@/components/id/Id";
import { MenuTick } from "@/components/overlay/MenuTick";
import { menuContent, menuItem } from "@/components/overlay/menuStyles";
import { EmptyPanel } from "@/components/states/EmptyPanel";
import { ErrorBanner } from "@/components/states/ErrorBanner";
import { FailurePanel } from "@/components/states/FailurePanel";
import { Skeleton } from "@/components/states/Skeleton";
import { TABLE_LINK_ROW, TABLE_ROW } from "@/components/table/tableStyles";
import { formatDateTime, formatSince } from "@/format/time";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { useNow } from "@/live/useNow";
import { ActorText } from "@/people/ActorText";
import { PersonName } from "@/people/PersonName";
import { idHref } from "@/routes/paths";
import { RUN_ICONS } from "../proposals/checkIcons";
import {
  durationText,
  hasRunning,
  kindText,
  queuePlace,
  queueTimes,
  queueWaitParts,
  queuedKey,
  rowTitle,
  runNote,
  subjectParts,
} from "./rows";
import {
  PURPOSES,
  PURPOSE_LABELS,
  STAGES,
  STAGE_LABELS,
  STATES,
  STATE_LABELS,
  activeFilters,
  isNarrowed,
  searchTarget,
  type ChecksSearch,
} from "./search";
import { SubjectLine } from "./SubjectLine";

interface ChecksScreenProps {
  slug: string;
  search: ChecksSearch;
  onSearch: (next: ChecksSearch) => void;
}

const PAGE = "flex flex-col gap-16 px-16 pt-20 pb-28 md:px-24";
const MENU_HEAD =
  "px-10 pt-8 pb-4 font-title text-13 font-semibold text-text-2";
const MENU_ROW = cn(menuItem, "gap-10");
const ROW = "flex items-start gap-12 px-14 py-12";
const META = "text-13 text-text-2";
const SEARCH_HINT_ID = "checks-search-hint";

/** One radio group of the Filter menu; its `Any` item turns the filter off. */
function MenuGroup<T extends string>({
  label,
  values,
  labels,
  value,
  onPick,
}: {
  label: string;
  values: readonly T[];
  labels: Record<T, string>;
  value: T | undefined;
  onPick: (next: T | undefined) => void;
}) {
  return (
    <>
      <DropdownMenu.Label className={MENU_HEAD}>{label}</DropdownMenu.Label>
      <DropdownMenu.RadioGroup
        value={value ?? "any"}
        onValueChange={(picked) => {
          onPick(values.find((candidate) => candidate === picked));
        }}
      >
        <DropdownMenu.RadioItem
          value="any"
          className={MENU_ROW}
          onSelect={(event) => {
            event.preventDefault();
          }}
        >
          <MenuTick />
          Any
        </DropdownMenu.RadioItem>
        {values.map((candidate) => (
          <DropdownMenu.RadioItem
            key={candidate}
            value={candidate}
            className={MENU_ROW}
            onSelect={(event) => {
              event.preventDefault();
            }}
          >
            <MenuTick />
            {labels[candidate]}
          </DropdownMenu.RadioItem>
        ))}
      </DropdownMenu.RadioGroup>
    </>
  );
}

/** The state, stage and purpose filters in one menu that stays open while the reader picks. */
function FilterMenu({
  search,
  onSearch,
}: {
  search: ChecksSearch;
  onSearch: (next: ChecksSearch) => void;
}) {
  const active = [search.state, search.stage, search.purpose].filter(
    (value) => value !== undefined,
  ).length;
  return (
    <DropdownMenu.Root modal={false}>
      <DropdownMenu.Trigger asChild>
        <Button icon={<Filter aria-hidden="true" size={16} />}>
          Filter
          {active > 0 ? (
            <span className={FILTER_COUNT_CLASSES}>
              {active}
              <span className="sr-only"> active</span>
            </span>
          ) : null}
          <ChevronDown aria-hidden="true" size={14} className="text-text-2" />
        </Button>
      </DropdownMenu.Trigger>
      <DropdownMenu.Portal>
        <DropdownMenu.Content
          align="end"
          sideOffset={8}
          className={cn(menuContent, "w-menu max-w-(--width-popover-max)")}
        >
          <MenuGroup
            label="Status"
            values={STATES}
            labels={STATE_LABELS}
            value={search.state}
            onPick={(state) => {
              onSearch({ ...search, state });
            }}
          />
          <MenuGroup
            label="Stage"
            values={STAGES}
            labels={STAGE_LABELS}
            value={search.stage}
            onPick={(stage) => {
              onSearch({ ...search, stage });
            }}
          />
          <MenuGroup
            label="Kind"
            values={PURPOSES}
            labels={PURPOSE_LABELS}
            value={search.purpose}
            onPick={(purpose) => {
              onSearch({ ...search, purpose });
            }}
          />
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu.Root>
  );
}

/** The box that takes an id: a run id opens the run, any other id it takes sets its filter. */
function SearchBox({
  slug,
  search,
  onSearch,
}: {
  slug: string;
  search: ChecksSearch;
  onSearch: (next: ChecksSearch) => void;
}) {
  const router = useRouter();
  const [text, setText] = useState("");
  const [unknown, setUnknown] = useState(false);
  return (
    <form
      role="search"
      className="flex min-w-0 flex-col gap-4 sm:flex-1"
      onSubmit={(event) => {
        event.preventDefault();
        const target = searchTarget(slug, search, text);
        setUnknown(target.kind === "none" && text.trim() !== "");
        if (target.kind === "run") {
          void router.navigate({ href: target.href });
        } else if (target.kind === "filter") {
          setText("");
          onSearch(target.search);
        }
      }}
    >
      <label className="flex min-w-0 items-center gap-10 rounded-m bg-surface px-14 py-10 has-[input:focus-visible]:outline-2 has-[input:focus-visible]:outline-offset-2 has-[input:focus-visible]:outline-accent">
        <Search aria-hidden="true" size={16} className="shrink-0 text-text-2" />
        <input
          type="search"
          aria-label="Find runs by id"
          aria-describedby={unknown ? SEARCH_HINT_ID : undefined}
          aria-invalid={unknown}
          placeholder="Find by id: C-824, P-358, T-367, rb-2, r374 or cr-12"
          value={text}
          onChange={(event) => {
            setText(event.target.value);
            setUnknown(false);
          }}
          className="min-w-0 flex-1 bg-transparent text-15 leading-tight text-text outline-none placeholder:text-text-2"
        />
      </label>
      {unknown ? (
        <p id={SEARCH_HINT_ID} role="status" className="text-13 text-bad">
          Type a run, task, proposal, change, batch or revision id.
        </p>
      ) : null}
    </form>
  );
}

function RunRow({
  slug,
  run,
  now,
  search,
  onSearch,
}: {
  slug: string;
  run: ListedCheckRun;
  now: number;
  search: ChecksSearch;
  onSearch: (next: ChecksSearch) => void;
}) {
  const state = RUN_ICONS[run.state];
  const Icon = state.icon;
  const note = runNote(run);
  const subject = subjectParts(run);
  const duration = durationText(run, now);
  return (
    <li className={cn(TABLE_LINK_ROW, ROW)} data-run={run.id}>
      <Icon
        role="img"
        aria-label={state.label}
        size={18}
        className={cn("mt-2 shrink-0", state.className)}
      />
      <div className="flex min-w-0 flex-1 flex-col gap-2">
        <HrefLink
          href={idHref(slug, "checkrun", run.id)}
          className={cn(
            "min-w-0 rounded-s text-15 leading-tight font-semibold wrap-anywhere text-text hover:underline",
            focusRing,
          )}
        >
          {rowTitle(run)}
        </HrefLink>
        <span className={META}>
          {subject.length === 0 ? null : (
            <>
              <SubjectLine slug={slug} parts={subject} /> ·{" "}
            </>
          )}
          {kindText(run)} · <Id>{run.id}</Id> · started by{" "}
          <button
            type="button"
            aria-label={`Show only runs started by ${run.started_by}`}
            onClick={() => {
              onSearch({ ...search, actor: run.started_by });
            }}
            className={cn("rounded-s hover:underline", focusRing)}
          >
            <PersonName name={run.started_by} />
          </button>
        </span>
        {note === null ? null : (
          <span className="text-13 text-text">
            <ActorText segments={note} />
          </span>
        )}
      </div>
      <div className="flex shrink-0 flex-col items-end gap-4 text-13 text-text-2 tabular-nums">
        <button
          type="button"
          aria-label={`Show only runs on base ${run.base}`}
          onClick={() => {
            onSearch({ ...search, base: run.base });
          }}
          className={cn("rounded-pill", focusRing)}
        >
          <Chip>{run.base}</Chip>
        </button>
        <span title={formatDateTime(run.created_at)}>
          {formatSince(now, run.created_at)}
        </span>
        {duration === null ? null : (
          <span aria-label={`Duration ${duration}`}>{duration}</span>
        )}
      </div>
    </li>
  );
}

function QueuedRow({
  slug,
  row,
  now,
}: {
  slug: string;
  row: QueuedCheckRun;
  now: number;
}) {
  const subject = subjectParts(row);
  const times = queueTimes(row, now);
  return (
    <li className={cn(TABLE_ROW, ROW)}>
      <Clock
        role="img"
        aria-label="queued"
        size={18}
        className="mt-2 shrink-0 text-text-2"
      />
      <div className="flex min-w-0 flex-1 flex-col gap-2">
        <span className="text-15 leading-tight font-semibold wrap-anywhere text-text">
          {rowTitle(row)}
        </span>
        <span className={META}>
          {subject.length === 0 ? null : (
            <>
              <SubjectLine slug={slug} parts={subject} /> ·{" "}
            </>
          )}
          {queuePlace(row)} · asked by <PersonName name={row.started_by} />
        </span>
        <span className="text-13 text-text">
          <SubjectLine slug={slug} parts={queueWaitParts(row)} />
          {times.map((time) => ` · ${time}`).join("")}
        </span>
      </div>
    </li>
  );
}

export function ChecksScreen({ slug, search, onSearch }: ChecksScreenProps) {
  const list = useInfiniteQuery(checkRunListQuery(slug, search));
  const pages = list.data?.pages ?? [];
  const runs = pages.flatMap((page) => page.runs);
  const queued = pages[0]?.queued ?? [];
  const now = useNow(true, hasRunning(runs) ? 1_000 : 30_000);

  return (
    <div className={PAGE}>
      <div className="flex flex-col gap-4">
        <h1 className="text-24 leading-tight font-semibold text-text">
          Checks
        </h1>
        <p className="max-w-measure text-15 text-text-2">
          Every check run of the project, newest first, and the integrations
          that wait for their run.
        </p>
      </div>
      <div className="flex flex-wrap items-start gap-8">
        <SearchBox slug={slug} search={search} onSearch={onSearch} />
        <FilterMenu search={search} onSearch={onSearch} />
      </div>
      <FilterChips
        filters={activeFilters(search)}
        onRemove={(filter) => {
          onSearch(filter.without);
        }}
      />
      <ChecksBody
        slug={slug}
        list={list}
        runs={runs}
        queued={queued}
        now={now}
        search={search}
        onSearch={onSearch}
      />
    </div>
  );
}

function ChecksBody({
  slug,
  list,
  runs,
  queued,
  now,
  search,
  onSearch,
}: {
  slug: string;
  list: UseInfiniteQueryResult<InfiniteData<CheckRunList>>;
  runs: readonly ListedCheckRun[];
  queued: readonly QueuedCheckRun[];
  now: number;
  search: ChecksSearch;
  onSearch: (next: ChecksSearch) => void;
}) {
  if (list.isPending) {
    return <Skeleton />;
  }
  if (list.data === undefined) {
    return (
      <FailurePanel
        title="The check runs could not load."
        text="The daemon answered with an error. Nothing is lost; try again."
        code={apiErrorCode(list.error)}
        action={
          <Button
            size="sm"
            icon={<RefreshCw aria-hidden="true" size={14} />}
            onClick={() => void list.refetch()}
          >
            Retry
          </Button>
        }
      />
    );
  }
  if (runs.length === 0 && queued.length === 0) {
    return (
      <EmptyPanel
        icon={ListChecks}
        title={isNarrowed(search) ? "No run matches" : "No check runs yet"}
      >
        {isNarrowed(search)
          ? "Change or clear the filters to see more runs."
          : "A run appears here when fold runs the checks of a workspace, a proposal or an integration."}
      </EmptyPanel>
    );
  }
  return (
    <>
      {queued.length === 0 ? null : (
        <section
          aria-labelledby="checks-queued"
          className="flex flex-col gap-8"
        >
          <h2 id="checks-queued" className="text-18 font-semibold text-text">
            Waiting for a run
          </h2>
          <ul className="overflow-hidden rounded-m bg-surface">
            {queued.map((row) => (
              <QueuedRow key={queuedKey(row)} slug={slug} row={row} now={now} />
            ))}
          </ul>
        </section>
      )}
      {runs.length === 0 ? null : (
        <ul
          aria-label="Check runs"
          className="overflow-hidden rounded-m bg-surface"
        >
          {runs.map((run) => (
            <RunRow
              key={run.id}
              slug={slug}
              run={run}
              now={now}
              search={search}
              onSearch={onSearch}
            />
          ))}
        </ul>
      )}
      {list.isFetchNextPageError ? (
        <ErrorBanner
          className="rounded-m"
          title="The next runs could not load."
          message="Nothing is lost; try again."
          onRetry={() => void list.fetchNextPage()}
        />
      ) : list.hasNextPage ? (
        <div className="flex justify-center">
          <Button
            pending={list.isFetchingNextPage}
            pendingLabel="Loading runs"
            onClick={() => void list.fetchNextPage()}
          >
            Load more
          </Button>
        </div>
      ) : null}
    </>
  );
}
