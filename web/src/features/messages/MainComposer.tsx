import {
  skipToken,
  useMutation,
  useQuery,
  useQueryClient,
} from "@tanstack/react-query";
import { useState } from "react";
import { apiErrorCode } from "@/api/errors";
import { keys } from "@/api/keys";
import {
  mainStatusQuery,
  sendMainMessage,
  type MainMessageRequest,
  type MainStatus,
  type MessageView,
  type ThreadView,
} from "@/api/messages";
import { sessionQuery } from "@/api/queries";
import { HrefLink } from "@/app/HrefLink";
import { Button } from "@/components/button/Button";
import { failureText } from "@/format/failure";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { PersonName } from "@/people/PersonName";
import { projectPath } from "@/routes/paths";
import { replySchema } from "./compose";
import { ReplyBox } from "./ReplyBox";

interface ComposerProps {
  slug: string;
  thread: ThreadView | null;
  boxRef?: (element: HTMLTextAreaElement | null) => void;
  onSent: (receipt: MessageView) => void;
  hint?: string | null;
}

const STATE: Record<MainStatus["state"], string> = {
  unavailable: "Main unavailable",
  saved: "Messages are saved before main starts",
  running: "Main is running",
  queued: "Queued for main",
  paused: "Waiting for project resume",
  stopped: "Main stopped",
  failed: "Main failed",
};

/** Project-wide status is distinct from a particular message's durable receipt. */
export function MainComposer(props: ComposerProps) {
  const { slug, thread } = props;
  const session = useQuery(sessionQuery());
  const human = session.data?.authenticated ? session.data.human : null;
  const status = useQuery({ ...mainStatusQuery(slug), enabled: !!human });
  const main = status.data;
  const recovery = main?.state === "stopped" || main?.state === "failed";
  const available = main && !status.isError && main.state !== "unavailable";
  return (
    <div className="flex shrink-0 flex-col gap-6">
      <div className="flex flex-wrap items-center gap-x-8 gap-y-4 px-16 text-14 text-text-2 lg:px-28">
        {session.isPending ? (
          <p role="status">Checking sign-in…</p>
        ) : !human ? (
          <p>Sign in with a human name to message main.</p>
        ) : status.isError ? (
          <>
            <p role="alert">Could not check whether main is available.</p>
            <Button size="sm" onClick={() => void status.refetch()}>
              Retry status
            </Button>
          </>
        ) : !main ? (
          <p role="status">Checking main…</p>
        ) : (
          <>
            <p role="status" className="wrap-anywhere">
              {main.agent ? (
                <>
                  <PersonName name={main.agent} /> ·{" "}
                </>
              ) : null}
              {STATE[main.state]}
              {main.pending > 0
                ? ` · ${String(main.pending)} pending in this project`
                : null}
              {main.reason ? ` · ${main.reason}` : null}
            </p>
            {recovery ? (
              <HrefLink
                href={projectPath(slug, "agents")}
                className={cn("text-accent underline", focusRing)}
              >
                Start a new session in Agents
              </HrefLink>
            ) : null}
            {main.state === "unavailable" ? (
              <p>Use task feedback or contact the person running main.</p>
            ) : null}
          </>
        )}
      </div>
      {human && available ? (
        <MainDraft
          key={JSON.stringify([slug, human, thread?.id])}
          {...props}
          human={human}
        />
      ) : null}
    </div>
  );
}

interface Draft {
  text: string;
  request?: MainMessageRequest;
  pending?: boolean;
  failure?: string;
  saved?: string;
}

function sendFailure(error: unknown): string {
  switch (apiErrorCode(error)) {
    case null:
    case "daemon_unavailable":
    case "internal_error":
      return "Save not confirmed. Retry unchanged to recover the original receipt.";
    case "main_message_conflict":
      return "This send key belongs to a different message. Check the thread before editing and sending a new message.";
    case "main_unavailable":
      return "Main unavailable. Your draft is still here.";
    case "auth_required":
      return "Sign in again as the person who wrote this message.";
    default:
      return failureText(error);
  }
}

const EMPTY_DRAFT: Draft = { text: "" };

/** Keep drafts, including an uncertain write's key, in this session's cache. A live list refresh never picks a new parent for a retry. */
function MainDraft({
  slug,
  human,
  thread,
  boxRef,
  onSent,
  hint,
}: ComposerProps & { human: string }) {
  const client = useQueryClient();
  const key = keys.mainDraft(slug, human, thread?.id ?? null);
  const { data: draft = EMPTY_DRAFT } = useQuery<Draft>({
    queryKey: key,
    queryFn: skipToken,
    gcTime: Infinity,
  });
  // Controlled inputs need the new text synchronously, before query observers run.
  const [edit, setEdit] = useState<{ text: string; saved?: string }>();
  const text = edit && edit.saved === draft.saved ? edit.text : draft.text;
  const [invalid, setInvalid] = useState<string | null>(null);
  const send = useMutation({
    mutationKey: key,
    retry: false,
    networkMode: "always",
    mutationFn: (body: MainMessageRequest) => sendMainMessage(slug, body),
    onSuccess: (receipt) => {
      client.setQueryData<Draft>(key, { text: "", saved: receipt.id });
      void client.invalidateQueries({ queryKey: keys.messages(slug) });
    },
    onError: (error) => {
      client.setQueryData<Draft>(
        key,
        (previous) =>
          previous && {
            ...previous,
            pending: false,
            failure: sendFailure(error),
          },
      );
      if (apiErrorCode(error) === "auth_required") {
        void client.invalidateQueries({ queryKey: keys.session() });
      } else if (apiErrorCode(error) === "main_unavailable") {
        void client.invalidateQueries({ queryKey: keys.mainStatus(slug) });
      }
    },
  });

  function submit() {
    const session = client.getQueryData(sessionQuery().queryKey);
    if (
      !session?.authenticated ||
      session.human !== human ||
      client.getQueryData<Draft>(key)?.pending
    )
      return;
    const parsed = replySchema.safeParse({ body: text });
    if (!parsed.success) {
      setInvalid(parsed.error.issues[0]?.message ?? null);
      return;
    }
    const body = text.trim();
    const request =
      draft.request?.body === body
        ? draft.request
        : {
            body,
            expected_human: human,
            submission_id: crypto.getRandomValues(new Uint32Array(4)).join("-"),
            reply_to: thread?.id,
          };
    client.setQueryData<Draft>(key, {
      text,
      request,
      pending: true,
      saved: draft.saved,
    });
    // A receipt still updates the cache after navigation, but never changes another pane.
    send.mutate(request, { onSuccess: onSent });
  }

  return (
    <ReplyBox
      slug={slug}
      label={thread === null ? "Message main" : "Reply to main"}
      placeholder={thread === null ? "Write to main…" : "Reply to main…"}
      about={
        thread === null ? (
          "New project thread"
        ) : (
          <>
            Reply in {thread.id}
            {draft.saved &&
            !thread.messages.some((m) => m.id === draft.saved) ? (
              <span role="status">Saved {draft.saved}</span>
            ) : null}
          </>
        )
      }
      value={text}
      boxRef={boxRef}
      onValueChange={(value) => {
        setEdit({ text: value, saved: draft.saved });
        setInvalid(null);
        client.setQueryData<Draft>(key, {
          ...draft,
          text: value,
          failure: undefined,
        });
      }}
      pending={draft.pending === true}
      answering={null}
      hint={hint ?? "Shared with the project. Messages do not approve plans."}
      invalid={invalid}
      failure={draft.failure ?? null}
      onSubmit={(event) => {
        event.preventDefault();
        submit();
      }}
    />
  );
}
