import type { CheckLogLines, LogRead } from "@/api/checkLog";
import type { CheckResult, CheckRun } from "@/api/proposals";
import { isErrorLine, logLines, type LogLine } from "./runList";

export const LOG_VIEWS = [
  { key: "end", label: "End" },
  { key: "start", label: "Start" },
  { key: "lines", label: "Lines" },
  { key: "search", label: "Search" },
] as const;

export type LogViewKey = (typeof LOG_VIEWS)[number]["key"];

export function isLogView(value: string): value is LogViewKey {
  return LOG_VIEWS.some((view) => view.key === value);
}

/** The most characters of a search text that the daemon takes. */
export const PATTERN_LIMIT = 200;

/** The most output of a running command that a run read gives: its end. */
export const RUNNING_LOG_LIMIT = 64 * 1024;

/** Lines as one view draws them. `numbered` is false for the end of a longer log, whose first line is not line 1. */
export interface LogText {
  lines: LogLine[];
  numbered: boolean;
  note: string | null;
}

function logText(log: string, cut: boolean, note: string): LogText {
  return { lines: logLines(log), numbered: !cut, note: cut ? note : null };
}

/** The stored end of an ended command's output. */
export function endLog(result: CheckResult): LogText {
  return logText(
    result.log,
    result.truncated,
    "This is only the end of a long log.",
  );
}

/** The output so far of the running command. */
export function runningLog(running: NonNullable<CheckRun["running"]>): LogText {
  return logText(
    running.log,
    running.log_bytes > RUNNING_LOG_LIMIT,
    "This is only the end of the output so far.",
  );
}

export function startRead(check: string): LogRead {
  return { check, from: 1, to: null, pattern: null };
}

/** A line number as typed: null when left empty, NaN for anything but a whole number from 1. */
function lineNumber(text: string): number | null {
  const typed = text.trim();
  if (typed === "") return null;
  const n = /^\d+$/.test(typed) ? Number(typed) : Number.NaN;
  return Number.isSafeInteger(n) && n >= 1 ? n : Number.NaN;
}

export type RangeInput =
  | { read: LogRead }
  | { errors: { from?: string; to?: string } };

const NOT_A_LINE = "Give a whole number from 1.";

/** The read of the typed line range; an empty first line is line 1. */
export function parseRange(
  check: string,
  from: string,
  to: string,
): RangeInput {
  const first = lineNumber(from) ?? 1;
  const last = lineNumber(to);
  const errors: { from?: string; to?: string } = {};
  if (Number.isNaN(first)) errors.from = NOT_A_LINE;
  if (Number.isNaN(last)) errors.to = NOT_A_LINE;
  else if (last !== null && last < first) {
    errors.to = "The last line comes before the first line.";
  }
  return errors.from === undefined && errors.to === undefined
    ? { read: { check, from: first, to: last, pattern: null } }
    : { errors };
}

export type SearchInput = { read: LogRead } | { error: string };

/** The read that searches the whole log for the typed text, spaces included. */
export function parseSearch(check: string, text: string): SearchInput {
  if (text === "") return { error: "Give a text to search for." };
  if (Array.from(text).length > PATTERN_LIMIT) {
    return { error: `Give at most ${String(PATTERN_LIMIT)} characters.` };
  }
  return { read: { check, from: 1, to: null, pattern: text } };
}

/** The pages of one read as one list. */
export interface ReadLines {
  lines: LogLine[];
  /** The lines of the whole log. */
  total: number;
  /** The lines that contain the searched text; null for a plain read. */
  matches: number | null;
  /** False when the lines come from the stored end of the log only. */
  whole: boolean;
}

export function joinPages(pages: readonly CheckLogLines[]): ReadLines {
  return {
    lines: pages.flatMap((page) =>
      page.lines.map(({ number, text }) => ({
        n: number,
        text,
        error: isErrorLine(text),
      })),
    ),
    // Each page counts the matches from its own first line on, so only the first page counts them all.
    matches: pages[0]?.matches ?? null,
    total: pages[0]?.total_lines ?? 0,
    whole: pages.every((page) => page.whole),
  };
}

export const NOT_WHOLE_NOTE =
  "fold has no whole log of this command. These lines come from the stored end of the log.";

function counted(n: number, one: string): string {
  return `${String(n)} ${one}${n === 1 ? "" : "s"}`;
}

/** Which lines of how many a read shows. */
export function readSummary(read: ReadLines): string {
  const shown = read.lines.length;
  if (read.matches !== null) {
    return shown < read.matches
      ? `${String(shown)} of ${counted(read.matches, "matching line")}`
      : counted(read.matches, "matching line");
  }
  const first = read.lines[0]?.n ?? 0;
  const last = read.lines.at(-1)?.n ?? 0;
  return `Lines ${String(first)}–${String(last)} of ${String(read.total)}`;
}

/** What to say when a read gives no line. */
export function noLines(read: ReadLines): { title: string; text: string } {
  if (read.total === 0) {
    return { title: "No output", text: "The command wrote nothing." };
  }
  return read.matches === null
    ? {
        title: "No lines there",
        text: `The log has ${counted(read.total, "line")}.`,
      }
    : { title: "No match", text: "No line of the log contains this text." };
}
