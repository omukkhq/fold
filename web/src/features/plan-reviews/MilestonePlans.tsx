import { useQuery } from "@tanstack/react-query";
import { milestonePlansQuery } from "@/api/planCandidates";
import { PlanLoadState, PlanRows } from "./PlanRows";

export function MilestonePlans({ slug, id }: { slug: string; id: string }) {
  const read = useQuery(milestonePlansQuery(slug, id));
  return (
    <section aria-label={`Plans for ${id}`} className="flex flex-col gap-8">
      <h3 className="font-title text-16 font-semibold">
        Milestone plans
        {read.data ? ` · revision ${String(read.data.revision)}` : ""}
      </h3>
      <PlanLoadState read={read} />
      {read.data ? (
        read.data.plans.length > 0 ? (
          <PlanRows slug={slug} plans={read.data.plans} />
        ) : (
          <p className="text-14 text-text-2">
            No plans for this milestone yet.
          </p>
        )
      ) : null}
    </section>
  );
}
