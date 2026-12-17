import {
  useMutation,
  useMutationState,
  useQueryClient,
} from "@tanstack/react-query";
import { keys } from "@/api/keys";
import { setProjectAccount } from "@/api/workers";
import { useLiveStatus } from "@/live/status";
import { accountFailure } from "./accountModel";

function accountWrites(slug: string) {
  return ["account-write", slug] as const;
}

/** A switch can outlive the Inbox item or Settings panel that started it. */
export function useAccountStatus(slug: string) {
  const last = useMutationState({
    filters: { mutationKey: accountWrites(slug) },
    select: (mutation) => mutation.state,
  }).at(-1);
  return {
    pending:
      last?.status === "pending" && typeof last.variables === "string"
        ? last.variables
        : undefined,
    failure: last?.status === "error" ? accountFailure(last.error) : null,
  };
}

export function useAccountSelection(slug: string) {
  const client = useQueryClient();
  const status = useAccountStatus(slug);
  const reconnecting = useLiveStatus().state === "reconnecting";
  const write = useMutation({
    mutationKey: accountWrites(slug),
    mutationFn: (account: string) => setProjectAccount(slug, account),
    // A refusal or a lost response also calls for fresh choices in both places.
    onSettled: () =>
      Promise.all([
        client.invalidateQueries({ queryKey: keys.workers(slug) }),
        client.invalidateQueries({ queryKey: keys.needsYou(slug) }),
      ]),
  });
  return { ...status, reconnecting, select: write.mutate };
}
