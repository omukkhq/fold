import { useMutation, useQueryClient } from "@tanstack/react-query";
import { RotateCcw } from "lucide-react";
import { keys } from "@/api/keys";
import { restartWorker } from "@/api/workers";
import { HrefLink } from "@/app/HrefLink";
import { Button } from "@/components/button/Button";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { projectPath } from "@/routes/paths";
import { ErrorNote } from "../workers/parts";
import { restartFailure } from "../workers/restart";
import type { RoleRepair } from "./agentModel";

const LINK = cn(
  "rounded-s text-14 text-text underline underline-offset-2",
  focusRing,
);

/** The link to the project's logins, the repair of a missing or refused login. */
export function AccountsLink({ slug }: { slug: string }) {
  return (
    <HrefLink
      href={`${projectPath(slug, "settings")}#accounts`}
      className={LINK}
    >
      Open Accounts
    </HrefLink>
  );
}

/** One press starts the agent again in a new session on its assignment's runtime and model; the button stays pending until the daemon answers. */
function RetryAgent({
  slug,
  repair,
  disabled,
}: {
  slug: string;
  repair: RoleRepair;
  disabled: boolean;
}) {
  const client = useQueryClient();
  const restart = useMutation({
    mutationFn: () => restartWorker(slug, repair.name, {}),
    onSettled: () =>
      Promise.all([
        client.invalidateQueries({ queryKey: keys.workers(slug) }),
        client.invalidateQueries({ queryKey: keys.needsYou(slug) }),
      ]),
  });
  return (
    <>
      <Button
        size="sm"
        icon={<RotateCcw aria-hidden="true" size={14} />}
        aria-label={
          restart.isPending
            ? `Retrying ${repair.name}…`
            : `Retry ${repair.name} in a new session`
        }
        disabled={disabled || repair.blocked !== null}
        pending={restart.isPending}
        pendingLabel={`Retrying ${repair.name}…`}
        onClick={() => {
          restart.mutate();
        }}
      >
        Retry in a new session
      </Button>
      {restart.isError ? (
        <ErrorNote failure={restartFailure(restart.error)} />
      ) : null}
    </>
  );
}

/** The agents of one role that stopped on a failed launch or wait for a working login, each with its repair. */
export function AgentRepairs({
  slug,
  repairs,
  disabled,
}: {
  slug: string;
  repairs: readonly RoleRepair[];
  disabled: boolean;
}) {
  if (repairs.length === 0) return null;
  return (
    <ul aria-label="Agents to repair" className="flex flex-col gap-8">
      {repairs.map((repair) => (
        <li
          key={repair.name}
          className="flex flex-col items-start gap-6 rounded-m bg-fill px-12 py-8"
        >
          <p className="text-14 text-text">
            <span className="font-medium">@{repair.name}</span> ·{" "}
            {repair.reason}
          </p>
          {repair.blocked === null ? null : (
            <p className="text-13 text-text-2">{repair.blocked}</p>
          )}
          <div className="flex flex-wrap items-center gap-12">
            {repair.retry ? (
              <RetryAgent slug={slug} repair={repair} disabled={disabled} />
            ) : null}
            {repair.accounts ? <AccountsLink slug={slug} /> : null}
          </div>
        </li>
      ))}
    </ul>
  );
}
