import { Search } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { Revision } from "@/api/repository";
import { olderNotListed } from "@/api/pages";
import { controlClasses } from "@/components/form/Field";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { useMediaQuery } from "@/lib/pageState";
import {
  filterRevisions,
  HISTORY_KINDS,
  historyPanes,
  kindCounts,
  type HistoryFilter,
  type HistoryStep,
} from "./history";
import { PHONE_WIDTH } from "./layout";
import { RevisionChange } from "./RevisionChange";
import { RevisionList } from "./RevisionList";
import { WaitingChanges } from "./WaitingChanges";

interface RepositoryHistoryProps {
  slug: string;
  /** Main's revisions, newest first. */
  revisions: Revision[];
  /** Older revisions exist that the listing did not reach. */
  more: boolean;
  selected: string;
  /** Whether the address names the revision; on a phone the change shows only then, and the list otherwise. */
  addressed: boolean;
  now: number;
  filter: HistoryFilter;
  onFilter: (filter: HistoryFilter) => void;
  step: HistoryStep | null;
  onStep: (step: HistoryStep | null) => void;
  onSelect: (id: string) => void;
  onBrowse: () => void;
  /** Opens a file in the Files view at the selected revision; r1's file list uses it, as r1 has no diff. */
  onOpenFile: (path: string) => void;
  onCompare?: () => void;
}

/** The History view: the work not in main yet and main's revisions with kind chips and a text filter on the left, and what the selected one changed on the right. Each pane scrolls on its own; a phone shows one at a time, as the Files view does. */
export function RepositoryHistory({
  slug,
  revisions,
  more,
  selected,
  addressed,
  now,
  filter,
  onFilter,
  step,
  onStep,
  onSelect,
  onBrowse,
  onOpenFile,
  onCompare,
}: RepositoryHistoryProps) {
  const phone = useMediaQuery(PHONE_WIDTH);
  const [listAsked, setListAsked] = useState(false);
  const panes = historyPanes(phone, addressed, listAsked);
  const counts = kindCounts(revisions, filter.text);
  const shown = filterRevisions(revisions, filter);
  const listRef = useRef<HTMLDivElement>(null);
  // A pick remounts the screen, so the picked row is brought back into the list's view.
  useEffect(() => {
    listRef.current
      ?.querySelector('[aria-current="true"]')
      ?.scrollIntoView({ block: "nearest" });
  }, [selected]);
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-12 px-16 pt-12 pb-16 md:flex-row md:gap-20 md:px-24">
      {panes.list ? (
        <section
          aria-label="History"
          className="flex min-h-0 flex-1 flex-col gap-10 md:w-file-list md:flex-none xl:w-history"
        >
          <div className="flex shrink-0 flex-col gap-8">
            <div
              role="group"
              aria-label="Revision kind"
              className="flex max-w-full flex-wrap gap-2 rounded-m bg-fill p-3"
            >
              {HISTORY_KINDS.map(({ kind, label }) => {
                const current = kind === filter.kind;
                return (
                  <button
                    key={kind}
                    type="button"
                    aria-pressed={current}
                    onClick={() => {
                      onFilter({ ...filter, kind });
                    }}
                    className={cn(
                      "rounded-s px-10 py-5 font-title text-13 leading-tight whitespace-nowrap",
                      current
                        ? "bg-surface font-semibold text-text"
                        : "font-medium text-text-2 hover:text-text",
                      focusRing,
                    )}
                  >
                    {label} <span className="tabular-nums">{counts[kind]}</span>
                  </button>
                );
              })}
            </div>
            <div className="relative">
              <Search
                aria-hidden="true"
                size={14}
                className="pointer-events-none absolute top-1/2 left-12 -translate-y-1/2 text-text-2"
              />
              <input
                type="search"
                aria-label="Filter revisions"
                value={filter.text}
                placeholder="Title, task, proposal or agent"
                onChange={(event) => {
                  onFilter({ ...filter, text: event.target.value });
                }}
                className={cn(
                  controlClasses,
                  "bg-surface pl-32 text-14",
                  focusRing,
                )}
              />
            </div>
          </div>
          <div
            ref={listRef}
            className="flex min-h-0 flex-1 flex-col gap-10 overflow-y-auto"
          >
            <WaitingChanges slug={slug} now={now} />
            {shown.length === 0 ? (
              <p className="px-6 text-14 text-text-2">
                No listed revision matches the filter.
              </p>
            ) : (
              <RevisionList
                revisions={shown}
                head={revisions[0]?.id}
                selected={selected}
                now={now}
                onSelect={(id) => {
                  setListAsked(false);
                  onSelect(id);
                }}
              />
            )}
            {more ? (
              <p className="px-6 text-14 text-text-2">
                {olderNotListed(revisions.length, "revisions")}
              </p>
            ) : null}
          </div>
        </section>
      ) : null}
      {panes.change ? (
        <RevisionChange
          key={selected}
          slug={slug}
          revision={selected}
          revisions={revisions}
          now={now}
          onSelect={onSelect}
          step={step}
          onStep={onStep}
          onBrowse={onBrowse}
          onOpenFile={onOpenFile}
          onCompare={onCompare}
          onList={
            panes.listButton
              ? () => {
                  setListAsked(true);
                }
              : undefined
          }
        />
      ) : null}
    </div>
  );
}
