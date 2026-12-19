import {
  useMutation,
  useMutationState,
  useQueryClient,
} from "@tanstack/react-query";
import { keys } from "@/api/keys";
import {
  type AccountProvider,
  retryAccountSwitch,
  setProjectAccount,
  type VerifyLoginBody,
  verifyLogin,
} from "@/api/workers";
import { useLiveStatus } from "@/live/status";
import { accountFailure } from "./accountModel";

function accountWrites(slug: string, provider: AccountProvider) {
  return ["account-write", slug, provider] as const;
}

/** Whether a switch of any provider's account is under way in the project. */
export function useAnyAccountPending(slug: string): boolean {
  return (
    useMutationState({
      filters: { mutationKey: ["account-write", slug], status: "pending" },
    }).length > 0
  );
}

/** A switch can outlive the Inbox item or Settings panel that started it. */
export function useAccountStatus(slug: string, provider: AccountProvider) {
  const last = useMutationState({
    filters: { mutationKey: accountWrites(slug, provider) },
    select: (mutation) => mutation.state,
  }).at(-1);
  return {
    pending:
      last?.status === "pending" && typeof last.variables === "string"
        ? last.variables
        : undefined,
    failure:
      last?.status === "error" ? accountFailure(last.error, provider) : null,
  };
}

export function useAccountSelection(
  slug: string,
  provider: AccountProvider,
  expected: string,
) {
  const client = useQueryClient();
  const status = useAccountStatus(slug, provider);
  const reconnecting = useLiveStatus().state === "reconnecting";
  const write = useMutation({
    mutationKey: accountWrites(slug, provider),
    mutationFn: (account: string) =>
      setProjectAccount(slug, {
        provider,
        account,
        expected_account: expected,
      }),
    // A refusal or a lost response also calls for fresh choices in both places.
    onSettled: () =>
      Promise.all([
        client.invalidateQueries({ queryKey: keys.workers(slug) }),
        client.invalidateQueries({ queryKey: keys.needsYou(slug) }),
      ]),
  });
  return { ...status, reconnecting, select: write.mutate };
}

/** Whether a retry of the provider's failed agents is under way, from any place that started it. */
export function useAccountRetryPending(
  slug: string,
  provider: AccountProvider,
): boolean {
  return (
    useMutationState({
      filters: {
        mutationKey: ["account-retry", slug, provider],
        status: "pending",
      },
    }).length > 0
  );
}

/** A retry of the agents that failed on the provider's selection; it stays pending until the daemon answers and the list is read again. */
export function useAccountRetry(
  slug: string,
  provider: AccountProvider,
  expected: string,
) {
  const client = useQueryClient();
  const retry = useMutation({
    mutationKey: ["account-retry", slug, provider],
    mutationFn: (agents: string[]) =>
      retryAccountSwitch(slug, {
        provider,
        expected_account: expected,
        agents,
      }),
    onSettled: () =>
      Promise.all([
        client.invalidateQueries({ queryKey: keys.workers(slug) }),
        client.invalidateQueries({ queryKey: keys.needsYou(slug) }),
      ]),
  });
  return {
    pending: retry.isPending,
    failure: retry.isError ? accountFailure(retry.error, provider) : null,
    retry: retry.mutate,
  };
}

/** A person's check of one login; it stays pending until the daemon answers, which can take up to a minute, and the list is read again. */
export function useLoginVerify(slug: string, provider: AccountProvider) {
  const client = useQueryClient();
  const verify = useMutation({
    mutationKey: ["login-verify", slug, provider],
    mutationFn: (body: VerifyLoginBody) => verifyLogin(slug, body),
    onSettled: () => client.invalidateQueries({ queryKey: keys.workers(slug) }),
  });
  return {
    pending: verify.isPending ? verify.variables : undefined,
    result: verify.isSuccess ? verify.data : undefined,
    done: verify.isSuccess ? verify.variables : undefined,
    failure: verify.isError ? accountFailure(verify.error, provider) : null,
    verify: verify.mutate,
  };
}
