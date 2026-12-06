import { useEffect, useRef, type RefObject } from "react";
import { apiErrorCode } from "@/api/errors";
import { Button } from "@/components/button/Button";
import { Dialog } from "@/components/overlay/Dialog";
import { FailurePanel } from "@/components/states/FailurePanel";
import type { StatusAction } from "./statusActions";
import { useTaskWrite } from "./useTaskWrite";

/**
 * The question before a status action. Its owner keeps it mounted apart from the button that opens it: the event stream can take the button away while the dialog is open, and a refusal must stay readable.
 */
export function StatusActionDialog({
  slug,
  task,
  action,
  open,
  onClose,
  opener,
}: {
  slug: string;
  task: string;
  action: StatusAction;
  open: boolean;
  onClose: () => void;
  /** The button that opened the dialog, which takes the focus back while it is on screen. */
  opener: RefObject<HTMLButtonElement | null>;
}) {
  const write = useTaskWrite(slug, task, () => action.write(slug, task));
  // The dialog around the opener, which takes the focus when the opener has left the screen.
  const around = useRef<HTMLElement | null>(null);
  useEffect(() => {
    if (open) {
      around.current =
        opener.current?.closest<HTMLElement>('[role="dialog"]') ?? null;
    }
  }, [open, opener]);
  const close = () => {
    write.reset();
    onClose();
  };
  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next && !write.isPending) close();
      }}
      onCloseAutoFocus={(event) => {
        const target = opener.current ?? around.current;
        if (target) {
          event.preventDefault();
          target.focus();
        }
      }}
      title={action.title(task)}
      description={action.description}
      footer={
        <div className="flex justify-end gap-8">
          <Button variant="ghost" disabled={write.isPending} onClick={close}>
            Cancel
          </Button>
          <Button
            variant={action.variant}
            pending={write.isPending}
            pendingLabel={action.pending}
            onClick={() => {
              write.mutate(undefined, { onSuccess: close });
            }}
          >
            {action.confirm}
          </Button>
        </div>
      }
    >
      {write.isError ? (
        <FailurePanel
          title={action.failureTitle}
          text={action.refusal(write.error)}
          code={apiErrorCode(write.error)}
        />
      ) : null}
    </Dialog>
  );
}
