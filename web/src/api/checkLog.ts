import { api } from "./client";
import { ApiError } from "./errors";
import { unwrap } from "./result";
import type { components } from "./schema";

export type CheckLogLines = components["schemas"]["CheckLogLines"];

/** Which lines of one command's whole log to read. `to` null leaves the end to the daemon; `pattern` null reads every line of the range. */
export interface LogRead {
  check: string;
  from: number;
  to: number | null;
  pattern: string | null;
}

export async function getCheckLog(
  slug: string,
  id: string,
  read: LogRead,
  signal?: AbortSignal,
): Promise<CheckLogLines> {
  const run = await unwrap(
    api.GET("/api/v1/projects/{slug}/check-runs/{id}", {
      signal,
      params: {
        path: { slug, id },
        query: {
          check: read.check,
          from: read.from,
          ...(read.to === null ? {} : { to: read.to }),
          ...(read.pattern === null ? {} : { pattern: read.pattern }),
        },
      },
    }),
  );
  if (!run.log_lines) {
    throw new ApiError(
      "daemon_unavailable",
      "the daemon answered a log read without lines",
    );
  }
  return run.log_lines;
}

/**
 * The line the next page of a read starts at, or undefined after the last page.
 * A search says with `more` that more lines match. A plain read without `to` covers only the daemon's page size, so its `more` does not tell whether the log goes on: the log's length does.
 */
export function nextFrom(
  page: CheckLogLines,
  read: LogRead,
): number | undefined {
  const last = page.lines.at(-1)?.number;
  if (last === undefined) return undefined;
  if (read.pattern !== null) return page.more ? last + 1 : undefined;
  const end = Math.min(read.to ?? page.total_lines, page.total_lines);
  return last < end ? last + 1 : undefined;
}
