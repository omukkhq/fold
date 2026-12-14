import { CodeText } from "@/components/code/CodeText";
import { Id } from "@/components/id/Id";
import { Mono } from "@/components/mono/Mono";
import { idHref } from "@/routes/paths";
import { EndLog } from "./EndLog";
import {
  cleanupFolderLabel,
  type CleanupFolder,
  type CleanupView,
} from "./cleanupFailedModel";

function FolderName({ slug, folder }: { slug: string; folder: CleanupFolder }) {
  switch (folder.kind) {
    case "workspace":
      return <Id href={idHref(slug, "workspace", folder.id)}>{folder.id}</Id>;
    case "checks":
      return <Mono>.fold/checks/main</Mono>;
    case "other":
      return <Mono>{folder.name}</Mono>;
  }
}

/** Under the line of a failed cleanup: the folder, the file, the end of the log and what the person does. The item has no action, because `fld gc` runs in a terminal and a pass ends the item. */
export function CleanupFailed({
  slug,
  cleanup,
}: {
  slug: string;
  cleanup: CleanupView;
}) {
  return (
    <div className="flex min-w-0 flex-col items-start gap-8">
      {cleanup.folder === null ? null : (
        <p className="text-13 text-text-2">
          {cleanupFolderLabel(cleanup.folder)}:{" "}
          <FolderName slug={slug} folder={cleanup.folder} />
        </p>
      )}
      {cleanup.paths.length === 0 ? null : (
        <p className="text-13 wrap-anywhere text-text-2">
          Set in:{" "}
          {cleanup.paths.map((path, index) => (
            <span key={path}>
              {index > 0 ? ", " : null}
              <Mono className="text-text">{path}</Mono>
            </span>
          ))}
        </p>
      )}
      {cleanup.log === null ? (
        <p className="text-13 text-text-2">The cleanup wrote no output.</p>
      ) : (
        <div className="w-full min-w-0">
          <EndLog log={cleanup.log} label="End of the cleanup log" />
        </div>
      )}
      {cleanup.reason === null ? null : (
        <p className="text-13 wrap-anywhere text-text">
          <CodeText text={cleanup.reason} />
        </p>
      )}
    </div>
  );
}
