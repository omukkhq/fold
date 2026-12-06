import { Search } from "lucide-react";
import { useRef, useState } from "react";
import { iconButtonClasses } from "@/components/button/buttonStyles";
import { Popover } from "@/components/overlay/Popover";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { GoToId } from "./GoToId";
import { goToIdForm } from "./topBarLayout";
import { useMeasuredWidth } from "./useMeasuredWidth";

/** The top bar's Go to ID control: the box while the bar leaves it the minimum width, else an icon button that opens the same box in a popover. The slot takes all the room the other controls leave and has no minimum of its own, so its width decides the form and the project switcher and the tabs never give room to it; a button wider than the slot reaches into the gap before the slot. */
export function GoToIdControl({
  slug,
  className,
}: {
  slug: string;
  className?: string;
}) {
  const slot = useRef<HTMLDivElement>(null);
  const form = goToIdForm(useMeasuredWidth(slot));
  const [open, setOpen] = useState(false);
  if (form === "box" && open) {
    setOpen(false);
  }
  return (
    <div
      ref={slot}
      className={cn("flex min-w-0 flex-1 justify-end", className)}
    >
      {form === "box" ? (
        <GoToId
          slug={slug}
          className="w-full max-w-(--width-search) min-w-(--width-search-min)"
        />
      ) : (
        <Popover
          open={open}
          onOpenChange={setOpen}
          align="end"
          className="w-(--width-search)"
          trigger={
            <button
              type="button"
              aria-label="Go to ID"
              className={cn(
                iconButtonClasses("ghost", "md"),
                "shrink-0",
                focusRing,
              )}
            >
              <Search aria-hidden="true" size={16} />
            </button>
          }
        >
          <GoToId
            slug={slug}
            onOpen={() => {
              setOpen(false);
            }}
          />
        </Popover>
      )}
    </div>
  );
}
