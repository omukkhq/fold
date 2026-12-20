import { useMemo, useRef, useState } from "react";
import type { PlanSummary } from "@/api/planCandidates";
import { HrefLink } from "@/app/HrefLink";
import { Button } from "@/components/button/Button";
import { Dialog } from "@/components/overlay/Dialog";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { planReviewPath } from "@/routes/paths";
import { PlanReview } from "./PlanReview";
import { scopeText } from "./PlanRows";

/** The open dialog outlives its pending row. A live replacement cannot retarget it or discard the reply box. */
export function useChatPlans(slug: string, plans: PlanSummary[] | undefined) {
  const [selected, select] = useState<PlanSummary | null>(null);
  const opener = useRef<HTMLButtonElement>(null);
  const byThread = useMemo(() => {
    if (!plans?.length) return null;
    const groups = new Map<string, PlanSummary[]>();
    for (const plan of plans) {
      if (!plan.thread) continue;
      const existing = groups.get(plan.thread);
      if (existing) existing.push(plan);
      else groups.set(plan.thread, [plan]);
    }
    return groups;
  }, [plans]);

  function cardsFor(message: string) {
    return byThread?.get(message)?.map((plan) => (
      <li
        key={`${plan.name}:${String(plan.version)}`}
        className="flex flex-col gap-8 rounded-m bg-surface p-12 text-14 wrap-anywhere text-text"
      >
        <h3 className="font-semibold">
          Plan: {plan.name} v{plan.version} · Awaiting approval
        </h3>
        <p className="whitespace-pre-wrap">{plan.summary}</p>
        <p className="text-text-2">
          {scopeText(plan)} · A reply does not approve this plan.
        </p>
        <div className="flex flex-wrap items-center gap-12">
          <Button
            className="max-sm:min-h-44"
            onClick={(event) => {
              opener.current = event.currentTarget;
              select(plan);
            }}
          >
            Inspect complete plan v{plan.version}
          </Button>
          <HrefLink
            href={planReviewPath(slug, plan.name, plan.version)}
            target="_blank"
            rel="noopener"
            className={cn("text-accent underline", focusRing)}
          >
            Open in a new tab
          </HrefLink>
        </div>
      </li>
    ));
  }

  return {
    cardsFor,
    dialog: selected ? (
      <Dialog
        wide
        open
        onOpenChange={(open) => {
          if (!open) select(null);
        }}
        onCloseAutoFocus={(event) => {
          if (opener.current?.isConnected) {
            event.preventDefault();
            opener.current.focus();
          }
        }}
        title={`${selected.name} v${String(selected.version)}`}
        description="Review the exact tasks before deciding."
      >
        <PlanReview
          inChat
          slug={slug}
          name={selected.name}
          version={selected.version}
        />
      </Dialog>
    ) : null,
  };
}
