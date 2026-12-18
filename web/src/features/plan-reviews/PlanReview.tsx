import { useQuery } from "@tanstack/react-query";
import { planCandidateQuery, type PlanSummary } from "@/api/planCandidates";
import { sessionQuery } from "@/api/queries";
import { HrefLink } from "@/app/HrefLink";
import { IdLink } from "@/components/id/IdLink";
import { formatDateTime } from "@/format/time";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { PersonName } from "@/people/PersonName";
import { goalPath, idHref, planReviewPath, projectPath } from "@/routes/paths";
import { PAGE, TITLE } from "../goals/presentation";
import { Amendment } from "./Amendment";
import { DecisionActions } from "./DecisionActions";
import { FrozenTasks } from "./FrozenTasks";
import { PlanLoadState, planStatus, scopeText } from "./PlanRows";

interface ReviewProps {
  slug: string;
  name: string;
  version: number;
  inChat?: boolean;
}

const LINK = cn(
  "rounded-s text-accent underline underline-offset-2",
  focusRing,
);

function NewVersion({ slug, name, version, inChat }: ReviewProps) {
  const latest = useQuery(planCandidateQuery(slug, name, version));
  return (
    <aside className="flex flex-col gap-6 rounded-m bg-warn-soft p-12">
      <p role="status">A newer plan is available. This version is read-only.</p>
      <HrefLink
        className={cn(LINK, "self-start")}
        href={planReviewPath(slug, name, version)}
        target={inChat ? "_blank" : undefined}
        rel="noopener"
      >
        View current version (v{version}){inChat ? " in a new tab" : ""}
      </HrefLink>
      <PlanLoadState read={latest} />
      {latest.data ? (
        <p className="whitespace-pre-wrap">
          <strong>
            v{version} · {scopeText(latest.data.summary)}
          </strong>{" "}
          · {latest.data.tasks.length} tasks{"\n"}
          {latest.data.summary.summary}
        </p>
      ) : null}
    </aside>
  );
}

function Receipt({
  slug,
  plan,
  inChat,
}: {
  slug: string;
  plan: PlanSummary;
  inChat?: boolean;
}) {
  const decision = plan.decision;
  if (!decision) return null;
  const terminal = decision.action === "terminal_consent";
  const delegated = decision.action === "delegated";
  return (
    <section className="flex flex-col gap-8 rounded-m bg-surface p-16">
      <p role="status">
        <strong>
          {planStatus(plan)} v{plan.version}
        </strong>{" "}
        ·{" "}
        {delegated ? (
          "No person approved this revision"
        ) : (
          <>
            {terminal ? "Recorded by " : "By "}
            <PersonName name={decision.actor} />
          </>
        )}{" "}
        · {formatDateTime(decision.at)}
      </p>
      {terminal ? (
        <p>Personal terminal consent, not a signed-in human decision.</p>
      ) : null}
      {decision.reason ? (
        <p className="whitespace-pre-wrap">{decision.reason}</p>
      ) : null}
      {decision.action === "request_changes" ? (
        <p>No tasks were published.</p>
      ) : (
        <ul
          aria-label="Published tasks"
          className="flex flex-wrap gap-x-16 gap-y-6"
        >
          {decision.tasks.map(({ key, id }) => (
            <li key={key}>
              {key} ·{" "}
              <IdLink
                href={idHref(slug, "task", id)}
                target={inChat ? "_blank" : undefined}
                rel="noopener"
              >
                {id}
              </IdLink>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

/** Used by both the full page and the dialog in Messages. Never follow latest_version for a write. */
export function PlanReview({ slug, name, version, inChat }: ReviewProps) {
  const read = useQuery(planCandidateQuery(slug, name, version));
  const session = useQuery(sessionQuery());
  const human = session.data?.authenticated ? session.data.human : null;
  const plan = read.data;
  if (!plan) return <PlanLoadState read={read} />;
  const { summary } = plan;
  const scope = summary.scope;
  const superseded = summary.latest_version !== version;
  return (
    <div className="flex min-w-0 flex-col gap-16 text-15 wrap-anywhere text-text">
      <PlanLoadState read={read} />
      <div className="flex flex-col gap-6">
        <p className="whitespace-pre-wrap">{summary.summary}</p>
        <div className="flex flex-wrap gap-x-12 gap-y-4 text-14 text-text-2">
          <span>
            Prepared by <PersonName name={summary.author} />
          </span>
          <span>{formatDateTime(summary.created_at)}</span>
          <span>
            {summary.source_draft
              ? `Draft: ${summary.source_draft}`
              : "Direct plan"}
          </span>
          {summary.thread && !inChat ? (
            <IdLink href={idHref(slug, "message", summary.thread)}>
              Discussion {summary.thread}
            </IdLink>
          ) : null}
        </div>
        {scope ? (
          <HrefLink
            href={goalPath(
              slug,
              scope.goal,
              scope.goal_version,
              scope.milestone,
            )}
            className={cn(LINK, "self-start")}
            target={inChat ? "_blank" : undefined}
            rel="noopener"
          >
            {scopeText(summary)}
          </HrefLink>
        ) : (
          <p>{scopeText(summary)}</p>
        )}
        {!summary.decision ? (
          <p role="status" className="font-semibold">
            {planStatus(summary)}
          </p>
        ) : null}
      </div>
      {superseded ? (
        <NewVersion
          slug={slug}
          name={name}
          version={summary.latest_version}
          inChat={inChat}
        />
      ) : null}
      <Amendment slug={slug} plan={plan} inChat={inChat} />
      <Receipt slug={slug} plan={summary} inChat={inChat} />
      <FrozenTasks slug={slug} plan={plan} inChat={inChat} />
      {!summary.decision && !superseded ? (
        human && !session.isError ? (
          <DecisionActions
            key={`${slug}:${name}:${String(version)}:${human}`}
            slug={slug}
            plan={summary}
            human={human}
            disabled={read.isFetching || read.isError || session.isFetching}
          />
        ) : (
          <p>Sign in with a human name to decide this plan.</p>
        )
      ) : null}
      {version > 1 ? (
        <HrefLink
          className={cn(LINK, "self-start")}
          href={planReviewPath(slug, name, version - 1)}
          target={inChat ? "_blank" : undefined}
          rel="noopener"
        >
          View previous version (v{version - 1}){inChat ? " in a new tab" : ""}
        </HrefLink>
      ) : null}
    </div>
  );
}

export function PlanReviewScreen(props: ReviewProps) {
  return (
    <div className={PAGE}>
      <HrefLink
        className={cn(LINK, "self-start")}
        href={projectPath(props.slug, "plan-reviews")}
      >
        Plan reviews
      </HrefLink>
      <h1 className={TITLE}>
        {props.name} v{props.version}
      </h1>
      <PlanReview {...props} />
    </div>
  );
}
