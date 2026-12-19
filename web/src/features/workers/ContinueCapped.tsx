import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Play } from "lucide-react";
import { keys } from "@/api/keys";
import { continueWorker } from "@/api/workers";
import { Button } from "@/components/button/Button";
import { continueFailure } from "./continue";
import { ErrorNote } from "./parts";
import { RestartStalled } from "./RestartStalled";

/**
 * The person's two steps for a worker that stopped at a spend limit, once the limit is raised: Continue, the same as
 * `fld worker continue <name>`, goes on in its own session, and Restart worker starts a new one. Each button stays
 * pending until the daemon answers.
 */
export function ContinueCapped({ slug, name }: { slug: string; name: string }) {
  const queryClient = useQueryClient();
  const proceed = useMutation({
    mutationFn: () => continueWorker(slug, name),
    onSuccess: () =>
      Promise.all([
        queryClient.invalidateQueries({ queryKey: keys.workers(slug) }),
        queryClient.invalidateQueries({ queryKey: keys.needsYou(slug) }),
      ]),
  });
  return (
    <div className="flex flex-col gap-8">
      <div className="flex flex-wrap items-start gap-8">
        <Button
          size="sm"
          pending={proceed.isPending}
          pendingLabel="Continuing…"
          icon={<Play aria-hidden="true" size={14} />}
          aria-label={`Continue ${name} in its own session`}
          onClick={() => {
            proceed.mutate();
          }}
        >
          Continue {name}
        </Button>
        <RestartStalled slug={slug} name={name} />
      </div>
      {proceed.isError ? (
        <ErrorNote failure={continueFailure(proceed.error)} />
      ) : null}
    </div>
  );
}
