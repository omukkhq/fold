import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { goalQuery, type GoalVersion } from "@/api/goals";
import { Button } from "@/components/button/Button";
import { Card } from "@/components/card/Card";
import { TextField } from "@/components/form/controls";
import { Skeleton } from "@/components/states/Skeleton";
import { formatDateTime } from "@/format/time";
import { delegationChanges } from "./delegation";
import { GoalLoadState } from "./presentation";

interface Change {
  name: string;
  before: string | undefined;
  after: string | undefined;
}

/** Pair rows by stable key so that moving or deleting a row never looks like rewriting its neighbours. */
function changes(previous: GoalVersion, current: GoalVersion) {
  const result: Change[] = [];
  function field(name: string, before?: string, after?: string) {
    if (before !== after) result.push({ name, before, after });
  }
  function keyed<T extends { key: string }>(
    label: string,
    from: T[],
    to: T[],
    compare: (key: string, before?: T, after?: T) => void,
  ) {
    const old = new Map(from.map((item) => [item.key, item]));
    field(
      label,
      Array.from(old.keys()).join(", "),
      to.map((item) => item.key).join(", "),
    );
    for (const item of to) {
      compare(item.key, old.get(item.key), item);
      old.delete(item.key);
    }
    for (const [key, item] of old) compare(key, item);
  }
  const from = previous.draft;
  const to = current.draft;
  field("Outcome", from.outcome, to.outcome);
  field("Rationale", from.rationale, to.rationale);
  for (const part of ["constraints", "exclusions"] as const) {
    const count = Math.max(from[part].length, to[part].length);
    for (let i = 0; i < count; i++) {
      field(
        `${part === "constraints" ? "Constraint" : "Exclusion"} ${String(i + 1)}`,
        from[part][i],
        to[part][i],
      );
    }
  }
  keyed("Criteria", from.criteria, to.criteria, (key, a, b) => {
    const name = `Criterion ${key}`;
    field(`${name} · Expected result`, a?.expect, b?.expect);
    field(
      `${name} · Requirement`,
      a && (a.required ? "Required" : "Optional"),
      b && (b.required ? "Required" : "Optional"),
    );
    field(`${name} · Proof`, a?.proof, b?.proof);
    field(`${name} · Target`, a?.target, b?.target);
  });
  keyed("Milestones", from.milestones, to.milestones, (key, a, b) => {
    const name = `Milestone ${key}`;
    field(
      `${name} · ID`,
      a && previous.milestone_ids[key],
      b && current.milestone_ids[key],
    );
    field(`${name} · Outcome`, a?.outcome, b?.outcome);
    field(`${name} · Criteria`, a?.criteria.join(", "), b?.criteria.join(", "));
    field(`${name} · Prerequisites`, a?.needs.join(", "), b?.needs.join(", "));
  });
  for (const row of delegationChanges(
    from.delegation,
    to.delegation,
    formatDateTime,
  ))
    result.push(row);
  return result;
}

function Comparison({ slug, value }: { slug: string; value: GoalVersion }) {
  const { goal, version, review } = value.summary;
  const active = review.active_version;
  const [base, setBase] = useState(
    active !== null && active < version ? active : version - 1,
  );
  const read = useQuery(goalQuery(slug, goal, base));
  const rows = read.data && changes(read.data, value);
  return (
    <Card role="region" aria-label="Version comparison">
      <h2 className="font-title text-16 font-semibold">
        Changes from v{base} to v{version}
      </h2>
      {version > 2 && (
        <form
          className="flex flex-wrap items-end gap-8"
          onSubmit={(event) => {
            event.preventDefault();
            setBase(Number(new FormData(event.currentTarget).get("base")));
          }}
        >
          <TextField
            name="base"
            label="Compare with version"
            type="number"
            required
            min={1}
            max={version - 1}
            defaultValue={base}
          />
          <Button type="submit">Compare</Button>
        </form>
      )}
      <GoalLoadState read={read} />
      {read.isPending && <Skeleton />}
      {rows?.length === 0 && <p>No changes to the goal content.</p>}
      {rows?.map(({ name, before, after }) => (
        <div key={name} className="space-y-4 text-14">
          <h3 className="font-semibold">{name}</h3>
          {before !== undefined && (
            <p className="rounded-s bg-bad-soft px-8 py-4 whitespace-pre-wrap">
              <strong>v{base} − </strong>
              {before || "(empty)"}
            </p>
          )}
          {after !== undefined && (
            <p className="rounded-s bg-ok-soft px-8 py-4 whitespace-pre-wrap">
              <strong>v{version} + </strong>
              {after || "(empty)"}
            </p>
          )}
        </div>
      ))}
    </Card>
  );
}

export function GoalDiff({
  slug,
  value,
}: {
  slug: string;
  value: GoalVersion;
}) {
  const { review } = value.summary;
  const [open, setOpen] = useState(
    review.submitted_at !== null && !review.decision,
  );
  return (
    <div className="flex flex-col gap-8">
      <Button
        className="self-start"
        aria-expanded={open}
        onClick={() => {
          setOpen(!open);
        }}
      >
        {open ? "Hide comparison" : "Compare versions"}
      </Button>
      {open && <Comparison slug={slug} value={value} />}
    </div>
  );
}
