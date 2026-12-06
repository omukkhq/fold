import { ListChecks } from "lucide-react";
import { EmptyPanel } from "@/components/states/EmptyPanel";
import { Skeleton } from "@/components/states/Skeleton";
import { CheckRunsView } from "./CheckRunsView";
import type { RunItem } from "./runList";
import { detailHref, type DetailSearch } from "./view";

export interface ChecksTabProps {
  slug: string;
  id: string;
  /** Every run of every version, newest first; null until the runs of every version arrived. */
  items: readonly RunItem[] | null;
  search: DetailSearch;
  now: number;
  /** The signed-in human; null before the name prompt is answered. */
  human: string | null;
}

/** The runs of every version of a proposal; each step links to the same tab at that step. */
export function ChecksTab({
  slug,
  id,
  items,
  search,
  now,
  human,
}: ChecksTabProps) {
  if (items === null) {
    return <Skeleton className="m-24" />;
  }
  if (items.length === 0) {
    return (
      <div className="px-16 pt-20 pb-28 md:px-24">
        <EmptyPanel icon={ListChecks} title="No check runs">
          {
            "fold ran no check on any version of this proposal. A project runs checks when `fold-checks.toml` is at the root of its tree."
          }
        </EmptyPanel>
      </div>
    );
  }
  return (
    <CheckRunsView
      slug={slug}
      items={items}
      search={search}
      stepHref={(run, step) =>
        detailHref(slug, id, { tab: "checks", run, step })
      }
      now={now}
      human={human}
    />
  );
}
