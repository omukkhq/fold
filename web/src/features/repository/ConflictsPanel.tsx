import { useQuery } from "@tanstack/react-query";
import { conflictsQuery } from "@/api/queries";
import { Id } from "@/components/id/Id";
import { Mono } from "@/components/mono/Mono";
import { ErrorBanner } from "@/components/states/ErrorBanner";
import { failureText } from "@/format/failure";
import {
  conflictTotals,
  hasConflicts,
  moveText,
  pathCounts,
  sharedPaths,
  sideIds,
  waitText,
} from "./conflicts";

function Ids({ ids }: { ids: readonly string[] }) {
  return (
    <>
      {ids.map((id, index) => (
        <span key={id}>
          {index > 0 ? " · " : null}
          <Id>{id}</Id>
        </span>
      ))}
    </>
  );
}

/** The project's conflict report: the files that conflicted at integration against how often they changed without a conflict, and the live tasks that touch the same paths now. It only reports; it never blocks, orders or locks work. */
export function ConflictsPanel({ slug }: { slug: string }) {
  const report = useQuery(conflictsQuery(slug));
  if (report.isError) {
    return (
      <ErrorBanner
        className="rounded-m px-14"
        title="fold could not read the conflict report."
        message={failureText(report.error)}
        onRetry={() => void report.refetch()}
      />
    );
  }
  const data = report.data;
  if (data === undefined || !hasConflicts(data)) {
    return null;
  }
  const moved = moveText(data);
  return (
    <section
      aria-label="Conflicts"
      className="flex flex-col gap-10 rounded-m bg-surface px-16 py-12 text-14 text-text"
    >
      <p className="max-w-measure">
        {conflictTotals(data)} {waitText(data)}
        {moved === null ? null : ` ${moved}`}
      </p>
      {data.paths.length === 0 ? null : (
        <div className="flex flex-col gap-6">
          <h3 className="font-title text-15 font-semibold">Conflicted files</h3>
          <ul className="flex flex-col gap-4">
            {data.paths.map((path) => (
              <li key={path.path} className="flex flex-col gap-2 wrap-anywhere">
                <Mono>{path.path}</Mono>
                <span className="text-text-2">{pathCounts(path)}</span>
              </li>
            ))}
          </ul>
        </div>
      )}
      {data.live.length === 0 ? null : (
        <div className="flex flex-col gap-6">
          <h3 className="font-title text-15 font-semibold">
            Live tasks on the same paths
          </h3>
          <ul className="flex flex-col gap-8">
            {data.live.map((pair) => (
              <li
                key={`${pair.first.task}-${pair.second.task}`}
                className="flex flex-col gap-2 wrap-anywhere"
              >
                <span>
                  <Ids ids={sideIds(pair.first)} /> and{" "}
                  <Ids ids={sideIds(pair.second)} />
                </span>
                <span className="text-text-2">
                  {sharedPaths(pair).map((paths, index) => (
                    <span key={paths.join(" ")}>
                      {index > 0 ? ", " : null}
                      {paths.map((path, at) => (
                        <span key={path}>
                          {at > 0 ? " and " : null}
                          <Mono>{path}</Mono>
                        </span>
                      ))}
                    </span>
                  ))}
                  {pair.more_paths > 0
                    ? ` and ${String(pair.more_paths)} more`
                    : null}
                </span>
              </li>
            ))}
          </ul>
          {data.more_live > 0 ? (
            <p className="text-text-2">
              {String(data.more_live)} more pairs are not listed.
            </p>
          ) : null}
        </div>
      )}
    </section>
  );
}
