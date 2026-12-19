import { useQuery } from "@tanstack/react-query";
import {
  Archive,
  FolderClock,
  FolderLock,
  GitBranch,
  GitMerge,
  Link2,
  type LucideIcon,
} from "lucide-react";
import {
  conflictsQuery,
  gitQuery,
  needsYouQuery,
  stashQuery,
} from "@/api/queries";
import { repositoryQuery, sharedQuery } from "@/api/repositoryQueries";
import { Button } from "@/components/button/Button";
import { Mono } from "@/components/mono/Mono";
import { Popover } from "@/components/overlay/Popover";
import { ErrorBanner } from "@/components/states/ErrorBanner";
import { codeParts } from "@/format/codeText";
import { cn } from "@/lib/cn";
import { GitStatus } from "../git/GitStatus";
import { hasConflicts } from "./conflicts";
import { ConflictsPanel } from "./ConflictsPanel";
import { folderWaits, mainCopyText } from "./describe";
import { FolderActions } from "./FolderActions";
import { headerButtons, type HeaderPanel } from "./headerButtons";
import { sharedFailure, sharedNote } from "./sharedPaths";
import { StashPanel } from "./StashPanel";

/** Paths in the path face, comma-separated, with the count of those left out. */
function PathWords({
  paths,
  more = 0,
}: {
  paths: readonly string[];
  more?: number;
}) {
  return (
    <>
      {paths.map((path, index) => (
        <span key={path}>
          {index > 0 ? ", " : null}
          <Mono>{path}</Mono>
        </span>
      ))}
      {more > 0 ? ` and ${String(more)} more` : null}
    </>
  );
}

/** A sentence whose paths, marked between backticks, show in the path face. */
function PathMarked({ text }: { text: string }) {
  return (
    <>
      {codeParts(text).map((part, index) =>
        typeof part === "string" ? (
          part
        ) : (
          <Mono key={String(index)}>{part.code}</Mono>
        ),
      )}
    </>
  );
}

const ICONS: Record<HeaderPanel, LucideIcon> = {
  folder: FolderLock,
  shared: Link2,
  git: GitBranch,
  stash: Archive,
  conflicts: GitMerge,
};

/** The project folder, the shared paths, Git, the stash and the conflict report, each a button in the repository header that opens its panel under it. A button whose panel waits for a person carries the warn mark; a button with nothing to show is left out. */
export function HeaderPanels({ slug, now }: { slug: string; now: number }) {
  const repository = useQuery(repositoryQuery(slug));
  const shared = useQuery(sharedQuery(slug));
  const git = useQuery(gitQuery(slug));
  const needsYou = useQuery(needsYouQuery(slug));
  const stash = useQuery(stashQuery(slug));
  const conflicts = useQuery(conflictsQuery(slug));
  const buttons = headerButtons({
    repository: repository.data,
    shared: shared.isError || sharedNote(shared.data) !== null,
    git: git.data,
    needsYou: needsYou.data,
    stash: stash.isError || (stash.data?.entries.length ?? 0) > 0,
    conflicts: conflicts.isError || hasConflicts(conflicts.data),
  });
  return (
    <div className="flex flex-wrap items-center gap-6">
      {buttons.map(({ panel, label, warn }) => {
        const Icon =
          panel === "folder" && folderWaits(repository.data)
            ? FolderClock
            : ICONS[panel];
        return (
          <Popover
            key={panel}
            align="end"
            label={label}
            className="flex max-h-(--height-preview) w-(--width-dialog-narrow) max-w-(--width-popover-max) flex-col gap-10 overflow-y-auto"
            trigger={
              <Button
                size="sm"
                variant="ghost"
                className={cn(warn && "bg-warn-soft text-warn hover:text-warn")}
                icon={<Icon aria-hidden size={14} />}
              >
                {label}
                {warn ? <span className="sr-only">, waits for you</span> : null}
              </Button>
            }
          >
            <PanelBody slug={slug} panel={panel} now={now} />
          </Popover>
        );
      })}
    </div>
  );
}

function PanelBody({
  slug,
  panel,
  now,
}: {
  slug: string;
  panel: HeaderPanel;
  now: number;
}) {
  switch (panel) {
    case "folder":
      return <FolderPanel slug={slug} now={now} />;
    case "shared":
      return <SharedPanel slug={slug} />;
    case "git":
      return <GitStatus slug={slug} variant="panel" />;
    case "stash":
      return <StashPanel slug={slug} now={now} />;
    case "conflicts":
      return <ConflictsPanel slug={slug} />;
  }
}

/** The folder note with its Reset and Restore, and the stash under them: a reset puts the folder's changes there and moves focus to its heading. */
function FolderPanel({ slug, now }: { slug: string; now: number }) {
  const repository = useQuery(repositoryQuery(slug));
  const mainCopy = mainCopyText(repository.data);
  return (
    <>
      {mainCopy === null ? null : (
        <div className="flex flex-col gap-8 rounded-m bg-sunken px-14 py-10 text-14 text-text">
          <p className="max-w-measure">{mainCopy}</p>
          <FolderActions slug={slug} />
        </div>
      )}
      <StashPanel slug={slug} now={now} />
    </>
  );
}

function SharedPanel({ slug }: { slug: string }) {
  const shared = useQuery(sharedQuery(slug));
  const sharing = sharedNote(shared.data);
  return (
    <>
      {shared.isError ? (
        <ErrorBanner
          className="rounded-m px-14"
          title="The shared paths could not load."
          message={<PathMarked text={sharedFailure(shared.error)} />}
          onRetry={() => void shared.refetch()}
        />
      ) : null}
      {sharing === null ? null : (
        <div className="flex min-w-0 flex-col gap-4 rounded-m bg-sunken px-14 py-10 text-14 text-text wrap-anywhere">
          {sharing.shared === null ? null : (
            <p>
              Shared read-only with workers:{" "}
              <PathWords paths={sharing.shared} />.
            </p>
          )}
          {sharing.unseen === null ? null : (
            <p>
              {sharing.unseen.lead}{" "}
              <PathWords
                paths={sharing.unseen.paths}
                more={sharing.unseen.more}
              />
              . Run <Mono>{sharing.hint}</Mono> in the project folder to share
              one with them, read-only.
            </p>
          )}
        </div>
      )}
    </>
  );
}
