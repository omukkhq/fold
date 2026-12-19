import { Button } from "@/components/button/Button";
import { Select } from "@/components/form/controls";
import type { WorkerRole } from "@/api/workers";
import { roleRowName } from "./cost";
import {
  type CostFilter,
  type CostFilterOptions,
  isFilteredCost,
} from "./costFilter";

const ALL = "";

/** The Cost tab's filters. Each change goes to the URL, so a reload and a link keep it; a goal, task or agent screen can open the tab with them set. */
export function CostFilters({
  options,
  filter,
  onFilter,
}: {
  options: CostFilterOptions;
  filter: CostFilter;
  onFilter: (next: CostFilter) => void;
}) {
  const choose = (key: keyof CostFilter, value: string) => {
    onFilter({ ...filter, [key]: value === ALL ? undefined : value });
  };
  return (
    <div
      role="group"
      aria-label="Cost filters"
      className="grid grid-cols-1 items-end gap-12 sm:grid-cols-2 lg:grid-cols-[repeat(4,minmax(0,1fr))_auto]"
    >
      <Select
        label="Role"
        value={filter.role ?? ALL}
        onChange={(event) => {
          const role = options.roles.find(
            (entry: WorkerRole) => entry === event.target.value,
          );
          onFilter({ ...filter, role });
        }}
      >
        <option value={ALL}>All roles</option>
        {options.roles.map((role) => (
          <option key={role} value={role}>
            {roleRowName(role)}
          </option>
        ))}
      </Select>
      <Select
        label="Area"
        value={filter.area ?? ALL}
        onChange={(event) => {
          choose("area", event.target.value);
        }}
      >
        <option value={ALL}>All areas</option>
        {options.areas.map((area) => (
          <option key={area} value={area}>
            {area}
          </option>
        ))}
      </Select>
      <Select
        label="Model"
        value={filter.model ?? ALL}
        onChange={(event) => {
          choose("model", event.target.value);
        }}
      >
        <option value={ALL}>All models</option>
        {options.models.map((model) => (
          <option key={model} value={model}>
            {model}
          </option>
        ))}
      </Select>
      <Select
        label="Account"
        value={filter.account ?? ALL}
        onChange={(event) => {
          choose("account", event.target.value);
        }}
      >
        <option value={ALL}>All accounts</option>
        {options.accounts.map((account) => (
          <option key={account} value={account}>
            {account}
          </option>
        ))}
      </Select>
      {isFilteredCost(filter) ? (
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
