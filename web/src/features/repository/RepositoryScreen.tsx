import * as RadixTabs from "@radix-ui/react-tabs";
import { useQuery } from "@tanstack/react-query";
import { SearchX } from "lucide-react";
import { useId, useState } from "react";
import { useNow } from "@/live/useNow";
import {
  revisionQuery,
  revisionsQuery,
  treeQuery,
} from "@/api/repositoryQueries";
import { NewerNote } from "@/components/note/NewerNote";
import { TAB_BY_STATE, TAB_LIST } from "@/components/overlay/tabStyles";
import { EmptyPanel } from "@/components/states/EmptyPanel";
import { ErrorBanner } from "@/components/states/ErrorBanner";
import { Skeleton } from "@/components/states/Skeleton";
import { cn } from "@/lib/cn";
import { pinKey, pinnedKey, type Pin } from "@/lib/pin";
import { focusRing } from "@/lib/focus";
import { CompareBar } from "./CompareBar";
import { FilesView } from "./FilesView";
import { HeaderPanels } from "./HeaderPanels";
import type { HistoryFilter, HistoryStep } from "./history";
import { RepositoryHistory } from "./RepositoryHistory";
import { RevisionPicker } from "./RevisionPicker";
import {
  isMissingRevision,
  newerRevision,
  pickRevision,
  revisionHref,
} from "./revision";
import {
  folderAt,
  isRepositoryView,
  parentDirs,
  parentOf,
  type RepositoryView,
} from "./search";

interface RepositoryScreenProps {
  slug: string;
  /** The revision to show; the newest shows when it is absent or the project has no such revision. */
  revision?: string;
  /** A file to open first, with the directories above it expanded. */
  path?: string;
  /** The line of `path` to open the file at. */
  line?: number;
  /** The view under the header. */
  view: RepositoryView;
  /** Called with the file the human opens; the route puts it in the address, which brings it back as `path`. */
  onOpenPath: (path: string) => void;
  /** Called with the revision the human picks; the route puts it in the address, which brings it back as `revision`. */
  onSelectRevision: (id: string) => void;
  /** Called with the tab the human picks; the route puts it in the address, which brings it back as `view`. */
  onSelectView: (view: RepositoryView) => void;
  /** The History list's filters, held by the route so that a revision pick, which mounts the screen again, keeps them. */
  historyFilter: HistoryFilter;
  onHistoryFilter: (filter: HistoryFilter) => void;
  /** The Newer or Older press of the History view, held by the route for the same reason. */
  historyStep: HistoryStep | null;
  onHistoryStep: (step: HistoryStep | null) => void;
}

export function RepositoryScreen({
  slug,
  revision,
  path,
  line,
  view,
  onOpenPath,
  onSelectRevision,
  onSelectView,
  historyFilter,
  onHistoryFilter,
  historyStep,
  onHistoryStep,
}: RepositoryScreenProps) {
  const compareFromId = useId();
  const revisions = useQuery(revisionsQuery(slug));
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(
    () => new Set(path === undefined ? [] : parentDirs(path)),
  );
  const [openPath, setOpenPath] = useState<string | null>(path ?? null);
  const [seenPath, setSeenPath] = useState(path);
  if (seenPath !== path) {
    // Adjusting state while rendering: the address moved to another file, by a pick here or by a link or Back, so the file and its folders follow it.
    setSeenPath(path);
    setOpenPath(path ?? null);
    if (path !== undefined) {
      setExpanded(new Set([...expanded, ...parentDirs(path)]));
    }
  }
  // The clock is read once per mount: the row times are a snapshot, not a ticking display.
  const now = useNow(true, 30_000);

  const listed = revisions.data?.items;
  // An address with no revision opens the newest one once; the screen then keeps that revision while main moves on, until the person picks another.
  const [pin, setPin] = useState<Pin | null>(null);
  const pick = listed
    ? pickRevision(listed, revision, pinnedKey(pin, slug))
    : null;
  // A revision older than the listing reaches is read on its own.
  const unlisted = useQuery({
    ...revisionQuery(slug, pick?.kind === "unlisted" ? pick.id : ""),
    enabled: pick?.kind === "unlisted",
  });
  const shownRevision =
    pick?.kind === "unlisted"
      ? unlisted.data?.revision.id
      : pick?.kind === "listed"
        ? pick.id
        : listed?.[0]?.id;
  // One lookup of the entry's parent decides whether a mentioned path is a folder or a file; until it answers, the path opens nothing.
  const lookup = useQuery({
    ...treeQuery(slug, shownRevision ?? "", parentOf(path ?? "")),
    enabled: path !== undefined && shownRevision !== undefined,
  });
  const folder =
    path !== undefined && lookup.data ? folderAt(lookup.data, path) : null;
  const deciding = path !== undefined && openPath === path && lookup.isPending;
  if (folder && path !== undefined && openPath === path) {
    // Adjusting state while rendering: the folder opens in the tree instead of as a file, and the file view never asks for it.
    setOpenPath(null);
    setExpanded(new Set([...expanded, path]));
  }

  if (revisions.isPending) {
    return (
      <div className="px-16 pt-20 pb-24 md:px-24">
        <Skeleton />
      </div>
    );
  }
  if (revisions.isError) {
    return (
      <ErrorBanner
        title="The repository could not load."
        message="The revisions did not arrive."
        onRetry={() => void revisions.refetch()}
      />
    );
  }
  const { items: history, more } = revisions.data;
  const [newest] = history;
  if (!newest) {
    return (
      <div className="px-16 pt-20 pb-24 md:px-24">
        <EmptyPanel title="No revisions yet">
          The project has no main history. Integrate a proposal to create r1.
        </EmptyPanel>
      </div>
    );
  }
  if (pick?.kind === "unlisted" && !unlisted.data) {
    if (unlisted.isError && isMissingRevision(unlisted.error)) {
      return (
        <div className="px-16 pt-20 pb-24 md:px-24">
          <EmptyPanel icon={SearchX} title={`${pick.id} does not exist`}>
            The project has no such revision.
          </EmptyPanel>
        </div>
      );
    }
    if (unlisted.isError) {
      return (
        <ErrorBanner
          title="The revision could not load."
          message="The daemon did not answer."
          onRetry={() => void unlisted.refetch()}
        />
      );
    }
    return (
      <div className="px-16 pt-20 pb-24 md:px-24">
        <Skeleton />
      </div>
    );
  }
  const selected =
    pick?.kind === "unlisted" ? pick.id : (shownRevision ?? newest.id);
  const shown =
    unlisted.data?.revision ?? history.find((r) => r.id === selected);
  const pinned = pinKey(pin, slug, revision === undefined ? selected : null);
  if (pinned !== pin) setPin(pinned);
  const newer = newerRevision(revision, selected, newest.id);

  function toggle(path: string) {
    const next = new Set(expanded);
    if (!next.delete(path)) {
      next.add(path);
    }
    setExpanded(next);
  }

  return (
    <RadixTabs.Root
      value={view}
      onValueChange={(value) => {
        if (isRepositoryView(value)) onSelectView(value);
      }}
      className="flex min-h-0 flex-1 flex-col overflow-hidden"
    >
      <header className="flex shrink-0 flex-col gap-10 px-16 pt-16 md:px-24">
        <div className="flex flex-wrap items-center gap-x-16 gap-y-8">
          <h1 className="text-24 leading-tight font-semibold text-text">
            Repository
          </h1>
          <RevisionPicker
            revisions={history}
            shown={shown}
            selected={selected}
            now={now}
            onSelect={onSelectRevision}
          />
          <span className="flex flex-1 flex-wrap items-center justify-end gap-8">
            {history.length === 1 ? null : (
              <CompareBar
                key={selected}
                slug={slug}
                revisions={history}
                selected={selected}
                fromId={compareFromId}
              />
            )}
            <HeaderPanels slug={slug} now={now} />
          </span>
        </div>
        <RadixTabs.List aria-label="Repository" className={TAB_LIST}>
          <RadixTabs.Trigger
            value="files"
            className={cn(TAB_BY_STATE, focusRing)}
          >
            Files
          </RadixTabs.Trigger>
          <RadixTabs.Trigger
            value="history"
            className={cn(TAB_BY_STATE, focusRing)}
          >
            History
          </RadixTabs.Trigger>
        </RadixTabs.List>
        {newer === null ? null : (
          <NewerNote
            label="A newer revision is in main:"
            id={newer}
            href={revisionHref(slug, newer, view)}
          />
        )}
      </header>
      <RadixTabs.Content
        value="files"
        className="flex min-h-0 flex-1 flex-col outline-none"
      >
        <FilesView
          slug={slug}
          revision={selected}
          expanded={expanded}
          openPath={deciding ? null : openPath}
          line={openPath === path ? line : undefined}
          onToggle={toggle}
          onOpenFile={(file) => {
            setOpenPath(file);
            setExpanded(new Set([...expanded, ...parentDirs(file)]));
            onOpenPath(file);
          }}
        />
      </RadixTabs.Content>
      <RadixTabs.Content
        value="history"
        className="flex min-h-0 flex-1 flex-col outline-none"
      >
        <RepositoryHistory
          slug={slug}
          revisions={history}
          more={more}
          selected={selected}
          addressed={revision !== undefined}
          now={now}
          filter={historyFilter}
          onFilter={onHistoryFilter}
          step={historyStep}
          onStep={onHistoryStep}
          onSelect={onSelectRevision}
          onBrowse={() => {
            onSelectView("files");
          }}
          onOpenFile={(file) => {
            setOpenPath(file);
            setExpanded(new Set([...expanded, ...parentDirs(file)]));
            onSelectView("files");
          }}
          onCompare={
            history.length === 1
              ? undefined
              : () => {
                  document.getElementById(compareFromId)?.focus();
                }
          }
        />
      </RadixTabs.Content>
    </RadixTabs.Root>
  );
}
