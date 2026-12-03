import type { Ref } from "react";
import { CODE_BOX, textFlow } from "@/components/text/textFlow";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import type { LogText } from "./logView";

/** The lines of a log with their numbers, errors marked. `anchors` gives each line the id that "Jump to first error" scrolls to; a `label` makes the box a region the keyboard can scroll. */
export function LogBox({
  text,
  anchors,
  label,
  className,
  ref,
  onScroll,
}: {
  text: LogText;
  anchors?: boolean;
  label?: string;
  className?: string;
  ref?: Ref<HTMLDivElement>;
  onScroll?: (box: HTMLDivElement) => void;
}) {
  return (
    <div
      ref={ref}
      {...(label === undefined
        ? {}
        : { role: "region", "aria-label": label, tabIndex: 0 })}
      onScroll={
        onScroll &&
        ((event) => {
          onScroll(event.currentTarget);
        })
      }
      className={cn(
        CODE_BOX,
        "rounded-m bg-surface py-10",
        label !== undefined && focusRing,
        className,
      )}
    >
      {text.note === null ? null : (
        <p className="px-14 pb-6 text-13 text-text-2">{text.note}</p>
      )}
      <ol className="font-mono text-13 leading-normal">
        {text.lines.map((line) => (
          <li
            key={line.n}
            id={anchors ? `log-line-${String(line.n)}` : undefined}
            data-error={line.error || undefined}
            className={cn("flex", line.error && "bg-bad-soft")}
          >
            {text.numbered ? (
              <span
                aria-hidden="true"
                className="min-w-(--width-diff-number) shrink-0 pr-14 text-right text-text-2 select-none"
              >
                {line.n}
              </span>
            ) : null}
            <code
              className={cn(
                "pr-14",
                !text.numbered && "pl-14",
                textFlow("code"),
                line.error ? "text-bad" : "text-text",
              )}
            >
              {line.text}
            </code>
          </li>
        ))}
      </ol>
    </div>
  );
}
