import { useQuery } from "@tanstack/react-query";
import { ChevronDown, Repeat, RotateCcw } from "lucide-react";
import { sessionQuery, workersQuery } from "@/api/queries";
import type { AccountProvider } from "@/api/workers";
import {
  projectAccount,
  providerName,
  retryTargets,
  switchSummary,
} from "../features/settings/accountModel";
import { Button } from "@/components/button/Button";
import { Menu } from "@/components/overlay/Menu";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { projectPath } from "@/routes/paths";
import {
  useAccountRetry,
  useAccountSelection,
} from "../features/settings/useAccountSelection";
import { ErrorNote } from "../features/workers/parts";
import { HrefLink } from "./HrefLink";
import {
  limitCounts,
  SWITCH_ACCOUNT,
  switchItems,
  switchPendingLabel,
  waitText,
} from "./limitActionsModel";

/** Account selection does not resume a paused project or confirm that a worker started. The daemon decides which accounts a switch may choose; the project's account choices only label them. */
export function LimitActions({
  slug,
  provider,
  selected,
  accounts,
  waiting = [],
  wait,
  refreshing = false,
  className,
  onNavigate,
}: {
  slug: string;
  provider: AccountProvider;
  selected: string;
  accounts: readonly string[];
  /** The agents whose turns wait on the incident. */
  waiting?: readonly string[];
  /** Shown when the place has no other words for the wait: the reset, or a refused login. */
  wait?: { reset: string | null; login: boolean };
  refreshing?: boolean;
  className?: string;
  /** Called when a link leaves the place, such as an Inbox that closes. */
  onNavigate?: () => void;
}) {
  const session = useQuery(sessionQuery());
  const workers = useQuery(workersQuery(slug));
  const view = workers.data ? projectAccount(workers.data, provider) : null;
  const { pending, failure, reconnecting, select } = useAccountSelection(
    slug,
    provider,
    selected,
  );
  const retry = useAccountRetry(slug, provider, selected);
  const named = !session.isError && (session.data?.human ?? null) !== null;
  const items = named ? switchItems(accounts, view) : null;
  const counts = limitCounts(workers.data, provider, waiting);
  const change = view?.switch ?? null;
  const progress =
    change !== null && change.result !== "applied" && view
      ? switchSummary(view)
      : null;
  const failed = view && named ? retryTargets(view) : [];
  const busy =
    reconnecting || refreshing || pending !== undefined || retry.pending;
  return (
    <div
      className={cn("flex max-w-full flex-col items-start gap-6", className)}
    >
      {counts === null ? null : (
        <p className="text-13 wrap-anywhere text-text">{counts}</p>
      )}
      <div className="flex max-w-full flex-wrap items-center gap-x-12 gap-y-6">
        {items === null ? null : (
          <Menu
            minTriggerWidth
            trigger={
              <Button
                variant="quiet"
                disabled={reconnecting || refreshing || retry.pending}
                pending={pending !== undefined}
                pendingLabel={switchPendingLabel(pending ?? "")}
                icon={<Repeat aria-hidden="true" size={16} />}
                className="w-switch-account max-w-full min-w-0 overflow-hidden"
              >
                <span className="min-w-0 flex-1 truncate text-left">
                  {SWITCH_ACCOUNT}
                </span>
                <ChevronDown
                  aria-hidden="true"
                  size={14}
                  className="shrink-0 text-text-2"
                />
              </Button>
            }
            items={items.map((item) => ({
              label: item.label,
              hint: item.hint === "" ? undefined : item.hint,
              disabled: item.disabled || busy,
              onSelect: () => {
                select(item.account);
              },
            }))}
          />
        )}
        {failed.length === 0 ? null : (
          <Button
            size="sm"
            icon={<RotateCcw aria-hidden="true" size={14} />}
            disabled={busy}
            pending={retry.pending}
            pendingLabel="Retrying the failed agents…"
            onClick={() => {
              retry.retry(failed);
            }}
          >
            Retry failed
          </Button>
        )}
        <HrefLink
          href={`${projectPath(slug, "settings")}#accounts`}
          onClick={onNavigate}
          className={cn(
            "rounded-s text-13 text-text-2 underline underline-offset-2 hover:text-text",
            focusRing,
          )}
        >
          Manage logins
        </HrefLink>
      </div>
      {progress === null ? null : (
        <p role="status" className="text-13 wrap-anywhere text-text">
          {progress}
        </p>
      )}
      {wait === undefined ? null : (
        <p className="text-13 wrap-anywhere text-text-2">
          {waitText(selected, wait.reset, wait.login)}
        </p>
      )}
      <p className="text-13 wrap-anywhere text-text-2">
        {providerName(provider)} · Selected: {selected || "None"}.{" "}
        {reconnecting
          ? "Live updates paused. Check the choices after reconnecting."
          : !named
            ? "Sign in as a person to choose a login."
            : items === null
              ? "No other login available. Check Settings → Accounts."
              : "A switch affects only this provider’s managed agents. A new session may be needed. Check launches in Agents."}
      </p>
      {failure === null ? null : <ErrorNote failure={failure} />}
      {retry.failure === null ? null : <ErrorNote failure={retry.failure} />}
    </div>
  );
}
