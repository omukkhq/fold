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

/** The Cost tab's filters. Each change goes to the URL, so a reload and a link keep it. */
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
      className="grid grid-cols-1 items-end gap-12 sm:grid-cols-2 lg:grid-cols-3"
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
      <Select
        label="Goal"
        value={filter.goal ?? ALL}
        onChange={(event) => {
          choose("goal", event.target.value);
        }}
      >
        <option value={ALL}>All goals</option>
        {options.goals.map((goal) => (
          <option key={goal} value={goal}>
            {goal}
          </option>
        ))}
      </Select>
      <Select
        label="Task"
        value={filter.task ?? ALL}
        onChange={(event) => {
          choose("task", event.target.value);
        }}
      >
        <option value={ALL}>All tasks</option>
        {options.tasks.map((task) => (
          <option key={task.value} value={task.value}>
            {task.label}
          </option>
        ))}
      </Select>
      {isFilteredCost(filter) ? (
        <Button
          variant="ghost"
          className="justify-self-start"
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
