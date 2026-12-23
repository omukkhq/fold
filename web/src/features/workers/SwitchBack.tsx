import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Undo2 } from "lucide-react";
import { keys } from "@/api/keys";
import { workersQuery } from "@/api/queries";
import {
  applyRoleSettings,
  restartWorker,
  setAgentSettings,
} from "@/api/workers";
import { Button } from "@/components/button/Button";
import { ErrorNote } from "./parts";
import {
  runSwitchBack,
  switchBackFailure,
  switchBackPlan,
  type SwitchBackTarget,
} from "./switchBackModel";

/**
 * Switch back for a worker whose start failed on the runtime a person moved it to: one press sets its role back to the
 * runtime and model it ran before, continues the worker with them and starts it again, through the same requests as
 * Settings → Agents and Restart worker. The words next to the button name the destination, and the button stays
 * pending until the daemon answered the last request.
 */
export function SwitchBack({
  slug,
  target,
}: {
  slug: string;
  target: SwitchBackTarget;
}) {
  const client = useQueryClient();
  const workers = useQuery(workersQuery(slug));
  const planned = switchBackPlan(target, workers.data);
  const plan = "plan" in planned ? planned.plan : null;
  const back = useMutation({
    mutationFn: async () => {
      if (plan === null) return;
      await runSwitchBack(plan, {
        settings: (body) => setAgentSettings(slug, body),
        apply: (body) => applyRoleSettings(slug, target.agent, body),
        restart: () => restartWorker(slug, target.agent, {}),
      });
    },
    onSettled: () =>
      Promise.all([
        client.invalidateQueries({ queryKey: keys.workers(slug) }),
        client.invalidateQueries({ queryKey: keys.needsYou(slug) }),
      ]),
  });
  return (
    <div className="flex flex-col items-start gap-8">
      {plan === null ? (
        <p className="text-13 text-text-2">
          {"blocked" in planned ? planned.blocked : null}
        </p>
      ) : (
        <>
          <p className="text-13 text-text-2">{plan.description}</p>
          <Button
            size="sm"
            pending={back.isPending}
            pendingLabel="Switching back…"
            icon={<Undo2 aria-hidden="true" size={14} />}
            onClick={() => {
              back.mutate();
            }}
          >
            {plan.label}
          </Button>
        </>
      )}
      {back.isError ? (
        <ErrorNote failure={switchBackFailure(back.error)} />
      ) : null}
    </div>
  );
}
