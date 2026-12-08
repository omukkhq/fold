import { RefreshCw } from "lucide-react";
import { useQuery } from "@tanstack/react-query";
import { apiErrorCode } from "@/api/errors";
import { checkRunQuery, sessionQuery } from "@/api/queries";
import { MissingPanel } from "@/app/MissingPanel";
import { Button } from "@/components/button/Button";
import { Id } from "@/components/id/Id";
import { FailurePanel } from "@/components/states/FailurePanel";
import { Skeleton } from "@/components/states/Skeleton";
import { useNow } from "@/live/useNow";
import { subjectParts } from "../checks/rows";
import { SubjectLine } from "../checks/SubjectLine";
import { CheckRunsView } from "./CheckRunsView";
import { checkRunItems, checkRunStepHref } from "./checkRunItems";

/** One check run by its id: its commands on one side and the log of the chosen command beside them. The run of main's direct change belongs to no proposal, so this screen is where its state links to. */
export function CheckRunScreen({
  slug,
  id,
  step,
}: {
  slug: string;
  id: string;
  step: string | undefined;
}) {
  const run = useQuery(checkRunQuery(slug, id));
  const session = useQuery(sessionQuery());
  const now = useNow(true, 30_000);
  if (run.isPending) {
    return (
      <div className="flex flex-col gap-16 px-16 pt-18 pb-24 md:px-24">
        <Skeleton />
        <Skeleton className="flex-1" />
      </div>
    );
  }
  if (!run.data) {
    if (apiErrorCode(run.error) === "check_run_not_found") {
      return <MissingPanel slug={slug} missing={{ kind: "checkrun", id }} />;
    }
    return (
      <div className="px-16 pt-20 pb-24 md:px-24">
        <FailurePanel
          title="The check run could not load."
          text="The daemon answered with an error. Nothing is lost; try again."
          code={apiErrorCode(run.error)}
          action={
            <Button
              size="sm"
              icon={<RefreshCw aria-hidden="true" size={14} />}
              onClick={() => void run.refetch()}
            >
              Retry
            </Button>
          }
        />
      </div>
    );
  }
  const subject = subjectParts(run.data);
  return (
    <div className="flex min-w-0 flex-col">
      <h1 className="px-16 pt-20 text-24 leading-tight font-semibold text-text md:px-24">
        Check run <Id>{run.data.id}</Id>
      </h1>
      {subject.length === 0 ? null : (
        <p className="px-16 pt-4 text-15 text-text-2 md:px-24">
          Checks <SubjectLine slug={slug} parts={subject} />
        </p>
      )}
      <CheckRunsView
        slug={slug}
        items={checkRunItems(run.data)}
        search={{ run: run.data.id, step }}
        stepHref={(runId, name) => checkRunStepHref(slug, runId, name)}
        now={now}
        human={session.data?.human ?? null}
      />
    </div>
  );
}
