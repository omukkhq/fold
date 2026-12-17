import { useQuery } from "@tanstack/react-query";
import { RefreshCw } from "lucide-react";
import { apiErrorCode } from "@/api/errors";
import { workersQuery } from "@/api/queries";
import { Button } from "@/components/button/Button";
import { FieldHintClass, SENTENCE_HINT } from "@/components/form/Field";
import { Select } from "@/components/form/controls";
import { FailurePanel } from "@/components/states/FailurePanel";
import { Skeleton } from "@/components/states/Skeleton";
import { ErrorNote } from "../workers/parts";
import {
  accountFailure,
  accountHint,
  accountOptions,
  projectAccount,
  shownValue,
} from "./accountModel";
import { useAccountSelection } from "./useAccountSelection";

/** The Claude account of the project's workers: a choice saves at once and stays pending until the daemon answers and the list is read again. */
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
  const { pending, failure, reconnecting, select } = useAccountSelection(slug);
  if (workers.isPending) return <Skeleton />;
  const view = workers.data && projectAccount(workers.data);
  if (workers.isError || !view) {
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
  const value = shownValue(view, pending);
  return (
    <div className={className}>
      <FieldHintClass value={SENTENCE_HINT}>
        <Select
          label="Account"
          hint={
            reconnecting && pending === undefined
              ? "Live updates paused. Check the selection after reconnecting."
              : accountHint(view, pending !== undefined)
          }
          value={value}
          disabled={
            !canWrite ||
            reconnecting ||
            workers.isFetching ||
            workers.isStale ||
            pending !== undefined
          }
          onChange={(event) => {
            select(event.target.value);
          }}
        >
          {accountOptions(view, value).map((option) => (
            <option key={option.value} value={option.value}>
              {option.label}
            </option>
          ))}
        </Select>
      </FieldHintClass>
      <Button
        size="sm"
        icon={<RefreshCw aria-hidden="true" size={14} />}
        onClick={() => void workers.refetch()}
        disabled={pending !== undefined}
        pending={workers.isFetching}
        pendingLabel="Refreshing accounts…"
      >
        Refresh accounts
      </Button>
      {failure ? <ErrorNote failure={failure} /> : null}
    </div>
  );
}
