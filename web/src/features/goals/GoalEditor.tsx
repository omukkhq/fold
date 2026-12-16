import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useRouter } from "@tanstack/react-router";
import { Pencil, Plus } from "lucide-react";
import { useId, useState } from "react";
import { FormProvider, useForm } from "react-hook-form";
import { apiErrorCode } from "@/api/errors";
import { draftGoal, type DraftGoal, type GoalVersion } from "@/api/goals";
import { keys } from "@/api/keys";
import { sessionQuery } from "@/api/queries";
import { HrefLink } from "@/app/HrefLink";
import { Button } from "@/components/button/Button";
import { Dialog } from "@/components/overlay/Dialog";
import { dialogActions } from "@/components/overlay/dialogStyles";
import { FailurePanel } from "@/components/states/FailurePanel";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { PersonName } from "@/people/PersonName";
import { humanActor } from "@/people/names";
import { goalPath } from "@/routes/paths";
import {
  changedParts,
  fieldsOf,
  saveFailure,
  submission,
  unconfirmed,
  type GoalFields,
} from "./draft";
import { DraftFields } from "./GoalFields";

interface EditorProps {
  slug: string;
  latest?: GoalVersion;
}

export function GoalEditor(props: EditorProps) {
  const session = useQuery(sessionQuery());
  const human = session.data?.human;
  if (!human)
    return (
      <p className="text-14 text-text-2">
        Sign in with a human name to save a goal.
      </p>
    );
  // Remount on identity change: neither edits nor a pending receipt belong to the next person.
  return <Editor {...props} key={human} human={human} />;
}

/** An open editor holds the author and version the person saw, not whatever a refresh brings back. */
function Editor({ slug, latest, human }: EditorProps & { human: string }) {
  const router = useRouter();
  const client = useQueryClient();
  const [open, setOpen] = useState(false);
  const [base, setBase] = useState<GoalVersion>();
  const id = useId();
  const form = useForm<GoalFields>();
  const goal = base?.summary.goal;
  const version = base?.summary.version ?? 0;
  const save = useMutation({
    // A paused online-only mutation would lock the dialog until connectivity returns.
    networkMode: "always",
    mutationFn: (body: DraftGoal) => draftGoal(slug, goal, body),
    onSuccess: (saved) => {
      const { goal, version } = saved.summary;
      client.setQueryData(keys.goalVersion(slug, goal, version), saved);
      // A receipt can predate the latest version. Do not put an old answer over a newer draft.
      client.setQueryData<GoalVersion>(keys.goal(slug, goal), (current) =>
        current && current.summary.version > version ? current : saved,
      );
      void client.invalidateQueries({ queryKey: keys.goal(slug, goal) });
      void client.invalidateQueries({ queryKey: keys.goals(slug) });
      void client.invalidateQueries({ queryKey: keys.milestones(slug) });
    },
    onError: (error) => {
      if (apiErrorCode(error) === "auth_required") {
        void client.invalidateQueries({ queryKey: keys.session() });
      } else if (goal && apiErrorCode(error) === "goal_version_stale") {
        void client.invalidateQueries({ queryKey: keys.goal(slug, goal) });
      }
    },
  });

  const uncertain = save.isError && unconfirmed(save.error);
  const newer = base && latest && latest.summary.version > version;
  const stale =
    !uncertain && (newer || apiErrorCode(save.error) === "goal_version_stale");
  const submit = form.handleSubmit((fields) => {
    if (
      save.isPending ||
      stale ||
      client.getQueryData(sessionQuery().queryKey)?.human !== human
    )
      return;
    const body =
      save.isError && uncertain
        ? save.variables
        : submission(fields, version, human, save.variables);
    save.mutate(body, {
      onSuccess: (saved) => {
        setOpen(false);
        if (!goal)
          void router.navigate({ href: goalPath(slug, saved.summary.goal) });
      },
    });
  });

  const label = latest ? "Revise goal" : "New goal";
  const Icon = latest ? Pencil : Plus;
  return (
    <Dialog
      wide
      open={open}
      onOpenChange={(next) => {
        if (save.isPending) return;
        if (next) {
          setBase(latest);
          form.reset(fieldsOf(latest?.draft));
          save.reset();
        }
        setOpen(next);
      }}
      trigger={
        <Button
          icon={<Icon size={16} aria-hidden="true" />}
          className="max-sm:min-h-44 max-sm:w-full"
        >
          {label}
        </Button>
      }
      title={goal ? `Revise ${goal} from v${String(version)}` : label}
      description="Plan by plan. Saving a draft does not approve work or create tasks."
      footer={
        <div className="flex flex-col gap-10">
          {stale ? (
            <div
              role="alert"
              className="rounded-m bg-warn-soft p-12 text-14 wrap-anywhere text-text"
            >
              <strong>Newer draft available.</strong> Your edits are still here.
              Review the latest draft before revising it.{" "}
              {newer ? (
                <>
                  {changedParts(base.draft, latest.draft)}{" "}
                  <HrefLink
                    href={goalPath(
                      slug,
                      latest.summary.goal,
                      latest.summary.version,
                    )}
                    target="_blank"
                    rel="noopener"
                    className={cn("text-accent underline", focusRing)}
                  >
                    Review v{latest.summary.version} in a new tab
                  </HrefLink>
                </>
              ) : null}
            </div>
          ) : save.isError ? (
            <FailurePanel
              title={uncertain ? "Save not confirmed" : "Could not save draft"}
              code={apiErrorCode(save.error)}
              text={saveFailure(save.error)}
            />
          ) : null}
          <div className={dialogActions}>
            <Button
              disabled={save.isPending}
              onClick={() => {
                setOpen(false);
              }}
            >
              {stale ? "Discard edits" : "Cancel"}
            </Button>
            {!stale ? (
              <Button
                form={id}
                type="submit"
                variant="primary"
                pending={save.isPending}
                pendingLabel="Saving draft…"
              >
                {uncertain ? "Retry save" : "Save draft"}
              </Button>
            ) : null}
          </div>
        </div>
      }
    >
      <p className="text-14 text-text-2">
        Owner: <PersonName name={base?.summary.owner ?? humanActor(human)} />
      </p>
      <FormProvider {...form}>
        <form id={id} onSubmit={(event) => void submit(event)}>
          <fieldset
            disabled={save.isPending || uncertain}
            className="flex min-w-0 flex-col gap-16"
          >
            <DraftFields />
          </fieldset>
        </form>
      </FormProvider>
    </Dialog>
  );
}
