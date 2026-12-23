import { useMemo, useState } from "react";
import type { ProjectCost } from "@/api/cost";
import { Id } from "@/components/id/Id";
import {
  SEGMENT_LIST,
  segmentClasses,
} from "@/components/segments/segmentStyles";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import {
  fixesText,
  helperText,
  measuredCost,
  measuredTokens,
  modelCallsText,
  showsAdvisor,
} from "./cost";
import {
  coverageText,
  type Group,
  GROUPS,
  type Usage,
  usageRows,
} from "./measurements";

function Helpers({ usage, advisor }: { usage: Usage; advisor: boolean }) {
  return (
    <p className="text-13 text-text-2 tabular-nums">
      {advisor ? `Advisor: ${helperText(usage.advisor, usage.turns)} · ` : null}
      Native subagent: {helperText(usage.subagent, usage.turns, "request")}
    </p>
  );
}

export function UsageBreakdown({
  slug,
  measurements,
  total,
  reviewerFixes,
}: {
  slug: string;
  measurements: ProjectCost["measurements"];
  total: Usage;
  /** Versions a reviewer made with a fix, shown with the rework group. */
  reviewerFixes?: number;
}) {
  const [group, setGroup] = useState<Group>("Runtime");
  const rows = useMemo(
    () => usageRows(slug, measurements, group),
    [slug, measurements, group],
  );
  const advisor = showsAdvisor(total);
  const helpers = advisor || total.subagent.reports > 0;
  return (
    <div className="flex min-w-0 flex-col gap-10 text-14">
      <div className="flex flex-col gap-4 text-13 text-text-2">
        <p>
          Costs are API price equivalents from runtime reports, not invoices.
          Totals include only known amounts. Missing reports do not mean zero.
        </p>
        <p className="tabular-nums">{coverageText(total)}</p>
        {total.interrupted > 0 ? (
          <p>
            Interruptions: {total.interrupted}. Only cost reports include them.
          </p>
        ) : null}
        {helpers ? (
          <p>Helper counts are separate. They do not increase the totals.</p>
        ) : (
          <Helpers usage={total} advisor={advisor} />
        )}
      </div>
      <div
        role="group"
        aria-label="Group usage by"
        className={cn(SEGMENT_LIST, "self-start")}
      >
        {GROUPS.map((option) => (
          <button
            type="button"
            key={option}
            aria-pressed={option === group}
            className={cn(segmentClasses(option === group), focusRing)}
            onClick={() => {
              setGroup(option);
            }}
          >
            {option}
          </button>
        ))}
      </div>
      {group === "Rework" && reviewerFixes !== undefined ? (
        <p className="text-13 text-text-2 tabular-nums">
          {fixesText(reviewerFixes)}
        </p>
      ) : null}
      <ul aria-label={`Usage by ${group.toLowerCase()}`} className="space-y-10">
        {rows.map(({ label, href, usage }) => (
          <li key={label} className="flex flex-col gap-2">
            <div className="flex flex-wrap items-baseline justify-between gap-x-12 gap-y-2">
              <span className="font-medium text-text">
                {href ? <Id href={href}>{label}</Id> : label}
              </span>
              <span className="text-text-2 tabular-nums">
                Tokens: {measuredTokens(usage.tokens, usage)} · Model calls:{" "}
                {modelCallsText(usage)} · Cost:{" "}
                <strong className="font-semibold text-text">
                  {measuredCost(usage.cost, usage)}
                </strong>
              </span>
            </div>
            {rows.length > 1 ? (
              <p className="text-13 text-text-2 tabular-nums">
                {coverageText(usage)}
              </p>
            ) : null}
            {helpers ? <Helpers usage={usage} advisor={advisor} /> : null}
          </li>
        ))}
      </ul>
    </div>
  );
}
