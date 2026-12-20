import type { PlanCandidate } from "@/api/planCandidates";
import { Chip } from "@/components/badge/Chip";
import { IdLink } from "@/components/id/IdLink";
import { idHref } from "@/routes/paths";
import {
  escalationText,
  exposureLines,
  kindLabel,
  operationText,
  routeChip,
  splitMappings,
} from "./amendments";

/** What a milestone revision does and how it reaches the board: its kind, route, reason, served criteria, named changes and, while it waits for a person, each way it goes beyond the delegation. */
export function Amendment({
  slug,
  plan,
  inChat,
}: {
  slug: string;
  plan: PlanCandidate;
  inChat?: boolean;
}) {
  const { summary, escalations } = plan;
  const route = routeChip(summary);
  const splits = splitMappings(summary);
  const exposure = exposureLines(summary.exposure);
  if (!route && summary.kind === "plan") return null;
  return (
    <section
      aria-label="Revision"
      className="flex flex-col gap-8 rounded-m bg-surface p-16 text-14"
    >
      <div className="flex flex-wrap items-center gap-8">
        <Chip>{kindLabel(summary.kind)}</Chip>
        {route ? <Chip tone={route.tone}>{route.label}</Chip> : null}
      </div>
      {summary.reason ? (
        <p className="whitespace-pre-wrap">{summary.reason}</p>
      ) : null}
      {summary.criteria.length > 0 ? (
        <p>Serves {summary.criteria.join(", ")}</p>
      ) : null}
      {summary.operations.length > 0 ? (
        <ol
          aria-label="Operations"
          className="flex list-decimal flex-col gap-4 pl-20"
        >
          {summary.operations.map((operation, index) => (
            <li key={index}>{operationText(operation)}</li>
          ))}
        </ol>
      ) : null}
      {exposure.length > 0 ? (
        <ul aria-label="Brings in" className="flex flex-col gap-4">
          {exposure.map((line) => (
            <li key={line}>{line}</li>
          ))}
        </ul>
      ) : null}
      {splits.map(({ source, children }) => (
        <div key={source} className="flex flex-col gap-4">
          <p className="text-text-2">
            <IdLink
              href={idHref(slug, "task", source)}
              target={inChat ? "_blank" : undefined}
              rel="noopener"
            >
              {source}
            </IdLink>{" "}
            stays as the parent of
          </p>
          <ul
            aria-label={`Children of ${source}`}
            className="flex flex-wrap gap-x-16 gap-y-4"
          >
            {children.map(({ key, id }) => (
              <li key={key}>
                {key}
                {id ? (
                  <>
                    {" → "}
                    <IdLink
                      href={idHref(slug, "task", id)}
                      target={inChat ? "_blank" : undefined}
                      rel="noopener"
                    >
                      {id}
                    </IdLink>
                  </>
                ) : null}
              </li>
            ))}
          </ul>
        </div>
      ))}
      {escalations.length > 0 ? (
        <div className="flex flex-col gap-4">
          <p className="font-semibold">Beyond the delegation</p>
          <ul
            aria-label="Escalations"
            className="flex list-disc flex-col gap-4 pl-20"
          >
            {escalations.map((escalation, index) => (
              <li key={index}>{escalationText(escalation)}</li>
            ))}
          </ul>
        </div>
      ) : null}
    </section>
  );
}
