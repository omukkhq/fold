import { useQuery } from "@tanstack/react-query";
import { RefreshCw, RotateCcw, ShieldCheck, Undo2 } from "lucide-react";
import { useState } from "react";
import { apiErrorCode } from "@/api/errors";
import { workersQuery } from "@/api/queries";
import type { AccountProvider, WorkerList } from "@/api/workers";
import { Chip } from "@/components/badge/Chip";
import { Button } from "@/components/button/Button";
import { FieldHintClass, SENTENCE_HINT } from "@/components/form/Field";
import { Select } from "@/components/form/controls";
import { Dialog } from "@/components/overlay/Dialog";
import { FailurePanel } from "@/components/states/FailurePanel";
import { Skeleton } from "@/components/states/Skeleton";
import { ErrorNote } from "../workers/parts";
import { roleName } from "../workers/team";
import {
  accountFailure,
  accountHint,
  accountOptions,
  canVerify,
  type LoginRow,
  loginBadges,
  loginKindNames,
  loginRows,
  loginUse,
  loginUsed,
  outcomeLine,
  paidCheckText,
  projectAccount,
  providerName,
  providerOf,
  providers,
  retryTargets,
  runtimeNames,
  selectedVsRunning,
  shownValue,
  switchBackTarget,
  switchSummary,
  verifyBody,
  verifyLabel,
  verifyResult,
} from "./accountModel";
import {
  useAccountRetry,
  useAccountRetryPending,
  useAccountSelection,
  useLoginVerify,
} from "./useAccountSelection";

/** Each named login with how fold holds it and whether fold verified it. A Verify of a Claude Code login asks first, because its check is a paid turn. */
function LoginList({
  slug,
  provider,
  list,
  rows,
  disabled,
}: {
  slug: string;
  provider: AccountProvider;
  list: WorkerList;
  rows: LoginRow[];
  disabled: boolean;
}) {
  const check = useLoginVerify(slug, provider);
  const [asking, setAsking] = useState<LoginRow | null>(null);
  if (!rows.length) return null;
  const busy = disabled || check.pending !== undefined;
  const askText = asking ? paidCheckText(asking.account, asking.login) : null;
  return (
    <div className="flex flex-col gap-4">
      <h4 className="text-13 font-semibold text-text">Logins</h4>
      <ul className="flex flex-col gap-4">
        {rows.map((row) => {
          const use = loginUse(list, provider, row.account, row.login.runtime);
          return (
            <li
              key={row.key}
              className="flex flex-wrap items-center gap-8 text-13 text-text-2"
            >
              <span className="font-medium text-text">{row.account}</span>
              <span>
                {runtimeNames[row.login.runtime]} ·{" "}
                {loginKindNames[row.login.kind]}
                {use.running.length > 0
                  ? ` · ${String(use.running.length)} running`
                  : ""}
              </span>
              {loginBadges(row.login, use.waiting.length, use.signIn).map(
                (badge) => (
                  <Chip key={badge.text} tone={badge.tone}>
                    {badge.text}
                  </Chip>
                ),
              )}
              {canVerify(row.login) ? (
                <Button
                  size="sm"
                  icon={<ShieldCheck aria-hidden="true" size={14} />}
                  disabled={busy}
                  pending={
                    check.pending?.account === row.account &&
                    check.pending.runtime === row.login.runtime
                  }
                  pendingLabel={`Checking ${row.account}…`}
                  onClick={() => {
                    if (paidCheckText(row.account, row.login) === null) {
                      check.verify(verifyBody(provider, row, false));
                    } else {
                      setAsking(row);
                    }
                  }}
                >
                  {verifyLabel(row.login)}
                </Button>
              ) : null}
            </li>
          );
        })}
      </ul>
      {check.result && check.done ? (
        <p role="status" className="text-13 text-text-2">
          {verifyResult(check.done.account, check.result)}
        </p>
      ) : null}
      {check.failure ? <ErrorNote failure={check.failure} /> : null}
      <Dialog
        open={asking !== null}
        onOpenChange={(open) => {
          if (!open) setAsking(null);
        }}
        title={asking ? `Verify ${asking.account}?` : "Verify the login?"}
        description={askText ?? undefined}
        footer={
          <div className="flex justify-end gap-8">
            <Button
              variant="ghost"
              onClick={() => {
                setAsking(null);
              }}
            >
              Cancel
            </Button>
            <Button
              variant="primary"
              icon={<ShieldCheck aria-hidden="true" size={15} />}
              onClick={() => {
                if (asking) check.verify(verifyBody(provider, asking, true));
                setAsking(null);
              }}
            >
              Run the paid check
            </Button>
          </div>
        }
      />
    </div>
  );
}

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
  const { pending, failure, reconnecting, select } = useAccountSelection(
    slug,
    provider,
    view?.account ?? "",
  );
  const retry = useAccountRetry(slug, provider, view?.account ?? "");
  const retrying = useAccountRetryPending(slug, provider);
  if (!view) return null;
  const summary = switchSummary(view);
  const failed = retryTargets(view);
  const back = switchBackTarget(view);
  const busy = disabled || reconnecting || pending !== undefined || retrying;
  const value = shownValue(view, pending);
  const roles = list.roles.filter(
    (entry) =>
      providerOf(list, entry.runtime, entry.model) === provider &&
      (entry.role !== "main" || list.main_supervised),
  );
  const name = providerName(provider);
  return (
    <div className="flex min-w-0 flex-col gap-6 wrap-anywhere">
      <h3 className="text-15 font-semibold text-text">
        {name}
        {view.runtimes.length
          ? ` · ${view.runtimes.map((runtime) => runtimeNames[runtime]).join(", ")}`
          : ""}
      </h3>
      <Select
        label={`${name} account`}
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
          retrying ||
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
        {roles.length
          ? roles
              .map(
                (entry) =>
                  `${roleName(entry.role)}: ${loginUsed(entry.runtime, view.account)}`,
              )
              .join(", ")
          : "No roles selected"}
      </p>
      <p className="text-13 text-text">{selectedVsRunning(list, view)}</p>
      {summary && view.switch ? (
        <div className="flex flex-col gap-4">
          <p className="text-13 text-text">{summary}</p>
          {view.switch.agents.length ? (
            <ul className="flex flex-col gap-2 text-13 text-text-2">
              {view.switch.agents.map((agent) => (
                <li key={agent.name}>{outcomeLine(agent)}</li>
              ))}
            </ul>
          ) : null}
          <div className="flex flex-wrap gap-8">
            {failed.length ? (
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
            ) : null}
            {back ? (
              <Button
                size="sm"
                icon={<Undo2 aria-hidden="true" size={14} />}
                disabled={busy}
                pending={pending === back}
                pendingLabel={`Switching back to ${back}…`}
                onClick={() => {
                  select(back);
                }}
              >
                Switch back to {back}
              </Button>
            ) : null}
          </div>
        </div>
      ) : null}
      <LoginList
        slug={slug}
        provider={provider}
        list={list}
        rows={loginRows(view)}
        disabled={disabled || reconnecting}
      />
      <span className="sr-only" role="status">
        {pending ? `Selecting ${name} login ${pending}…` : null}
      </span>
      {failure ? <ErrorNote failure={failure} /> : null}
      {retry.failure ? <ErrorNote failure={retry.failure} /> : null}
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
        {providers(workers.data).map((provider) => (
          <AccountChoice
            key={`${slug}:${provider}:${projectAccount(workers.data, provider)?.account ?? ""}`}
            slug={slug}
            provider={provider}
            list={workers.data}
            disabled={disabled}
          />
        ))}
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
