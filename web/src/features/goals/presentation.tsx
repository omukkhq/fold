import type { UseQueryResult } from "@tanstack/react-query";
import { apiErrorCode } from "@/api/errors";
import { Button } from "@/components/button/Button";
import { FailurePanel } from "@/components/states/FailurePanel";
import { failureText } from "@/format/failure";

export const PAGE =
  "mx-auto flex w-full max-w-thread-column flex-col gap-16 px-16 py-20 text-15 wrap-anywhere text-text md:px-24 md:py-28";
export const TITLE =
  "font-title text-24 leading-tight font-semibold md:text-28";

export function GoalLoadState({
  read,
}: {
  read: Pick<UseQueryResult, "data" | "error" | "isRefetching" | "refetch">;
}) {
  if (read.isRefetching)
    return (
      <p role="status" className="text-14 text-text-2">
        Refreshing goals…
      </p>
    );
  if (!read.error) return null;
  return (
    <FailurePanel
      title={
        read.data
          ? "Refresh failed. Showing the last saved data."
          : "Could not load goal data"
      }
      code={apiErrorCode(read.error)}
      text={failureText(read.error)}
      action={<Button onClick={() => void read.refetch()}>Retry</Button>}
    />
  );
}
