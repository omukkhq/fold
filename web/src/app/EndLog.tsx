import { useLayoutEffect, useRef } from "react";
import { toBottom } from "@/features/messages/follow";
import { LogBox } from "@/features/proposals/LogBox";
import { logLines } from "@/features/proposals/runList";

/** The end of a log, opened at its last line, which says why the run stopped. */
export function EndLog({ log, label }: { log: string; label: string }) {
  const box = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (box.current) toBottom(box.current);
  }, [log]);
  return (
    <LogBox
      ref={box}
      text={{ lines: logLines(log), numbered: false, note: null }}
      label={label}
      className="max-h-(--height-log-end) overflow-y-auto bg-sunken"
    />
  );
}
