import { RotateCcw } from "lucide-react";
import type { AccountProvider, ProviderAccount } from "@/api/workers";
import { Button } from "@/components/button/Button";
import {
  retryTargets,
  switchProgress,
} from "../features/settings/accountModel";
import { useAccountRetry } from "../features/settings/useAccountSelection";
import { ErrorNote } from "../features/workers/parts";

/** What the provider's latest selection achieved while it is not fully applied, and Retry failed for the agents that failed after it. Only a named human retries; the retry stays pending until the daemon answers. */
export function SwitchProgress({
  slug,
  provider,
  view,
  named,
  disabled = false,
}: {
  slug: string;
  provider: AccountProvider;
  view: ProviderAccount | null;
  named: boolean;
  disabled?: boolean;
}) {
  const retry = useAccountRetry(slug, provider, view?.account ?? "");
  const progress = view ? switchProgress(view) : null;
  if (progress === null || view === null) return null;
  const failed = named ? retryTargets(view) : [];
  return (
    <div className="flex max-w-full flex-col items-start gap-6">
      <p role="status" className="text-13 wrap-anywhere text-text">
        {progress}
      </p>
      {failed.length === 0 ? null : (
        <Button
          size="sm"
          icon={<RotateCcw aria-hidden="true" size={14} />}
          disabled={disabled}
          pending={retry.pending}
          pendingLabel="Retrying the failed agents…"
          onClick={() => {
            retry.retry(failed);
          }}
        >
          Retry failed
        </Button>
      )}
      {retry.failure === null ? null : <ErrorNote failure={retry.failure} />}
    </div>
  );
}
