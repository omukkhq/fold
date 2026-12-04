import { useQuery } from "@tanstack/react-query";
import { ChevronDown, ChevronRight } from "lucide-react";
import { useId, useState } from "react";
import { folderDiffQuery, waitingChangesQuery } from "@/api/repositoryQueries";
import { FolderFiles } from "@/app/FolderFiles";
import { folderFailure } from "@/app/flaggedFiles";
import { HrefLink } from "@/app/HrefLink";
import { Chip } from "@/components/badge/Chip";
import { ErrorBanner } from "@/components/states/ErrorBanner";
import { failureText } from "@/format/failure";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { ActorText } from "@/people/ActorText";
import {
  folderSummary,
  waitingEntries,
  type WaitingEntry,
  type WaitingRow,
} from "./waiting";

const DETAIL = "col-start-2 text-13 leading-normal text-text-2 tabular-nums";

function RowLink({
  row,
  nested,
  chip = null,
  warn = false,
}: {
  row: WaitingRow;
  nested: boolean;
  chip?: string | null;
  warn?: boolean;
}) {
  return (
    <HrefLink
      href={row.href}
      className={cn(
        "grid w-full grid-cols-[minmax(0,auto)_minmax(0,1fr)] gap-x-10 rounded-s px-10 py-7 text-left hover:bg-fill/55",
        nested && "pl-24",
        focusRing,
      )}
    >
      <span
        className={cn(
          "min-w-32 font-title leading-tight font-semibold whitespace-nowrap text-text tabular-nums",
          nested ? "text-14" : "text-15",
        )}
      >
        {row.id}
      </span>
      <span
        className={cn(
          "flex min-w-0 items-baseline gap-x-8 leading-tight font-medium text-text",
          nested ? "text-14" : "text-15",
        )}
      >
        <span className="min-w-0 truncate">{row.title}</span>
        {chip === null ? null : (
          <Chip tone={warn ? "warn" : "neutral"}>{chip}</Chip>
        )}
      </span>
      <span className={cn(DETAIL, "mt-3")}>
        ↳ <ActorText segments={row.detail} />
      </span>
    </HrefLink>
  );
}

function Entry({ entry }: { entry: WaitingEntry }) {
  return (
    <li className="flex flex-col">
      <RowLink
        row={entry.head}
        nested={false}
        chip={entry.chip}
        warn={entry.warn}
      />
      {entry.run === null ? null : (
        <HrefLink
          href={entry.run.href}
          className={cn(
            "mb-4 ml-10 w-fit rounded-s py-3 pr-6 pl-24 text-13 text-text-2 hover:text-text",
            focusRing,
          )}
        >
          Check run {entry.run.id}
        </HrefLink>
      )}
      {entry.rows.map((row) => (
        <RowLink key={row.id} row={row} nested />
      ))}
    </li>
  );
}

function FolderEntry({
  slug,
  paths,
  summary,
}: {
  slug: string;
  paths: readonly string[];
  summary: string;
}) {
  const [open, setOpen] = useState(false);
  const Chevron = open ? ChevronDown : ChevronRight;
  return (
    <li className="flex flex-col gap-4">
      <button
        type="button"
        aria-expanded={open}
        onClick={() => {
          setOpen((old) => !old);
        }}
        className={cn(
          "grid w-full grid-cols-[minmax(0,auto)_minmax(0,1fr)] gap-x-10 rounded-s px-10 py-7 text-left hover:bg-fill/55",
          focusRing,
        )}
      >
        <Chevron aria-hidden="true" size={16} className="mt-2 text-text-2" />
        <span className="min-w-0 text-15 leading-tight font-medium text-text">
          Project folder
        </span>
        <span className={cn(DETAIL, "mt-3")}>↳ {summary}</span>
      </button>
      {open ? (
        <div className="pl-24">
          <FolderFiles slug={slug} paths={paths} />
        </div>
      ) : null}
    </li>
  );
}

/** The "Not in main yet" group above main's revisions: main's direct change with the state of its integration, each live task workspace with its newest checkpoint and changesets, and the project folder's unrecorded files. It shows nothing while it loads and when nothing waits. */
export function WaitingChanges({ slug, now }: { slug: string; now: number }) {
  const headingId = useId();
  const waiting = useQuery(waitingChangesQuery(slug));
  const folder = useQuery(folderDiffQuery(slug));
  const entries =
    waiting.data === undefined ? [] : waitingEntries(slug, waiting.data, now);
  const paths = folder.data?.files.map((file) => file.path) ?? [];
  const summary = folderSummary(paths.length);
  if (
    !waiting.isError &&
    !folder.isError &&
    entries.length === 0 &&
    summary === null
  ) {
    return null;
  }
  return (
    <section
      aria-labelledby={headingId}
      className="flex shrink-0 flex-col gap-6"
    >
      <h2
        id={headingId}
        className="px-6 font-title text-13 font-semibold text-text-2"
      >
        Not in main yet
      </h2>
      {waiting.isError ? (
        <ErrorBanner
          className="rounded-m px-12"
          title="The waiting work could not load."
          message={failureText(waiting.error)}
          onRetry={() => void waiting.refetch()}
        />
      ) : null}
      {folder.isError ? (
        <ErrorBanner
          className="rounded-m px-12"
          title="The project folder's changes could not load."
          message={folderFailure(folder.error)}
          onRetry={() => void folder.refetch()}
        />
      ) : null}
      {entries.length === 0 && summary === null ? null : (
        <ul className="flex flex-col gap-2 rounded-m bg-surface p-6">
          {entries.map((entry) => (
            <Entry key={entry.key} entry={entry} />
          ))}
          {summary === null ? null : (
            <FolderEntry slug={slug} paths={paths} summary={summary} />
          )}
        </ul>
      )}
    </section>
  );
}
