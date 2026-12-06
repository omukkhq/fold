import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Undo2 } from "lucide-react";
import { useEffect, useRef } from "react";
import { reopenAsk, type MessageAsk } from "@/api/messages";
import { Button } from "@/components/button/Button";
import { answeredKeys } from "./answered";
import { canReopen, relayedNote, reopenFailureText } from "./askRelay";

/** The write stays pending until the reads that show the ask are read again, also after a refusal such as `ask_still_open`, whose reads are stale. */
function useReopen(slug: string, ask: string) {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: async () => {
      try {
        return await reopenAsk(slug, ask);
      } finally {
        await Promise.all(
          answeredKeys(slug, { ask }).map((queryKey) =>
            queryClient.invalidateQueries({ queryKey }),
          ),
        );
      }
    },
  });
}

/** Under an answered or closed ask: who relayed the answer with the user's words, and Reopen where the daemon says the reader may. */
export function AskStatus({
  slug,
  id,
  ask,
}: {
  slug: string;
  id: string;
  ask: MessageAsk | null;
}) {
  const reopen = useReopen(slug, id);
  const note = relayedNote(ask);
  const offer = canReopen(ask);
  // A refusal such as `ask_still_open` shows under the ask that waits again, and goes once the ask has an answer again.
  const state = ask?.state ?? null;
  const resetReopen = reopen.reset;
  const waited = useRef(false);
  useEffect(() => {
    if (state === "open") {
      waited.current = true;
    } else if (waited.current) {
      waited.current = false;
      resetReopen();
    }
  }, [state, resetReopen]);
  if (note === null && !offer && reopen.error === null) return null;
  return (
    <div className="flex max-w-measure flex-col items-start gap-4">
      {note === null ? null : (
        <>
          <p className="text-13 text-text-2">{note.label}</p>
          {note.words === null ? null : (
            <blockquote className="rounded-s bg-fill px-12 py-8 text-14 whitespace-pre-wrap text-text">
              {note.words}
            </blockquote>
          )}
        </>
      )}
      {offer ? (
        <Button
          size="sm"
          variant="ghost"
          icon={<Undo2 aria-hidden="true" size={14} />}
          pending={reopen.isPending}
          pendingLabel="Reopening…"
          onClick={() => {
            reopen.mutate();
          }}
        >
          Reopen
        </Button>
      ) : null}
      {reopen.error ? (
        <span role="alert" className="text-13 font-medium text-bad">
          {reopenFailureText(reopen.error)}
        </span>
      ) : null}
    </div>
  );
}
