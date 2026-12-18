import { useQuery } from "@tanstack/react-query";
import { ChevronDown, Repeat } from "lucide-react";
import { sessionQuery } from "@/api/queries";
import type { AccountProvider } from "@/api/workers";
import { providerNames } from "../features/settings/accountModel";
import { Button } from "@/components/button/Button";
import { Menu } from "@/components/overlay/Menu";
import { cn } from "@/lib/cn";
import { useAccountSelection } from "../features/settings/useAccountSelection";
import { ErrorNote } from "../features/workers/parts";
import {
  SWITCH_ACCOUNT,
  switchItems,
  switchPendingLabel,
} from "./limitActionsModel";

/** Account selection does not resume a paused project or confirm that a worker started. */
export function LimitActions({
  slug,
  provider,
  selected,
  accounts,
  refreshing = false,
  className,
}: {
  slug: string;
  provider: AccountProvider;
  selected: string;
  accounts: readonly string[];
  refreshing?: boolean;
  className?: string;
}) {
  const session = useQuery(sessionQuery());
  const { pending, failure, reconnecting, select } = useAccountSelection(
    slug,
    provider,
    selected,
  );
  const named = !session.isError && (session.data?.human ?? null) !== null;
  const items = named ? switchItems(accounts) : null;
  return (
    <div
      className={cn("flex max-w-full flex-col items-start gap-6", className)}
    >
      <div className="flex max-w-full flex-wrap items-center gap-6">
        {items === null ? null : (
          <Menu
            minTriggerWidth
            trigger={
              <Button
                variant="quiet"
                disabled={reconnecting || refreshing}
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
              disabled: reconnecting || refreshing || pending !== undefined,
              onSelect: () => {
                select(item.account);
              },
            }))}
          />
        )}
      </div>
      <p className="text-13 wrap-anywhere text-text-2">
        {providerNames[provider]} · Selected: {selected || "None"}.{" "}
        {reconnecting
          ? "Live updates paused. Check the choices after reconnecting."
          : !named
            ? "Sign in as a person to choose a login."
            : items === null
              ? "No other login available. Check Settings → Accounts."
              : "A switch affects only this provider’s managed agents. A new session may be needed. Check launches in Agents."}
      </p>
      {failure === null ? null : <ErrorNote failure={failure} />}
    </div>
  );
}
