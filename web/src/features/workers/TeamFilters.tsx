import { X } from "lucide-react";
import { Button } from "@/components/button/Button";
import { Select } from "@/components/form/controls";
import {
  SEGMENT_LIST,
  segmentClasses,
} from "@/components/segments/segmentStyles";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import type { TeamFilter } from "./search";

const ALL = "";

const STATES = [
  { label: "All agents", waiting: false },
  { label: "Waiting only", waiting: true },
] as const;

/** The Team tab's filters: the account of the latest launch, the agents that wait, and one agent that a link opened. Each change goes to the URL, so a reload keeps it. */
export function TeamFilters({
  accounts,
  filter,
  onFilter,
}: {
  /** The accounts the rows' latest launches ran on. */
  accounts: readonly string[];
  filter: TeamFilter;
  onFilter: (next: TeamFilter) => void;
}) {
  const options =
    filter.account === undefined || accounts.includes(filter.account)
      ? accounts
      : [...accounts, filter.account];
  const filtered =
    filter.account !== undefined ||
    filter.waiting !== undefined ||
    filter.agent !== undefined;
  return (
    <div
      role="group"
      aria-label="Team filters"
      className="flex flex-wrap items-end gap-12"
    >
      <Select
        label="Account"
        value={filter.account ?? ALL}
        onChange={(event) => {
          const value = event.target.value;
          onFilter({ ...filter, account: value === ALL ? undefined : value });
        }}
        className="min-w-0"
      >
        <option value={ALL}>All accounts</option>
        {options.map((account) => (
          <option key={account} value={account}>
            {account}
          </option>
        ))}
      </Select>
      <div role="group" aria-label="State" className={SEGMENT_LIST}>
        {STATES.map((state) => (
          <button
            key={state.label}
            type="button"
            aria-pressed={(filter.waiting ?? false) === state.waiting}
            onClick={() => {
              onFilter({
                ...filter,
                waiting: state.waiting ? true : undefined,
              });
            }}
            className={cn(
              segmentClasses((filter.waiting ?? false) === state.waiting),
              focusRing,
            )}
          >
            {state.label}
          </button>
        ))}
      </div>
      {filter.agent === undefined ? null : (
        <Button
          icon={<X aria-hidden="true" size={16} />}
          aria-label={`Show every agent, not only ${filter.agent}`}
          onClick={() => {
            onFilter({ ...filter, agent: undefined });
          }}
        >
          Only {filter.agent}
        </Button>
      )}
      {filtered ? (
        <Button
          variant="ghost"
          onClick={() => {
            onFilter({});
          }}
        >
          Clear filters
        </Button>
      ) : null}
    </div>
  );
}
