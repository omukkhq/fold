import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { FastForward, RotateCcw, type LucideIcon } from "lucide-react";
import { keys } from "@/api/keys";
import { sessionQuery } from "@/api/queries";
import { overrideSetupPreflight, runSetupPreflightAgain } from "@/api/workers";
import { Button } from "@/components/button/Button";
import { CodeText } from "@/components/code/CodeText";
import { ErrorNote } from "@/features/workers/parts";
import { EndLog } from "./EndLog";
import {
  setupButtons,
  setupDone,
  setupFailure,
  type SetupAction,
  type SetupView,
} from "./setupPreflightModel";

const ICONS: Readonly<Record<SetupAction, LucideIcon>> = {
  run_setup_again: RotateCcw,
  let_starts_continue: FastForward,
};

/** Under the line of a failed setup preflight: the end of its log, then what the human can do. Both writes share one state, so neither can be sent while the other is in flight, and each stays pending until Needs you is read again. */
export function SetupPreflight({
  slug,
  setup,
}: {
  slug: string;
  setup: SetupView;
}) {
  const session = useQuery(sessionQuery());
  const queryClient = useQueryClient();
  const write = useMutation({
    mutationFn: (action: SetupAction) =>
      action === "run_setup_again"
        ? runSetupPreflightAgain(slug)
        : overrideSetupPreflight(slug),
    // A refusal such as `no_failed_preflight` means the item is old, so it is read again too.
    onSettled: () =>
      queryClient.invalidateQueries({ queryKey: keys.needsYou(slug) }),
  });
  const buttons = setupButtons(setup.actions, session.data?.human ?? null);
  return (
    <div className="flex min-w-0 flex-col items-start gap-8">
      {setup.log === null ? (
        <p className="text-13 text-text-2">The setup wrote no output.</p>
      ) : (
        <div className="w-full min-w-0">
          <EndLog log={setup.log} label="End of the setup log" />
        </div>
      )}
      {buttons.length === 0 ? null : (
        <div className="flex flex-wrap gap-6">
          {buttons.map(({ action, label, pendingLabel }) => {
            const Icon = ICONS[action];
            return (
              <Button
                key={action}
                size="sm"
                disabled={write.isPending}
                pending={write.isPending && write.variables === action}
                pendingLabel={pendingLabel}
                icon={<Icon aria-hidden="true" size={14} />}
                onClick={() => {
                  write.mutate(action);
                }}
              >
                {label}
              </Button>
            );
          })}
        </div>
      )}
      {write.isSuccess ? (
        <p role="status" className="text-13 text-text-2">
          <CodeText text={setupDone(write.variables, write.data.revision)} />
        </p>
      ) : null}
      {write.isError ? <ErrorNote failure={setupFailure(write.error)} /> : null}
    </div>
  );
}
