import { ListOrdered } from "lucide-react";
import type { QueuedStartEntry } from "@/api/workers";
import { Chip } from "@/components/badge/Chip";
import { IdText } from "@/components/text/IdText";
import { cn } from "@/lib/cn";
import { PersonName } from "@/people/PersonName";
import { formatSince } from "@/format/time";
import { queueLines } from "./waitingStarts";

/** The task worker and reviewer starts that wait for a place, each with the reason it has not started. Nothing shows while the queue is empty. */
export function StartQueue({
  queue,
  now,
}: {
  queue: readonly QueuedStartEntry[] | null | undefined;
  now: number;
}) {
  const lines = queueLines(queue);
  if (lines.length === 0) {
    return null;
  }
  return (
    <section
      aria-label="Waiting starts"
      className="flex flex-col rounded-m bg-surface pt-4 pb-8"
    >
      <h2 className="flex items-center gap-8 px-16 pt-12 pb-6 text-16 font-semibold text-text">
        <ListOrdered aria-hidden="true" size={16} className="text-text-2" />
        Waiting to start
      </h2>
      <ol aria-label="Waiting starts in order">
        {lines.map((line) => (
          <li
            key={line.key}
            data-wait-tone={line.reason.tone}
            className="flex flex-col gap-2 px-16 py-8"
          >
            <span className="flex flex-wrap items-baseline gap-x-8 text-14 text-text">
              <span className="text-text-2 tabular-nums">{line.position}.</span>
              <IdText text={line.title} />
              {line.priority ? <Chip>priority</Chip> : null}
            </span>
            <span
              className={cn(
                "text-13",
                line.reason.tone === "person" ? "text-warn" : "text-text-2",
              )}
            >
              <IdText text={line.reason.text} />
            </span>
            <span className="text-13 text-text-2">
              queued by <PersonName name={line.queuedBy} />{" "}
              {formatSince(now, line.queuedAt)}
            </span>
          </li>
        ))}
      </ol>
    </section>
  );
}
