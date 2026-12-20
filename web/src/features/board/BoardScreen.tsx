import { useContext, useLayoutEffect, useMemo, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import type { TaskStatus } from "@/api/board";
import { boardCards, boardQuery } from "@/api/board";
import { workersQuery } from "@/api/queries";
import { EmptyPanel } from "@/components/states/EmptyPanel";
import { ErrorBanner } from "@/components/states/ErrorBanner";
import { ReconnectingBanner } from "@/components/states/ReconnectingBanner";
import { cn } from "@/lib/cn";
import { useMediaQuery } from "@/lib/pageState";
import { useLiveRetry } from "@/live/retry";
import { useDataClock } from "@/live/useDataClock";
import { useLiveStatus } from "@/live/status";
import {
  BareColumns,
  BoardColumns,
  EmptyColumns,
  LoadingColumns,
} from "./BoardColumns";
import { BoardToolbar } from "./BoardToolbar";
import { groupColumns } from "./columns";
import {
  applyFilters,
  goalOptions,
  labelOptions,
  needsYouCount,
} from "./filters";
import { needsOwners, ownerChoices, ownersOf } from "./owners";
import { BoardPositionContext } from "./position";
import { isFiltered, splitBoardSearch, type BoardSearch } from "./search";
import {
  PHONE_LAYOUT,
  phoneColumn,
  phoneShown,
  reconnectAsOf,
  summaryText,
} from "./view";

export interface BoardScreenProps {
  slug: string;
  search: BoardSearch;
  onSearch: (next: BoardSearch) => void;
}

/**
 * The board is read-only: cards move only because the event stream changed `status` in the Query cache.
 * The task dialog route renders this screen beneath itself, so it takes the filters as props instead of reading the route.
 */
export function BoardScreen({ slug, search, onSearch }: BoardScreenProps) {
  const { scope, filters } = useMemo(() => splitBoardSearch(search), [search]);
  const board = useQuery(boardQuery(slug, scope));
  const workers = useQuery(workersQuery(slug));
  const owners = useMemo(
    () => (workers.data ? ownersOf(workers.data) : null),
    [workers.data],
  );
  const status = useLiveStatus();
  const retry = useLiveRetry();
  // A new reconnect attempt renews the time too, so the reconnect countdown moves.
  const now = useDataClock(
    [board.dataUpdatedAt, status.lastEventAt],
    [status.retryAt],
  );
  const all = useMemo(
    () => (board.data ? boardCards(board.data) : []),
    [board.data],
  );
  const goals = useMemo(
    () => goalOptions(board.data?.ownership, search.goal, search.goalVersion),
    [board.data?.ownership, search.goal, search.goalVersion],
  );
  const local = isFiltered(filters);
  const filtered = scope !== undefined || local;
  const columns = useMemo(
    () =>
      groupColumns(
        local ? applyFilters(all, filters, owners) : all,
        board.data,
        local,
      ),
    [all, board.data, local, filters, owners],
  );
  // Main agent and the area leads are told by the workers answer, so the board waits for it instead of showing no card.
  const ownersWanted = needsOwners(search.owner);
  const ownersWaiting = ownersWanted && workers.isPending;
  const ownersFailed =
    ownersWanted && workers.isError && workers.data === undefined;
  const asOf = reconnectAsOf(status, board.dataUpdatedAt);
  const isPhone = useMediaQuery(PHONE_LAYOUT);
  const position = useContext(BoardPositionContext);
  const [chosen, setChosen] = useState<TaskStatus | null>(
    () => position?.selected ?? null,
  );
  const [opened, setOpened] = useState<TaskStatus | null>(null);
  if (opened === null && board.data !== undefined && !ownersWaiting) {
    setOpened(phoneColumn(columns));
  }
  const selected = isPhone ? phoneShown(chosen, opened, columns) : null;
  useLayoutEffect(() => {
    if (selected !== null && opened !== null) position?.select(selected);
  }, [selected, opened, position]);
  const phone = selected === null ? null : { selected, onSelect: setChosen };

  let body;
  if (board.isPending || ownersWaiting) {
    body = <LoadingColumns phone={phone} />;
  } else if (board.isError) {
    body = <BareColumns phone={phone} />;
  } else if (all.length === 0 && scope === undefined) {
    body = <EmptyColumns slug={slug} phone={phone} />;
  } else {
    body = (
      <BoardColumns slug={slug} columns={columns} now={now} phone={phone} />
    );
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {asOf === null ? null : (
        <ReconnectingBanner
          asOf={asOf}
          now={now}
          retryAt={status.retryAt ?? undefined}
          shown="the board"
          onRetry={retry}
        />
      )}
      {board.isError ? (
        <ErrorBanner
          title="The board could not load."
          message="The daemon did not answer."
          onRetry={() => void board.refetch()}
        />
      ) : null}
      {/* A failed refetch keeps the owners it had, so the filter still tells every owner then. */}
      {ownersFailed ? (
        <ErrorBanner
          title="The owners could not load."
          message="The daemon did not answer, so the Owner filter matches only human tasks."
          onRetry={() => void workers.refetch()}
        />
      ) : null}
      <BoardToolbar
        search={search}
        onSearch={onSearch}
        filtered={filtered}
        goals={goals}
        labels={labelOptions(all, search.label)}
        owners={ownerChoices(owners, search.owner)}
        needsYou={board.isPending ? null : needsYouCount(all)}
        summary={
          board.isPending || ownersWaiting
            ? "Loading the board…"
            : board.isFetching
              ? "Refreshing the board…"
              : board.isError
                ? "Board unavailable"
                : summaryText(columns)
        }
        phone={isPhone}
      />
      {filtered &&
      board.isSuccess &&
      !board.isFetching &&
      !ownersWaiting &&
      !ownersFailed &&
      (scope !== undefined || all.length > 0) &&
      columns.every((column) => column.count === 0) ? (
        <EmptyPanel
          title="No tasks match these filters"
          className="mx-12 mt-10 p-12 md:mx-22"
        >
          Change or clear the filters to see other tasks on this board.
        </EmptyPanel>
      ) : null}
      {/* The columns dim while they show the board as of an earlier time. */}
      <div
        className={cn(
          "flex min-h-0 flex-1 flex-col",
          asOf !== null && "opacity-55",
        )}
      >
        {body}
      </div>
    </div>
  );
}
