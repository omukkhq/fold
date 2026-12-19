import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { BookOpen, RefreshCw } from "lucide-react";
import { useState } from "react";
import { apiErrorCode } from "@/api/errors";
import { keys } from "@/api/keys";
import {
  type KnowledgeAction,
  type KnowledgeEntry,
  correctKnowledge,
  decideKnowledge,
  knowledgeQuery,
} from "@/api/knowledge";
import { sessionQuery } from "@/api/queries";
import { HrefLink } from "@/app/HrefLink";
import { Chip, Count } from "@/components/badge/Chip";
import { Button } from "@/components/button/Button";
import { Card } from "@/components/card/Card";
import { TextField, Textarea } from "@/components/form/controls";
import { Id } from "@/components/id/Id";
import { Markdown } from "@/components/text/Markdown";
import { EmptyPanel } from "@/components/states/EmptyPanel";
import { FailurePanel } from "@/components/states/FailurePanel";
import { Skeleton } from "@/components/states/Skeleton";
import { projectPath } from "@/routes/paths";
import {
  STATUS_TEXT,
  VIEWS,
  actionLabel,
  actionsOf,
  correctionBody,
  correctionFailure,
  countOf,
  decisionFailure,
  entriesOf,
  historyLines,
  kindText,
  originText,
  parseEntryId,
  scopeText,
} from "./knowledgeModel";

/** A person's corrected text of an entry, which a new entry of the same kind, scope and sources holds, verified by that person; the old entry ends as superseded. The form keeps its text until the daemon answers. */
function CorrectionForm({
  slug,
  entry,
  onDone,
}: {
  slug: string;
  entry: KnowledgeEntry;
  onDone: () => void;
}) {
  const client = useQueryClient();
  const [title, setTitle] = useState(entry.title);
  const [text, setText] = useState(entry.body);
  const [reason, setReason] = useState("");
  const body = correctionBody(title, text, reason);
  const correct = useMutation({
    mutationFn: () =>
      body === null
        ? Promise.reject(new Error("blank correction"))
        : correctKnowledge(slug, entry.id, body),
    onSuccess: onDone,
    onSettled: () =>
      client.invalidateQueries({ queryKey: keys.knowledge(slug) }),
  });
  return (
    <form
      aria-label={`Correct ${entry.id}`}
      className="flex flex-col gap-8"
      onSubmit={(event) => {
        event.preventDefault();
        correct.mutate();
      }}
    >
      <TextField
        label="Title"
        value={title}
        disabled={correct.isPending}
        onChange={(event) => {
          setTitle(event.target.value);
        }}
      />
      <Textarea
        label="Text"
        value={text}
        disabled={correct.isPending}
        onChange={(event) => {
          setText(event.target.value);
        }}
      />
      <TextField
        label="Why"
        hint="Optional. Kept with the old entry."
        value={reason}
        disabled={correct.isPending}
        onChange={(event) => {
          setReason(event.target.value);
        }}
      />
      <div className="flex flex-wrap gap-8">
        <Button
          type="submit"
          size="sm"
          variant="primary"
          disabled={correct.isPending || body === null}
          pending={correct.isPending}
          pendingLabel="Saving the correction…"
        >
          Save the correction
        </Button>
        <Button
          type="button"
          size="sm"
          variant="quiet"
          disabled={correct.isPending}
          onClick={onDone}
        >
          Cancel
        </Button>
      </div>
      {correct.isError ? (
        <p role="alert" className="text-14 text-bad">
          {correctionFailure(apiErrorCode(correct.error))}
        </p>
      ) : null}
    </form>
  );
}

/** The buttons keep the saved status until the daemon answers, so a decision never looks taken before it is. */
function EntryCard({
  slug,
  entry,
  canWrite,
}: {
  slug: string;
  entry: KnowledgeEntry;
  canWrite: boolean;
}) {
  const client = useQueryClient();
  const [reason, setReason] = useState("");
  const [replacement, setReplacement] = useState("");
  const [correcting, setCorrecting] = useState(false);
  const decide = useMutation({
    mutationFn: (action: KnowledgeAction) =>
      decideKnowledge(slug, entry.id, {
        action,
        superseded_by:
          action === "supersede" ? parseEntryId(replacement) : null,
        reason: reason.trim() ? reason.trim() : null,
      }),
    onSuccess: () => {
      setReason("");
      setReplacement("");
    },
    onSettled: () =>
      client.invalidateQueries({ queryKey: keys.knowledge(slug) }),
  });
  const actions = actionsOf(entry);
  const replacing = parseEntryId(replacement);
  const lines = historyLines(entry);
  return (
    <Card className="flex flex-col gap-8">
      <p className="flex flex-wrap items-baseline gap-x-8 gap-y-4 text-15 font-semibold text-text">
        <Id>{entry.id}</Id>
        <span className="min-w-0 wrap-anywhere">{entry.title}</span>
      </p>
      <p className="flex flex-wrap items-center gap-8 text-13 text-text-2">
        <Chip tone={entry.status === "unverified" ? "warn" : "neutral"}>
          {kindText(entry)}
        </Chip>
        <span>{STATUS_TEXT[entry.status]}</span>
        <span>{scopeText(entry)}</span>
      </p>
      <Markdown size={14}>{entry.body}</Markdown>
      {entry.evidence ? (
        <p className="text-14 text-text-2 wrap-anywhere">
          Evidence: {entry.evidence}
        </p>
      ) : null}
      <p className="text-13 text-text-2 wrap-anywhere">{originText(entry)}</p>
      {entry.supersedes.length ? (
        <p className="text-13 text-text-2">
          Replaces {entry.supersedes.join(", ")}
        </p>
      ) : null}
      {lines.length ? (
        <ul className="flex flex-col gap-2 text-13 text-text-2">
          {lines.map((line, index) => (
            <li key={index}>{line}</li>
          ))}
        </ul>
      ) : null}
      {canWrite && actions.length ? (
        <div className="flex flex-col gap-8">
          <div className="grid grid-cols-1 gap-8 sm:grid-cols-2">
            <TextField
              label="Reason"
              hint="Optional. Agents read it with the entry."
              value={reason}
              disabled={decide.isPending}
              onChange={(event) => {
                setReason(event.target.value);
              }}
            />
            <TextField
              label="Replaced by"
              hint="For Supersede: the newer entry, such as K-7."
              value={replacement}
              disabled={decide.isPending}
              spellCheck={false}
              autoComplete="off"
              onChange={(event) => {
                setReplacement(event.target.value);
              }}
            />
          </div>
          <div className="flex flex-wrap gap-8">
            {actions.map((action) => (
              <Button
                key={action}
                size="sm"
                variant={action === "verify" ? "primary" : "quiet"}
                disabled={
                  decide.isPending ||
                  (action === "supersede" && replacing === null)
                }
                pending={decide.isPending && decide.variables === action}
                pendingLabel="Saving the decision…"
                onClick={() => {
                  decide.mutate(action);
                }}
              >
                {actionLabel(entry, action)}
              </Button>
            ))}
            {correcting ? null : (
              <Button
                size="sm"
                variant="quiet"
                disabled={decide.isPending}
                onClick={() => {
                  setCorrecting(true);
                }}
              >
                Correct
              </Button>
            )}
          </div>
          {correcting ? (
            <CorrectionForm
              slug={slug}
              entry={entry}
              onDone={() => {
                setCorrecting(false);
              }}
            />
          ) : null}
          {decide.isError ? (
            <p role="alert" className="text-14 text-bad">
              {decisionFailure(apiErrorCode(decide.error))}
            </p>
          ) : null}
        </div>
      ) : null}
    </Card>
  );
}

/** The project's knowledge: what agents recorded and the rules they proposed. Only a person decides an entry; a proposed rule binds no agent until a person makes it a rule. */
export function KnowledgeScreen({ slug }: { slug: string }) {
  const query = useQuery(knowledgeQuery(slug));
  const session = useQuery(sessionQuery());
  const canWrite = !session.isError && (session.data?.human ?? null) !== null;
  const list = query.data;
  return (
    <div className="px-16 pt-20 pb-24 md:px-24">
      <div className="mx-auto flex w-content max-w-full flex-col gap-16">
        <div className="flex flex-col gap-4">
          <h1 className="font-title text-24 leading-tight font-semibold text-text md:text-28">
            Knowledge
          </h1>
          <p className="max-w-measure text-15 text-text-2">
            Lessons the agents recorded from their work and project rules they
            proposed, each with its source. Agents follow a rule only after you
            make it one, and an entry you supersede or retire stays here with
            its history.
          </p>
          <HrefLink
            href={projectPath(slug, "requests")}
            className="text-14 text-text underline underline-offset-2"
          >
            Back to Requests
          </HrefLink>
          {canWrite ? null : (
            <p className="max-w-measure text-15 text-text-2">
              Sign in as a person to decide entries.
            </p>
          )}
        </div>
        {query.isError ? (
          <FailurePanel
            title="Could not load the knowledge"
            text="The daemon answered with an error. Nothing is lost; try again."
            code={apiErrorCode(query.error)}
            action={
              <Button
                icon={<RefreshCw aria-hidden="true" size={16} />}
                pending={query.isFetching}
                pendingLabel="Loading the knowledge…"
                onClick={() => void query.refetch()}
              >
                Try again
              </Button>
            }
          />
        ) : !list ? (
          <Skeleton />
        ) : list.entries.length === 0 ? (
          <EmptyPanel icon={BookOpen} title="No knowledge yet">
            Agents record observations and propose rules with their sources as
            they work. They show here for you to verify.
          </EmptyPanel>
        ) : (
          VIEWS.map((view) => {
            const shown = entriesOf(list.entries, view.key);
            return (
              <section
                key={view.key}
                aria-label={view.label}
                className="flex flex-col gap-8"
              >
                <h2 className="flex items-center gap-8 text-16 leading-tight font-semibold text-text">
                  {view.label}
                  <Count
                    value={countOf(list.entries, view.key)}
                    label={`${view.label}: entries`}
                    tone={view.key === "waiting" ? "warn" : "accent"}
                  />
                </h2>
                {shown.length ? (
                  <ul className="flex flex-col gap-12">
                    {shown.map((entry) => (
                      <li key={entry.id}>
                        <EntryCard
                          slug={slug}
                          entry={entry}
                          canWrite={canWrite}
                        />
                      </li>
                    ))}
                  </ul>
                ) : (
                  <p className="text-14 text-text-2">None.</p>
                )}
              </section>
            );
          })
        )}
      </div>
    </div>
  );
}
