import { useInfiniteQuery, useQuery } from "@tanstack/react-query";
import { ClipboardCheck } from "lucide-react";
import { useState } from "react";
import { allPlansQuery, pendingPlansQuery } from "@/api/planCandidates";
import { Button } from "@/components/button/Button";
import {
  SEGMENT_LIST,
  segmentClasses,
} from "@/components/segments/segmentStyles";
import { EmptyPanel } from "@/components/states/EmptyPanel";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { PAGE, TITLE } from "../goals/presentation";
import { PlanLoadState, PlanRows } from "./PlanRows";

export function PlanReviewsScreen({ slug }: { slug: string }) {
  const [all, setAll] = useState(false);
  const pending = useQuery(pendingPlansQuery(slug));
  const history = useInfiniteQuery({ ...allPlansQuery(slug), enabled: all });
  const empty = all
    ? history.data?.pages[0]?.plans.length === 0
    : pending.data?.length === 0;
  return (
    <div className={PAGE}>
      <h1 className={TITLE}>Plan reviews</h1>
      <div
        className={cn(SEGMENT_LIST, "self-start")}
        role="group"
        aria-label="Show plans"
      >
        <button
          type="button"
          aria-pressed={!all}
          className={cn(segmentClasses(!all), focusRing, "max-sm:min-h-44")}
          onClick={() => {
            setAll(false);
          }}
        >
          Awaiting approval
          {pending.data ? ` (${String(pending.data.length)})` : ""}
        </button>
        <button
          type="button"
          aria-pressed={all}
          className={cn(segmentClasses(all), focusRing, "max-sm:min-h-44")}
          onClick={() => {
            setAll(true);
          }}
        >
          All plans
        </button>
      </div>
      <PlanLoadState read={all ? history : pending} />
      {empty ? (
        <EmptyPanel
          title={all ? "No plans yet" : "No plans awaiting approval"}
          icon={ClipboardCheck}
        >
          {all
            ? "Plans appear here when main prepares them."
            : "Choose All plans to see past decisions."}
        </EmptyPanel>
      ) : all ? (
        history.data?.pages.map((page) => (
          <PlanRows key={page.plans[0]?.name} slug={slug} plans={page.plans} />
        ))
      ) : pending.data ? (
        <PlanRows slug={slug} plans={pending.data} />
      ) : null}
      {all && history.hasNextPage ? (
        <Button
          className="self-center"
          disabled={history.isFetching}
          pending={history.isFetchingNextPage}
          pendingLabel="Loading plans…"
          onClick={() => void history.fetchNextPage()}
        >
          More plans
        </Button>
      ) : null}
    </div>
  );
}
