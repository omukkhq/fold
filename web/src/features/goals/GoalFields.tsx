import { X } from "lucide-react";
import {
  Controller,
  useFieldArray,
  useFormContext,
  useWatch,
} from "react-hook-form";
import { Button, IconButton } from "@/components/button/Button";
import {
  Checkbox,
  Select,
  Textarea,
  TextField,
} from "@/components/form/controls";
import { KINDS, OPERATIONS } from "./delegation";
import type { GoalFields } from "./draft";

const KEY_HINT =
  "Start with a letter. Use up to 64 letters, digits, hyphens or underscores.";
const KEY_PATTERN = "[A-Za-z][A-Za-z0-9_\\-]{0,63}";
const SECTION = "flex min-w-0 flex-col gap-12";
const ROW =
  "flex min-w-0 flex-col gap-12 rounded-m p-14 inset-ring inset-ring-line";

function fieldIndex(index: number) {
  return String(index) as `${number}`;
}

function Remove({ label, onRemove }: { label: string; onRemove: () => void }) {
  return (
    <IconButton
      aria-label={`Remove ${label}`}
      onClick={onRemove}
      className="max-sm:size-44"
    >
      <X size={16} aria-hidden="true" />
    </IconButton>
  );
}

function Boundaries({ name }: { name: "constraints" | "exclusions" }) {
  const { control, register } = useFormContext<GoalFields>();
  const { fields, append, remove } = useFieldArray({ control, name });
  const label = name === "constraints" ? "Constraint" : "Exclusion";
  return (
    <section className={SECTION}>
      <h3 className="font-title text-16 font-semibold">{label}s</h3>
      {fields.map((field, index) => {
        const title = `${label} ${String(index + 1)}`;
        return (
          <div
            key={field.id}
            className="grid grid-cols-[minmax(0,1fr)_auto] items-end gap-6"
          >
            <Textarea
              label={title}
              rows={2}
              {...register(`${name}.${fieldIndex(index)}.text`)}
            />
            <Remove
              label={title}
              onRemove={() => {
                remove(index);
              }}
            />
          </div>
        );
      })}
      <Button
        className="self-start max-sm:min-h-44"
        onClick={() => {
          append({ text: "" });
        }}
      >
        Add {label.toLowerCase()}
      </Button>
    </section>
  );
}

function Criteria() {
  const { control, register } = useFormContext<GoalFields>();
  const { fields, append, remove } = useFieldArray({
    control,
    name: "criteria",
  });
  return (
    <section className={SECTION}>
      <h3 className="font-title text-18 font-semibold">Success criteria</h3>
      {fields.map((field, i) => (
        <fieldset key={field.id} className={ROW}>
          <legend className="sr-only">Criterion {i + 1}</legend>
          <div className="flex items-start gap-8">
            <div className="grid min-w-0 flex-1 gap-12 sm:grid-cols-2">
              <TextField
                label="Criterion key"
                required
                pattern={KEY_PATTERN}
                hint={KEY_HINT}
                {...register(`criteria.${fieldIndex(i)}.key`)}
              />
              <Select
                label="Proof"
                {...register(`criteria.${fieldIndex(i)}.proof`)}
              >
                <option value="check">Check</option>
                <option value="flow">Flow</option>
                <option value="human">Human</option>
              </Select>
            </div>
            <Remove
              label={`criterion ${String(i + 1)}`}
              onRemove={() => {
                remove(i);
              }}
            />
          </div>
          <Textarea
            label="Expected result"
            rows={2}
            required
            {...register(`criteria.${fieldIndex(i)}.expect`)}
          />
          <Textarea
            label="Target"
            hint="Where should this be verified?"
            rows={1}
            {...register(`criteria.${fieldIndex(i)}.target`)}
          />
          <Controller
            control={control}
            name={`criteria.${fieldIndex(i)}.required`}
            render={({ field }) => (
              <Checkbox
                label="Required"
                checked={field.value}
                onCheckedChange={field.onChange}
              />
            )}
          />
        </fieldset>
      ))}
      <Button
        className="self-start max-sm:min-h-44"
        onClick={() => {
          append({
            key: "",
            expect: "",
            proof: "check",
            required: true,
            target: "",
          });
        }}
      >
        Add criterion
      </Button>
    </section>
  );
}

/** Keep broken references visible after a rename or removal. Never silently narrow the scope. */
function References({
  label,
  name,
  choices,
}: {
  label: string;
  name: `milestones.${number}.${"criteria" | "needs"}`;
  choices: string[];
}) {
  const { control } = useFormContext<GoalFields>();
  return (
    <Controller
      control={control}
      name={name}
      render={({ field }) => {
        const available = new Set(choices.filter(Boolean));
        const selected = field.value;
        if (!available.size && !selected.length)
          return <p className="text-14 text-text-2">{label}: none available</p>;
        return (
          <fieldset className="flex min-w-0 flex-wrap gap-12 wrap-anywhere">
            <legend className="pb-6 font-title text-13 font-semibold text-text-2">
              {label}
            </legend>
            {Array.from(new Set([...available, ...selected]), (key) => (
              <Checkbox
                key={key}
                label={key}
                checked={selected.includes(key)}
                error={
                  available.has(key)
                    ? undefined
                    : "Missing key. Clear or restore it."
                }
                onCheckedChange={(on) => {
                  field.onChange(
                    on
                      ? [...selected, key]
                      : selected.filter((item) => item !== key),
                  );
                }}
              />
            ))}
          </fieldset>
        );
      }}
    />
  );
}

function Milestones() {
  const { control, register } = useFormContext<GoalFields>();
  const { fields, append, remove } = useFieldArray({
    control,
    name: "milestones",
  });
  const criteria = useWatch({ control, name: "criteria" }).map(
    (row) => row.key,
  );
  const milestones = useWatch({ control, name: "milestones" }).map(
    (row) => row.key,
  );
  return (
    <section className={SECTION}>
      <h3 className="font-title text-18 font-semibold">Milestones</h3>
      <p className="text-14 text-text-2">
        Keep a milestone’s key to preserve its ID across versions.
      </p>
      {fields.map((field, i) => (
        <fieldset key={field.id} className={ROW}>
          <legend className="sr-only">Milestone {i + 1}</legend>
          <div className="grid grid-cols-[minmax(0,1fr)_auto] gap-8">
            <TextField
              label="Milestone key"
              required
              pattern={KEY_PATTERN}
              hint={KEY_HINT}
              {...register(`milestones.${fieldIndex(i)}.key`)}
            />
            <Remove
              label={`milestone ${String(i + 1)}`}
              onRemove={() => {
                remove(i);
              }}
            />
          </div>
          <Textarea
            label="Milestone outcome"
            rows={2}
            required
            {...register(`milestones.${fieldIndex(i)}.outcome`)}
          />
          <References
            label="Criteria"
            name={`milestones.${fieldIndex(i)}.criteria`}
            choices={criteria}
          />
          <References
            label="Prerequisites"
            name={`milestones.${fieldIndex(i)}.needs`}
            choices={milestones.filter((_, n) => n !== i)}
          />
        </fieldset>
      ))}
      <Button
        className="self-start max-sm:min-h-44"
        onClick={() => {
          append({ key: "", outcome: "", criteria: [], needs: [] });
        }}
      >
        Add milestone
      </Button>
    </section>
  );
}

function Choices({
  name,
  label,
  choices,
}: {
  name: "delegation.operations" | "delegation.kinds";
  label: string;
  choices: { value: string; label: string }[];
}) {
  const { control } = useFormContext<GoalFields>();
  return (
    <Controller
      control={control}
      name={name}
      render={({ field }) => {
        const selected: string[] = field.value;
        return (
          <fieldset className="flex min-w-0 flex-wrap gap-12">
            <legend className="pb-6 font-title text-13 font-semibold text-text-2">
              {label}
            </legend>
            {choices.map((choice) => (
              <Checkbox
                key={choice.value}
                label={choice.label}
                checked={selected.includes(choice.value)}
                onCheckedChange={(on) => {
                  field.onChange(
                    on
                      ? [...selected, choice.value]
                      : selected.filter((item) => item !== choice.value),
                  );
                }}
              />
            ))}
          </fieldset>
        );
      }}
    />
  );
}

/** Terms a person grants later, with the approval or on their own; the draft itself grants nothing. */
function DelegationTerms() {
  const { control, register } = useFormContext<GoalFields>();
  const enabled = useWatch({ control, name: "delegation.enabled" });
  return (
    <section className={SECTION}>
      <h3 className="font-title text-18 font-semibold">Delegation</h3>
      <Controller
        control={control}
        name="delegation.enabled"
        render={({ field }) => (
          <Checkbox
            label="Propose bounded planning"
            checked={field.value}
            onCheckedChange={field.onChange}
          />
        )}
      />
      <p className="text-14 text-text-2">
        {enabled
          ? "Once a person grants these exact terms, main publishes the plans and changes they cover without asking. Anything else still needs a decision."
          : "Plan by plan: a person decides each milestone plan."}
      </p>
      {enabled && (
        <div className={ROW}>
          <Choices
            name="delegation.operations"
            label="Operations"
            choices={OPERATIONS}
          />
          <TextField
            label="Areas"
            required
            hint="Area names, separated by commas."
            {...register("delegation.areas")}
          />
          <Choices name="delegation.kinds" label="Task kinds" choices={KINDS} />
          <div className="grid gap-12 sm:grid-cols-2">
            <TextField
              label="Models"
              hint="Separated by commas. Leave empty to permit no model."
              {...register("delegation.models")}
            />
            <TextField
              label="Areas that need a human review mark"
              hint="Separated by commas. Each is also in Areas."
              {...register("delegation.humanReviewAreas")}
            />
          </div>
          <Controller
            control={control}
            name="delegation.allowMainApproves"
            render={({ field }) => (
              <Checkbox
                label="Main may approve a delegated task's proposal"
                checked={field.value}
                onCheckedChange={field.onChange}
              />
            )}
          />
          <div className="grid gap-12 sm:grid-cols-3">
            <TextField
              label="Tasks per revision"
              type="number"
              required
              min={1}
              max={100}
              {...register("delegation.maxTasks")}
            />
            <TextField
              label="Revisions"
              type="number"
              required
              min={1}
              max={1000}
              {...register("delegation.maxRevisions")}
            />
            <TextField
              label="Retries per failure"
              type="number"
              required
              min={0}
              max={20}
              {...register("delegation.maxRetries")}
            />
          </div>
          <TextField
            label="Expires"
            type="datetime-local"
            hint="Leave empty to end it only by a withdrawal or a newer approved version."
            {...register("delegation.expires")}
          />
          <div className="grid gap-12 sm:grid-cols-2">
            <TextField
              label="Providers"
              hint="Provider names as omp gives them, separated by commas. A change that names any other provider goes to a person."
              {...register("delegation.providers")}
            />
            <TextField
              label="Payers"
              hint="Account names, separated by commas. Any other payer goes to a person."
              {...register("delegation.payers")}
            />
            <TextField
              label="Spending ceiling in dollars"
              inputMode="decimal"
              hint="For all delegated changes together. Leave empty so that any spending needs a person."
              {...register("delegation.spendCeiling")}
            />
            <TextField
              label="External resources"
              hint="Separated by commas, such as a hosted service. Any other goes to a person."
              {...register("delegation.externalResources")}
            />
          </div>
        </div>
      )}
    </section>
  );
}

export function DraftFields() {
  const { register } = useFormContext<GoalFields>();
  return (
    <>
      <Textarea label="Outcome" rows={3} required {...register("outcome")} />
      <Textarea label="Rationale" rows={2} {...register("rationale")} />
      <div className="grid gap-16 md:grid-cols-2">
        <Boundaries name="constraints" />
        <Boundaries name="exclusions" />
      </div>
      <Criteria />
      <Milestones />
      <DelegationTerms />
    </>
  );
}
