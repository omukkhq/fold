import { ChevronDown } from "lucide-react";
import { useState } from "react";
import type { Revision } from "@/api/repository";
import { Chip } from "@/components/badge/Chip";
import { CommitId } from "@/components/mono/CommitId";
import { Popover } from "@/components/overlay/Popover";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { describeRevision } from "./describe";
import { RevisionList } from "./RevisionList";

interface RevisionPickerProps {
  /** Main's revisions, newest first: the first is the head of main. */
  revisions: Revision[];
  /** The shown revision, which the listing may not hold. */
  shown: Revision | undefined;
  selected: string;
  now: number;
  onSelect: (id: string) => void;
}

/** The shown revision with its title, and "head of main" when it is the head; it opens the revision list, and a pick closes it. */
export function RevisionPicker({
  revisions,
  shown,
  selected,
  now,
  onSelect,
}: RevisionPickerProps) {
  const [open, setOpen] = useState(false);
  const title = shown ? describeRevision(shown, now).title : null;
  return (
    <span className="flex min-w-0 items-center gap-10">
      <Popover
        open={open}
        onOpenChange={setOpen}
        label="Pick a revision"
        className="max-h-(--height-preview) w-(--width-history) max-w-(--width-popover-max) overflow-y-auto p-0"
        trigger={
          <button
            type="button"
            aria-label={`Revision ${selected}${title === null ? "" : `: ${title}`}. Pick a revision`}
            className={cn(
              "flex min-w-0 items-center gap-8 rounded-s px-8 py-4 text-left hover:bg-fill/55",
              focusRing,
            )}
          >
            <span className="font-title text-18 leading-tight font-semibold text-text tabular-nums">
              {selected}
            </span>
            {title === null ? null : (
              <span className="min-w-0 truncate text-15 text-text">
                {title}
              </span>
            )}
            {revisions[0]?.id === selected ? <Chip>head of main</Chip> : null}
            <ChevronDown aria-hidden size={14} className="text-text-2" />
          </button>
        }
      >
        <RevisionList
          revisions={revisions}
          selected={selected}
          now={now}
          onSelect={(id) => {
            setOpen(false);
            onSelect(id);
          }}
        />
      </Popover>
      <CommitId commit={shown?.commit} />
    </span>
  );
}
