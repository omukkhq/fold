import { useQuery } from "@tanstack/react-query";
import {
  ArrowDown,
  ArrowUp,
  FolderTree,
  GitCompare,
  History,
  Link,
} from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { Revision, RevisionDetail } from "@/api/repository";
import { fileDiffQuery } from "@/api/queries";
import { revisionQuery } from "@/api/repositoryQueries";
import { Button } from "@/components/button/Button";
import { CopyButton } from "@/components/button/CopyButton";
import { CommitId } from "@/components/mono/CommitId";
import { ErrorBanner } from "@/components/states/ErrorBanner";
import { Skeleton } from "@/components/states/Skeleton";
import { DiffViewer, type FileDiffView } from "@/features/diff/DiffViewer";
import { FileList } from "@/features/diff/FileList";
import { fileBody, listedFiles, shownEntry } from "@/features/diff/layout";
import { ActorText } from "@/people/ActorText";
import { describeRevision } from "./describe";
import {
  boardNote,
  historyHref,
  neighbours,
  newerNote,
  stepFocus,
  totalsText,
  type HistoryStep,
} from "./history";

interface RevisionChangeProps {
  slug: string;
  /** The revision to show. */
  revision: string;
  /** Main's listed revisions, newest first, from which Newer is found. */
  revisions: readonly Revision[];
  now: number;
  onSelect: (id: string) => void;
  /** The Newer or Older press that showed this revision; its button takes focus again once the revision loads. */
  step: HistoryStep | null;
  onStep: (step: HistoryStep | null) => void;
  /** Opens the Files view at this revision. */
  onBrowse: () => void;
  /** Opens a file in the Files view at this revision; a pick in the file list of a revision without a parent does this, as it has no diff. */
  onOpenFile: (path: string) => void;
  /** Puts focus on the header's comparison; absent while it has nothing to compare. */
  onCompare?: () => void;
  /** Brings the list back on a phone, where one pane shows at a time. */
  onList?: () => void;
}

/** The selected revision: what it is, its commit message and what it changed against its parent, file by file. */
export function RevisionChange({
  slug,
  revision,
  revisions,
  now,
  onSelect,
  step,
  onStep,
  onBrowse,
  onOpenFile,
  onCompare,
  onList,
}: RevisionChangeProps) {
  const detail = useQuery(revisionQuery(slug, revision));
  return (
    <section
      aria-label={`Change ${revision}`}
      className="flex min-h-0 min-w-0 flex-1 flex-col gap-14 overflow-y-auto"
    >
      {onList === undefined ? null : (
        <Button
          size="sm"
          className="shrink-0 self-start"
          icon={<History aria-hidden size={14} />}
          onClick={onList}
        >
          History
        </Button>
      )}
      {detail.isError ? (
        <ErrorBanner
          title="The revision could not load."
          message="The daemon did not answer."
          onRetry={() => void detail.refetch()}
        />
      ) : detail.data ? (
        <Loaded
          slug={slug}
          detail={detail.data}
          revisions={revisions}
          now={now}
          onSelect={onSelect}
          step={step}
          onStep={onStep}
          onBrowse={onBrowse}
          onOpenFile={onOpenFile}
          onCompare={onCompare}
        />
      ) : (
        <Skeleton />
      )}
    </section>
  );
}

function Loaded({
  slug,
  detail,
  revisions,
  now,
  onSelect,
  step,
  onStep,
  onBrowse,
  onOpenFile,
  onCompare,
}: Omit<RevisionChangeProps, "revision" | "onList"> & {
  detail: RevisionDetail;
}) {
  const { revision, message } = detail;
  const lines = describeRevision(revision, now);
  const note = boardNote(revision);
  const { newer, older } = neighbours(revisions, revision);
  const offNote = newerNote(revisions, revision.id, newer);
  const newerRef = useRef<HTMLButtonElement>(null);
  const olderRef = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (step?.to !== revision.id) return;
    const target = stepFocus(step, revision.id, { newer, older });
    (target === "newer" ? newerRef : olderRef).current?.focus();
    onStep(null);
  }, [step, revision.id, newer, older, onStep]);
  function go(to: string | null, pressed: HistoryStep["pressed"]) {
    if (to === null) return;
    onStep({ to, pressed });
    onSelect(to);
  }
  const link = `${location.origin}${historyHref(slug, revision.id)}`;
  return (
    <>
      <header className="flex shrink-0 flex-col gap-6">
        <h2 className="flex flex-wrap items-baseline gap-x-10 gap-y-2 text-18 leading-tight font-semibold text-text">
          <span className="font-title tabular-nums">{revision.id}</span>{" "}
          <span className="min-w-0">{lines.title}</span>
        </h2>
        <p className="text-14 leading-normal text-text-2">
          <ActorText segments={lines.what} />
          {note === null ? null : `. ${note}`}
        </p>
        <p className="text-13 leading-normal text-text-2 tabular-nums">
          {lines.when}
          {revision.parent === null ? null : ` · parent ${revision.parent}`}
          {revision.commit === null ? null : (
            <>
              {" · Git "}
              <CommitId commit={revision.commit} className="text-13" />
            </>
          )}
        </p>
        <div className="flex flex-wrap items-center gap-8 pt-4">
          <Button
            size="sm"
            icon={<ArrowUp aria-hidden size={14} />}
            ref={newerRef}
            disabled={newer === null}
            onClick={() => {
              go(newer, "newer");
            }}
          >
            Newer
          </Button>
          <Button
            size="sm"
            icon={<ArrowDown aria-hidden size={14} />}
            ref={olderRef}
            disabled={older === null}
            onClick={() => {
              go(older, "older");
            }}
          >
            Older
          </Button>
          <Button
            size="sm"
            icon={<FolderTree aria-hidden size={14} />}
            onClick={onBrowse}
          >
            Browse files
          </Button>
          {onCompare === undefined ? null : (
            <Button
              size="sm"
              icon={<GitCompare aria-hidden size={14} />}
              onClick={onCompare}
            >
              Compare with another revision
            </Button>
          )}
          <CopyButton
            text={link}
            variant="quiet"
            icon={<Link aria-hidden size={14} />}
          >
            Copy link
          </CopyButton>
        </div>
        {offNote === null ? null : (
          <p className="text-13 leading-normal text-text-2">{offNote}</p>
        )}
      </header>
      {message === null ? null : (
        <p className="shrink-0 rounded-m bg-surface px-14 py-12 text-14 leading-normal break-words whitespace-pre-wrap text-text">
          {message}
        </p>
      )}
      <Files slug={slug} detail={detail} onOpenFile={onOpenFile} />
    </>
  );
}

/** The changed files and the selected file's diff from the parent. r1 has no parent, so its files are listed with no diff, and a pick opens the file in the Files view. */
function Files({
  slug,
  detail,
  onOpenFile,
}: {
  slug: string;
  detail: RevisionDetail;
  onOpenFile: (path: string) => void;
}) {
  const [path, setPath] = useState<string | undefined>();
  const { revision, files: changed, totals } = detail;
  const files = listedFiles(changed);
  const shown = shownEntry(files, [], path);
  const file = shown?.kind === "file" ? shown.file : null;
  const parent = revision.parent;
  const fileDiff = useFileDiff(
    slug,
    parent,
    revision.id,
    file !== null && fileBody(file) === "text" ? file.path : null,
  );
  const title = totalsText(totals);
  if (file === null) {
    return <p className="text-14 text-text-2">The revision changed no file.</p>;
  }
  if (parent === null) {
    return (
      <div className="flex flex-col gap-10">
        <p className="text-14 text-text-2">
          {`${revision.id} starts main's history, so it has no parent to compare with. Pick a file to read it in the Files view.`}
        </p>
        <FileList
          files={files}
          selectedPath={null}
          onSelectFile={onOpenFile}
          title={title}
        />
      </div>
    );
  }
  const list = (
    <FileList
      files={files}
      selectedPath={file.path}
      onSelectFile={setPath}
      title={title}
    />
  );
  return (
    <div className="flex flex-col gap-14">
      {list}
      <DiffViewer
        comparison={{ files: changed, warnings: [] }}
        selectedPath={file.path}
        onSelectFile={setPath}
        // The list above takes the place of the viewer's own, so the diff has the pane's whole width.
        fileNav={false}
        fileDiff={fileDiff}
        selection={null}
        onSelect={noop}
      />
    </div>
  );
}

function noop() {
  return undefined;
}

function useFileDiff(
  slug: string,
  from: string | null,
  to: string,
  path: string | null,
): FileDiffView {
  const query = useQuery({
    ...fileDiffQuery(slug, from ?? undefined, to, path ?? ""),
    enabled: from !== null && path !== null,
  });
  if (query.isError) {
    return {
      status: "error",
      retry: () => {
        void query.refetch();
      },
    };
  }
  return query.data
    ? { status: "ready", diff: query.data }
    : { status: "pending" };
}
