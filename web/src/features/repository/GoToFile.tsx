import { useQuery } from "@tanstack/react-query";
import { File, Link2, SearchX } from "lucide-react";
import { useEffect, useId, useMemo, useState, type ReactNode } from "react";
import type { RevisionPath } from "@/api/repository";
import { pathsQuery } from "@/api/repositoryQueries";
import { TextField } from "@/components/form/controls";
import { Mono } from "@/components/mono/Mono";
import { EmptyPanel } from "@/components/states/EmptyPanel";
import { ErrorBanner } from "@/components/states/ErrorBanner";
import { Skeleton } from "@/components/states/Skeleton";
import { cn } from "@/lib/cn";
import {
  filterPhase,
  buildIndex,
  matchIndex,
  moveSelection,
  pathSegments,
  type FileMatch,
} from "./fileFilter";

interface GoToFileProps {
  slug: string;
  revision: string;
  onOpenFile: (path: string) => void;
  /** The tree, shown while the field holds no query. */
  children: ReactNode;
}

/**
 * The "Go to file" field above the tree. While it holds a query, the matching paths of the revision take the tree's place; the list of all paths is read once per revision, on the first focus or keystroke, so a person who never uses the field costs no request. The field keeps focus and names the selected path with `aria-activedescendant`.
 */
export function GoToFile({
  slug,
  revision,
  onOpenFile,
  children,
}: GoToFileProps) {
  const listId = useId();
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState(0);
  const [asked, setAsked] = useState(false);
  const paths = useQuery({ ...pathsQuery(slug, revision), enabled: asked });
  // The paths are folded once per list, so a keystroke only searches strings.
  const index = useMemo(() => buildIndex(paths.data ?? []), [paths.data]);
  const matched = useMemo(() => matchIndex(index, query), [index, query]);
  const phase = filterPhase({
    query,
    pending: !paths.isError && paths.data === undefined,
    failed: paths.isError,
    matched: matched.matches.length,
  });
  const current = Math.min(selected, matched.matches.length - 1);
  const optionId = (index: number) => `${listId}-${String(index)}`;

  useEffect(() => {
    if (phase !== "results") return;
    document.getElementById(`${listId}-${String(current)}`)?.scrollIntoView({
      block: "nearest",
    });
  }, [phase, current, listId]);

  function pick(match: FileMatch<RevisionPath> | undefined) {
    if (!match) return;
    setQuery("");
    setSelected(0);
    onOpenFile(match.entry.path);
  }

  return (
    <>
      <TextField
        label="Go to file"
        type="search"
        role="combobox"
        autoComplete="off"
        spellCheck={false}
        placeholder="Type part of a path"
        aria-expanded={phase === "results"}
        aria-controls={phase === "results" ? listId : undefined}
        aria-autocomplete="list"
        aria-activedescendant={
          phase === "results" ? optionId(current) : undefined
        }
        value={query}
        onFocus={() => {
          setAsked(true);
        }}
        onChange={(event) => {
          setAsked(true);
          setQuery(event.target.value);
          setSelected(0);
        }}
        onKeyDown={(event) => {
          if (event.nativeEvent.isComposing) return;
          if (event.key === "Escape") {
            event.preventDefault();
            setQuery("");
            setSelected(0);
            return;
          }
          if (phase !== "results") return;
          if (event.key === "Enter") {
            event.preventDefault();
            pick(matched.matches[current]);
            return;
          }
          const next = moveSelection(
            event.key,
            current,
            matched.matches.length,
          );
          if (next !== null) {
            event.preventDefault();
            setSelected(next);
          }
        }}
      />
      <div className="min-h-0 flex-1 overflow-y-auto">
        {phase === "idle" ? children : null}
        {phase === "loading" ? <Skeleton className="m-12" /> : null}
        {phase === "error" ? (
          <ErrorBanner
            className="px-12"
            title="The file list could not load."
            message="The paths did not arrive."
            onRetry={() => void paths.refetch()}
          />
        ) : null}
        {phase === "empty" ? (
          <EmptyPanel className="p-12" icon={SearchX} title="No file matches">
            {`No path at ${revision} holds these characters in this order.`}
          </EmptyPanel>
        ) : null}
        {phase === "results" ? (
          <div className="rounded-m bg-surface p-6">
            <ul id={listId} role="listbox" aria-label="Matching files">
              {matched.matches.map((match, index) => (
                <Option
                  key={match.entry.path}
                  id={optionId(index)}
                  match={match}
                  selected={index === current}
                  onSelect={() => {
                    setSelected(index);
                  }}
                  onPick={() => {
                    pick(match);
                  }}
                />
              ))}
            </ul>
            {matched.total > matched.matches.length ? (
              <p className="px-10 py-6 text-13 text-text-2">
                {`Showing the first ${String(matched.matches.length)} of ${String(matched.total)} matches. Type more to narrow them.`}
              </p>
            ) : null}
          </div>
        ) : null}
      </div>
    </>
  );
}

function Option({
  id,
  match,
  selected,
  onSelect,
  onPick,
}: {
  id: string;
  match: FileMatch<RevisionPath>;
  selected: boolean;
  onSelect: () => void;
  onPick: () => void;
}) {
  const Icon = match.entry.kind === "symlink" ? Link2 : File;
  return (
    // The field keeps keyboard focus; the pointer only selects and picks.
    <li
      id={id}
      role="option"
      aria-selected={selected}
      onMouseDown={(event) => {
        event.preventDefault();
      }}
      onMouseMove={onSelect}
      onClick={onPick}
      className={cn(
        "flex cursor-pointer items-start gap-10 rounded-s px-10 py-6",
        selected && "bg-fill",
      )}
    >
      <Icon aria-hidden size={16} className="mt-2 shrink-0 text-text-2" />
      <Mono className="min-w-0 flex-1 text-14 break-all text-text-2">
        {pathSegments(match.entry.path, match.ranges).map((segment) =>
          segment.marked ? (
            <mark
              key={segment.start}
              className="bg-transparent font-bold text-text"
            >
              {segment.text}
            </mark>
          ) : (
            <span key={segment.start}>{segment.text}</span>
          ),
        )}
      </Mono>
    </li>
  );
}
