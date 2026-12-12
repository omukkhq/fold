import { Fragment } from "react";
import { IdLink } from "@/components/id/IdLink";
import { idHref } from "@/routes/paths";
import type { SubjectPart } from "./rows";

/** The ids of a subject line, each one a link to its page. */
export function SubjectLine({
  slug,
  parts,
}: {
  slug: string;
  parts: readonly SubjectPart[];
}) {
  return (
    <>
      {parts.map((part, index) => (
        <Fragment key={index}>
          {typeof part === "string" ? (
            part
          ) : (
            <IdLink href={idHref(slug, part.kind, part.id)}>{part.id}</IdLink>
          )}
        </Fragment>
      ))}
    </>
  );
}
