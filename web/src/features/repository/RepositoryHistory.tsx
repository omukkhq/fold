import type { Revision } from "@/api/repository";
import { olderNotListed } from "@/api/pages";
import { RevisionList } from "./RevisionList";

interface RepositoryHistoryProps {
  /** Main's revisions, newest first. */
  revisions: Revision[];
  /** Older revisions exist that the listing did not reach. */
  more: boolean;
  selected: string;
  now: number;
  onSelect: (id: string) => void;
}

/** The History view: main's revisions, each one integration, with the shown one marked. */
export function RepositoryHistory({
  revisions,
  more,
  selected,
  now,
  onSelect,
}: RepositoryHistoryProps) {
  return (
    <section
      aria-label="History"
      className="flex flex-col gap-14 overflow-y-auto px-16 pt-16 pb-24 md:px-24"
    >
      <p className="max-w-measure text-15 text-text-2">
        Accepted history only. Each revision is one integration.
      </p>
      <div className="flex flex-col gap-14 lg:w-history">
        <RevisionList
          revisions={revisions}
          selected={selected}
          now={now}
          onSelect={onSelect}
        />
        {more ? (
          <p className="max-w-measure text-14 text-text-2">
            {olderNotListed(revisions.length, "revisions")}
          </p>
        ) : null}
        {revisions.length === 1 ? (
          <p className="max-w-measure text-14 text-text-2">
            Only r1 exists, so there is nothing to compare yet.
          </p>
        ) : null}
      </div>
    </section>
  );
}
