import type { PlanCandidate } from "@/api/planCandidates";
import { IdLink } from "@/components/id/IdLink";
import { parseId } from "@/format/ids";
import { PersonName } from "@/people/PersonName";
import { humanActor } from "@/people/names";
import { idHref } from "@/routes/paths";

type Task = PlanCandidate["tasks"][number];

/** An explicit mark survives both automatic marks. Main's exception never beats the project rule. */
function Review({ task, reviewAll }: { task: Task; reviewAll: boolean }) {
  if (task.review_reason !== null) {
    return (
      <>
        Required ·{" "}
        {task.reviewer ? (
          <PersonName name={humanActor(task.reviewer)} />
        ) : (
          "Any human"
        )}
        <p className="whitespace-pre-wrap">{task.review_reason}</p>
      </>
    );
  }
  if (reviewAll && task.kind === "proposal") {
    return (
      <>
        Required · All proposals need human review
        {task.main_approves ? "; overrides main self-approval" : ""}
      </>
    );
  }
  if (task.main_approves) return <>Main may approve its own work</>;
  if (task.labels.includes("main")) return <>Required · Main’s own work</>;
  return <>No human review mark</>;
}

interface PreviewLinks {
  slug: string;
  inChat?: boolean;
}

function Reference({ slug, value, inChat }: PreviewLinks & { value: string }) {
  return parseId(value)?.kind === "task" ? (
    <IdLink
      href={idHref(slug, "task", value)}
      target={inChat ? "_blank" : undefined}
      rel="noopener"
    >
      {value}
    </IdLink>
  ) : (
    <span className="font-semibold">{value}</span>
  );
}

function TaskPreview({
  slug,
  task,
  reviewAll,
  inChat,
}: PreviewLinks & {
  task: Task;
  reviewAll: boolean;
}) {
  // Before any parent links, an unnamed step goes in the only existing list, or starts Subtasks.
  const firstList = task.checklist[0]?.checklist ?? "Subtasks";
  return (
    <li className="flex min-w-0 flex-col gap-8 rounded-m bg-surface p-16 text-14 wrap-anywhere">
      <h3 className="text-16 font-semibold">
        <span className="text-accent">{task.key}</span> · {task.title}
      </h3>
      <p className="whitespace-pre-wrap">{task.description}</p>
      <dl className="grid grid-cols-1 gap-x-12 gap-y-4 sm:grid-cols-2">
        <div>
          <dt className="text-text-2">Kind</dt>
          <dd>
            {task.kind}
            {task.feature ? " · Feature parent (flow test required)" : ""}
          </dd>
        </div>
        <div>
          <dt className="text-text-2">Worker model</dt>
          <dd>{task.model ?? "No override"}</dd>
        </div>
        <div>
          <dt className="text-text-2">Area</dt>
          <dd>{task.area ?? "Unassigned"}</dd>
        </div>
        <div>
          <dt className="text-text-2">Labels</dt>
          <dd>{task.labels.join(", ") || "None"}</dd>
        </div>
        <div>
          <dt className="text-text-2">Needs</dt>
          <dd className="flex flex-wrap gap-x-8">
            {task.needs.length === 0
              ? "None"
              : task.needs.map((value, index) => (
                  <Reference
                    slug={slug}
                    key={index}
                    value={value}
                    inChat={inChat}
                  />
                ))}
          </dd>
        </div>
        <div>
          <dt className="text-text-2">Parent</dt>
          <dd>
            {task.parent ? (
              <Reference slug={slug} value={task.parent} inChat={inChat} />
            ) : (
              "None"
            )}
          </dd>
        </div>
        <div>
          <dt className="text-text-2">Human review</dt>
          <dd>
            <Review task={task} reviewAll={reviewAll} />
          </dd>
        </div>
        <div>
          <dt className="text-text-2">Hold</dt>
          <dd>
            {task.hold === null ? (
              "Not held"
            ) : (
              <>
                <strong>On hold</strong>
                <p className="whitespace-pre-wrap">{task.hold}</p>
              </>
            )}
          </dd>
        </div>
      </dl>
      {task.checklist.length > 0 ? (
        <ol aria-label="Checklist" className="list-decimal pl-20">
          {task.checklist.map((step, index) => (
            <li key={index}>
              <strong>{step.checklist ?? firstList}</strong>: {step.text}
            </li>
          ))}
        </ol>
      ) : null}
    </li>
  );
}

export function FrozenTasks({
  slug,
  plan,
  inChat,
}: PreviewLinks & { plan: PlanCandidate }) {
  return (
    <section className="flex flex-col gap-8">
      <h2 className="font-title text-18 font-semibold">
        Frozen tasks ({plan.tasks.length})
      </h2>
      <p className="text-14 text-text-2">
        {plan.summary.review_all
          ? "All proposals require human review."
          : "Project-wide review of all proposals is off."}{" "}
        A parent waits for its linked children. A hold prevents work from
        starting until it is cleared.
      </p>
      <ol className="flex flex-col gap-12">
        {plan.tasks.map((task) => (
          <TaskPreview
            key={task.key}
            task={task}
            slug={slug}
            reviewAll={plan.summary.review_all}
            inChat={inChat}
          />
        ))}
      </ol>
    </section>
  );
}
