import { useQuery } from "@tanstack/react-query";
import { RefreshCw } from "lucide-react";
import { apiErrorCode } from "@/api/errors";
import { workersQuery } from "@/api/queries";
import type { AccountProvider, WorkerList } from "@/api/workers";
import { Button } from "@/components/button/Button";
import { FieldHintClass, SENTENCE_HINT } from "@/components/form/Field";
import { Select } from "@/components/form/controls";
import { FailurePanel } from "@/components/states/FailurePanel";
import { Skeleton } from "@/components/states/Skeleton";
import { ErrorNote } from "../workers/parts";
import { roleName } from "../workers/team";
import {
  accountFailure,
  accountHint,
  accountOptions,
  projectAccount,
  providerNames,
  providers,
  runtimeNames,
  runtimesOf,
  shownValue,
} from "./accountModel";
import { useAccountSelection } from "./useAccountSelection";

function AccountChoice({
  slug,
  provider,
  list,
  disabled,
}: {
  slug: string;
  provider: AccountProvider;
  list: WorkerList;
  disabled: boolean;
}) {
  const view = projectAccount(list, provider);
  const runtimes = runtimesOf(list, provider);
  const { pending, failure, reconnecting, select } = useAccountSelection(
    slug,
    provider,
    view?.account ?? "",
  );
  if (!view) return null;
  const value = shownValue(view, pending);
  const roles = list.roles
    .filter(
      (entry) =>
        runtimes.includes(entry.runtime) &&
        (entry.role !== "main" || list.main_supervised),
    )
    .map((entry) => roleName(entry.role));
  const active = list.workers.filter(
    ({ route }) => route?.running && runtimes.includes(route.runtime),
  ).length;
  return (
    <div className="flex min-w-0 flex-col gap-6 wrap-anywhere">
      <h3 className="text-15 font-semibold text-text">
        {providerNames[provider]} ·{" "}
        {runtimes.map((runtime) => runtimeNames[runtime]).join(", ")}
      </h3>
      <Select
        label={`${providerNames[provider]} account`}
        hint={
          reconnecting && pending === undefined
            ? "Live updates paused. Check the selection after reconnecting."
            : accountHint(view, pending !== undefined, provider)
        }
        value={value}
        disabled={
          disabled ||
          reconnecting ||
          pending !== undefined ||
          !view.accounts.length
        }
        onChange={(event) => {
          select(event.target.value);
        }}
      >
        {accountOptions(view, value).map((option) => (
          <option
            key={option.value}
            value={option.value}
            disabled={!view.accounts.includes(option.value)}
          >
            {option.label}
          </option>
        ))}
      </Select>
      <p className="text-13 text-text-2">
        {roles.length ? roles.join(", ") : "No roles selected"} · {active}{" "}
        running
      </p>
      <span className="sr-only" role="status">
        {pending
          ? `Selecting ${providerNames[provider]} login ${pending}…`
          : null}
      </span>
      {failure ? <ErrorNote failure={failure} /> : null}
    </div>
  );
}

/** Each choice saves at once and stays pending until the daemon answers and the list is read again. */
export function AccountPanel({
  slug,
  canWrite,
  className,
}: {
  slug: string;
  canWrite: boolean;
  className: string;
}) {
  // A sign-in on the host can change the choices without a project event.
  const workers = useQuery({
    ...workersQuery(slug),
    refetchOnMount: "always",
    refetchOnWindowFocus: "always",
  });
  if (workers.isPending) return <Skeleton />;
  if (workers.isError || workers.data.limits === null) {
    return (
      <FailurePanel
        title={
          workers.isError
            ? "Could not load the project's account"
            : "Account selection unknown"
        }
        text={
          workers.isError
            ? accountFailure(workers.error).text
            : "fold could not read .fold/config.toml. Check the file, then try again."
        }
        code={apiErrorCode(workers.error)}
        action={
          <Button
            icon={<RefreshCw aria-hidden="true" size={16} />}
            onClick={() => void workers.refetch()}
          >
            Try again
          </Button>
        }
      />
    );
  }
  const disabled = !canWrite || workers.isFetching || workers.isStale;
  return (
    <div className={className}>
      <FieldHintClass value={SENTENCE_HINT}>
        {providers(workers.data).map((provider) => {
          const view = projectAccount(workers.data, provider);
          return provider === "openai" &&
            !view?.account &&
            !view?.accounts.length ? (
            <p key={provider} className="text-14 wrap-anywhere text-text-2">
              To connect OpenAI for{" "}
              {runtimesOf(workers.data, provider)
                .map((runtime) => runtimeNames[runtime])
                .join(", ")}
              , run{" "}
              <code>fld account login &lt;name&gt; --provider openai</code> on
              the host, then refresh accounts.
            </p>
          ) : (
            <AccountChoice
              key={`${slug}:${provider}:${view?.account ?? ""}`}
              slug={slug}
              provider={provider}
              list={workers.data}
              disabled={disabled}
            />
          );
        })}
      </FieldHintClass>
      <Button
        size="sm"
        icon={<RefreshCw aria-hidden="true" size={14} />}
        onClick={() => void workers.refetch()}
        className="self-start"
        pending={workers.isFetching}
        pendingLabel="Refreshing accounts…"
      >
        Refresh accounts
      </Button>
    </div>
  );
}
