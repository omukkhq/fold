import { Info } from "lucide-react";
import { IdLink } from "@/components/id/IdLink";

interface NewerRevisionNoteProps {
  /** The address of the newest revision. */
  href: string;
  /** The id of the newest revision. */
  revision: string;
}

/** Says that main has moved on while the screen keeps the revision the person reads. It is plain information: nothing waits for a person. */
export function NewerRevisionNote({ href, revision }: NewerRevisionNoteProps) {
  return (
    <p
      role="status"
      className="flex items-center gap-8 rounded-m bg-fill px-12 py-8 text-14 leading-tight text-text-2"
    >
      <Info aria-hidden="true" size={16} className="shrink-0" />
      <span>
        A newer revision is in main: <IdLink href={href}>{revision}</IdLink>
      </span>
    </p>
  );
}
