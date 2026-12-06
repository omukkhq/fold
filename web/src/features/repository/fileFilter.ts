/** A half-open range of UTF-16 offsets into a path, the unit `String.slice` takes. */
export interface MatchRange {
  start: number;
  end: number;
}

export interface FileMatch<T extends { path: string }> {
  entry: T;
  /** The characters of the path the query matched, in order, with touching ranges joined. */
  ranges: MatchRange[];
}

export interface FileMatches<T extends { path: string }> {
  /** The best matches first, at most `MAX_SHOWN`. */
  matches: FileMatch<T>[];
  /** How many paths matched before the list was cut. */
  total: number;
}

export const MAX_SHOWN = 50;

/** A path list prepared for matching: each path folded once, so a keystroke only searches strings. */
export interface FileIndex<T extends { path: string }> {
  entries: readonly T[];
  /** The folded form of each path, see `foldPath`. */
  keys: string[];
  /** Where the file name starts in each folded path. */
  nameFrom: number[];
}

const ASCII = /^\p{ASCII}*$/u;

/**
 * The form paths and queries are compared in: every character decomposed (NFD) and lowercased, so `é` matches whether the path or the query holds it composed or not, and `İ` matches `i`. A path of ASCII only is just lowercased, as the length of that never changes.
 */
function foldPath(path: string): string {
  if (ASCII.test(path)) return path.toLowerCase();
  let folded = "";
  for (const char of path) folded += foldChar(char);
  return folded;
}

function foldChar(char: string): string {
  return char.normalize("NFD").toLowerCase();
}

/** Folds every path of the list once. The entries keep the order they come in, which is path order for the daemon's list, and a tie of the ranking falls back to it. */
export function buildIndex<T extends { path: string }>(
  entries: readonly T[],
): FileIndex<T> {
  const keys = entries.map((entry) => foldPath(entry.path));
  const nameFrom = entries.map(
    (entry) =>
      foldPath(entry.path.slice(0, entry.path.lastIndexOf("/") + 1)).length,
  );
  return { entries, keys, nameFrom };
}

/** The first run of `query` in `key` at or after `from`, as its start; -1 for none. */
function runAt(key: string, from: number, query: string): number {
  return key.indexOf(query, from);
}

/** The positions of the leftmost characters of `key` from `from` that spell `query` in order; null when they do not. */
function scatteredAt(
  key: string,
  from: number,
  query: string,
): number[] | null {
  const found: number[] = [];
  let at = from;
  for (const char of query) {
    at = key.indexOf(char, at);
    if (at === -1) return null;
    found.push(at);
    at += char.length;
  }
  return found;
}

/** Whether `query` is a subsequence of `key` from `from`, without the positions. */
function isScattered(key: string, from: number, query: string): boolean {
  let at = from;
  for (const char of query) {
    at = key.indexOf(char, at);
    if (at === -1) return false;
    at += char.length;
  }
  return true;
}

/** 0 a run in the file name, 1 scattered characters of the file name, 2 a run in the path, 3 scattered characters of the path; -1 for no match. */
function tierOf(key: string, nameFrom: number, query: string): number {
  if (runAt(key, nameFrom, query) !== -1) return 0;
  if (isScattered(key, nameFrom, query)) return 1;
  if (runAt(key, 0, query) !== -1) return 2;
  return isScattered(key, 0, query) ? 3 : -1;
}

/** The ranges of `path` the query matched in the given tier. They are offsets into the stored path, so each character of the folded form is traced back to the character it came from. */
function rangesOf(
  path: string,
  key: string,
  nameFrom: number,
  query: string,
  tier: number,
): MatchRange[] {
  const starts: number[] = [];
  const ends: number[] = [];
  let offset = 0;
  for (const char of path) {
    for (let i = 0; i < foldChar(char).length; i += 1) {
      starts.push(offset);
      ends.push(offset + char.length);
    }
    offset += char.length;
  }
  const from = tier < 2 ? nameFrom : 0;
  const positions =
    tier % 2 === 0
      ? Array.from(
          { length: query.length },
          (_, k) => runAt(key, from, query) + k,
        )
      : (scatteredAt(key, from, query) ?? []);
  const ranges: MatchRange[] = [];
  for (const position of positions) {
    const start = starts[position] ?? 0;
    const end = ends[position] ?? start;
    const last = ranges[ranges.length - 1];
    if (last && start < last.end) continue;
    if (last && last.end === start) {
      last.end = end;
    } else {
      ranges.push({ start, end });
    }
  }
  return ranges;
}

/** The ranking key of a match packs into one number so a native sort orders them: the tier, then the path length, then the place in the list. */
const INDEX_BITS = 2 ** 30;
const LENGTH_CAP = 2 ** 18 - 1;

/**
 * The paths whose characters contain the query in order, ignoring case, best first. A match in the file name comes before one only in the folders, and a run of the query before scattered characters; paths that tie by that order go shorter first, then in the order of the list. The ranges are worked out for the shown matches only.
 * An empty query, or one of white space, matches nothing.
 */
export function matchIndex<T extends { path: string }>(
  index: FileIndex<T>,
  query: string,
): FileMatches<T> {
  const folded = foldPath(query.trim());
  if (folded.length === 0) return { matches: [], total: 0 };
  const ranked: number[] = [];
  for (let i = 0; i < index.keys.length; i += 1) {
    const tier = tierOf(index.keys[i] ?? "", index.nameFrom[i] ?? 0, folded);
    if (tier === -1) continue;
    const length = Math.min(index.entries[i]?.path.length ?? 0, LENGTH_CAP);
    ranked.push((tier * (LENGTH_CAP + 1) + length) * INDEX_BITS + i);
  }
  const shown = Float64Array.from(ranked).sort().slice(0, MAX_SHOWN);
  const matches = Array.from(shown, (packed) => {
    const at = packed % INDEX_BITS;
    const tier = Math.floor(packed / INDEX_BITS / (LENGTH_CAP + 1));
    const entry = index.entries[at];
    return entry
      ? {
          entry,
          ranges: rangesOf(
            entry.path,
            index.keys[at] ?? "",
            index.nameFrom[at] ?? 0,
            folded,
            tier,
          ),
        }
      : null;
  }).filter((match) => match !== null);
  return { matches, total: ranked.length };
}

export interface PathSegment {
  /** Where the run starts in the path; no two runs share it. */
  start: number;
  text: string;
  marked: boolean;
}

/** The path cut into runs that the query matched and runs it did not, in order, so that joining the texts gives the path back. */
export function pathSegments(
  path: string,
  ranges: readonly MatchRange[],
): PathSegment[] {
  const segments: PathSegment[] = [];
  let from = 0;
  for (const { start, end } of ranges) {
    if (start > from) {
      segments.push({
        start: from,
        text: path.slice(from, start),
        marked: false,
      });
    }
    segments.push({ start, text: path.slice(start, end), marked: true });
    from = end;
  }
  if (from < path.length) {
    segments.push({ start: from, text: path.slice(from), marked: false });
  }
  return segments;
}

/** What the list under the field shows. */
export type FilterPhase = "idle" | "loading" | "error" | "empty" | "results";

/** `idle` while the field holds no query, so the tree shows; otherwise the state of the path list, then whether anything matched. */
export function filterPhase(input: {
  query: string;
  pending: boolean;
  failed: boolean;
  matched: number;
}): FilterPhase {
  if (input.query.trim() === "") return "idle";
  if (input.failed) return "error";
  if (input.pending) return "loading";
  return input.matched === 0 ? "empty" : "results";
}

/** The selection after a key: Arrow Down and Arrow Up move it and wrap at the ends; any other key, or an empty list, leaves it where it is (null). */
export function moveSelection(
  key: string,
  selected: number,
  count: number,
): number | null {
  if (count === 0) return null;
  if (key === "ArrowDown") return (selected + 1) % count;
  if (key === "ArrowUp") return (selected - 1 + count) % count;
  return null;
}
