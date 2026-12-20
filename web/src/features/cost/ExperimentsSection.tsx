import { useQuery } from "@tanstack/react-query";
import { FlaskConical, RefreshCw } from "lucide-react";
import { experimentsQuery } from "@/api/experiments";
import { apiErrorCode } from "@/api/errors";
import { Button } from "@/components/button/Button";
import { Card } from "@/components/card/Card";
import { Id } from "@/components/id/Id";
import { EmptyPanel } from "@/components/states/EmptyPanel";
import { FailurePanel } from "@/components/states/FailurePanel";
import { Skeleton } from "@/components/states/Skeleton";
import { armLine, experimentSummary, experimentTitle } from "./experiments";

/** The project's experiments on a role's launch settings, each arm with its numbers. A human starts and decides them with `fld experiment`; adoption changes no setting by itself. */
export function ExperimentsSection({ slug }: { slug: string }) {
  const query = useQuery(experimentsQuery(slug));
  const list = query.data;
  return (
    <section aria-label="Experiments" className="flex flex-col gap-8">
      <h2 className="text-16 leading-tight font-semibold text-text">
        Experiments
      </h2>
      {query.isError ? (
        <FailurePanel
          title="Could not load the experiments"
          text="The daemon answered with an error. Nothing is lost; try again."
          code={apiErrorCode(query.error)}
          action={
            <Button
              icon={<RefreshCw aria-hidden="true" size={16} />}
              onClick={() => void query.refetch()}
            >
              Try again
            </Button>
          }
        />
      ) : !list ? (
        <Skeleton />
      ) : list.experiments.length === 0 ? (
        <EmptyPanel icon={FlaskConical} title="No experiments">
          Run fld experiment start in the project folder to compare two launch
          settings of a role on real tasks.
        </EmptyPanel>
      ) : (
        <ul className="flex flex-col gap-12">
          {list.experiments.map((experiment) => (
            <li key={experiment.id}>
              <Card className="flex flex-col gap-8">
                <p className="flex flex-wrap items-baseline gap-x-8 text-15 font-semibold text-text">
                  <Id>{experiment.id}</Id>
                  <span className="min-w-0 wrap-anywhere">
                    {experimentTitle(experiment)}
                  </span>
                  <span className="text-13 font-normal text-text-2">
                    {experiment.state}
                  </span>
                </p>
                {[
                  armLine(
                    "Control",
                    experiment.control,
                    experiment.control_arm,
                  ),
                  armLine(
                    "Treatment",
                    experiment.treatment,
                    experiment.treatment_arm,
                  ),
                ].map((line) => (
                  <div
                    key={line.name}
                    className="flex flex-col gap-2 text-13 text-text-2 tabular-nums"
                  >
                    <p className="font-medium text-text">
                      {line.name} · {line.value} · {line.outcome}
                    </p>
                    <p>{line.cost}</p>
                    <p>{line.tokens}</p>
                    <p>{line.retries}</p>
                    {line.outside === null ? null : <p>{line.outside}</p>}
                  </div>
                ))}
                {experimentSummary(experiment).map((line) => (
                  <p key={line} className="text-13 text-text tabular-nums">
                    {line}
                  </p>
                ))}
              </Card>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
