import { useQueries } from "@tanstack/react-query";
import { useEffect, useState } from "react";
import type { ChangeRange } from "@/api/proposals";
import { proposalChangesQuery } from "@/api/queries";
import {
  comparedFrom,
  openIn,
  pathBook,
  readMarks,
  selectFile,
  showFile,
  sinceChanges,
  versionBook,
  viewedKey,
  type MarkBook,
  type MarkStore,
  type Reading,
  type SinceChanges,
} from "./viewed";

function browserStore(): MarkStore | null {
  try {
    return window.localStorage;
  } catch {
    return null;
  }
}

/** The reader's state of one change's file tree. */
export interface ChangedFilesState {
  closed: ReadonlySet<string>;
  setClosed: (
    update: (old: ReadonlySet<string>) => ReadonlySet<string>,
  ) => void;
  filter: string;
  setFilter: (filter: string) => void;
  /** The files marked viewed in this browser. */
  viewed: ReadonlySet<string>;
  /** The files that changed after the version they were viewed on, with that version. */
  changedSince: ReadonlyMap<string, number>;
  toggleViewed: (path: string) => void;
  /** The reader selects a file; null for one without a viewed mark. */
  selectFile: (path: string | null) => void;
}

/** The folders closed, the filter and the viewed marks of one change, which `book` reads and keeps in this browser. `shown` is the file whose diff the screen shows, which is marked viewed when it opens. It lives with the screen, so the tree keeps its folders and filter, and an open file stays open, while the screen shows something else in its place. */
function useMarkedFiles<M>(
  book: MarkBook<M>,
  shown: string | null,
): ChangedFilesState {
  const { key, read, write } = book;
  const [closed, setClosed] = useState<ReadonlySet<string>>(new Set());
  const [filter, setFilter] = useState("");
  const [reading, setReading] = useState<Reading<M>>(() => ({
    opened: null,
    marks: read(browserStore(), key),
  }));
  const settled = book.settle(reading.marks);
  const next = openIn(
    book,
    settled === reading.marks ? reading : { ...reading, marks: settled },
    (marks) => showFile(marks, shown),
  );
  if (next !== reading) setReading(next);
  const marks = next.marks;
  useEffect(() => {
    write(browserStore(), key, marks);
  }, [write, key, marks]);
  return {
    closed,
    setClosed,
    filter,
    setFilter,
    ...book.shown(marks),
    toggleViewed: (path) => {
      setReading((old) => ({
        ...old,
        marks: book.set(
          old.marks,
          path,
          !book.shown(old.marks).viewed.has(path),
        ),
      }));
    },
    selectFile: (path) => {
      setReading((old) => openIn(book, old, (open) => selectFile(open, path)));
    },
  };
}

/** A change whose marks are the paths viewed under `key`. */
export function useChangedFiles(
  key: string,
  shown: string | null,
): ChangedFilesState {
  return useMarkedFiles(pathBook(key), shown);
}

/** A change of a proposal: a file viewed on an earlier version stays viewed while the comparison of that version with the shown one does not list it. A file shows no mark until its comparison arrives, and none when it cannot be read. The screen keeps one `range` for as long as this state lives. */
export function useProposalFiles(
  slug: string,
  id: string,
  versions: readonly number[],
  range: ChangeRange,
  shown: string | null,
): ChangedFilesState {
  const key = viewedKey(slug, id);
  const version = range.version;
  // Marks made while the change is on screen are on `version` itself, so the stored ones name every comparison it can need.
  const [from] = useState(() =>
    comparedFrom(readMarks(browserStore(), key), version, versions),
  );
  const comparisons = useQueries({
    queries: from.map((since) =>
      proposalChangesQuery(slug, id, { version, since }),
    ),
  });
  const since = new Map<number, SinceChanges>();
  from.forEach((earlier, index) => {
    const data = comparisons[index]?.data;
    if (data) since.set(earlier, sinceChanges(data.files));
  });
  return useMarkedFiles(versionBook(key, version, since), shown);
}
