import { Info } from "lucide-react";
import { IdLink } from "@/components/id/IdLink";

interface NewerNoteProps {
  /** What is newer and where it is, such as `A newer revision is in main:`. */
  label: string;
  /** The address of the newest one. */
  href: string;
  /** The id of the newest one. */
  id: string;
}

/** Says that something newer exists while the screen keeps what the person reads. It is plain information: nothing waits for a person. */
export function NewerNote({ label, href, id }: NewerNoteProps) {
  return (
    <p
      role="status"
      className="flex items-center gap-8 rounded-m bg-fill px-12 py-8 text-14 leading-tight text-text-2"
    >
      <Info aria-hidden="true" size={16} className="shrink-0" />
      <span>
        {label} <IdLink href={href}>{id}</IdLink>
      </span>
    </p>
  );
}
