import { FolderTree } from "lucide-react";
import { useState } from "react";
import { Button } from "@/components/button/Button";
import { useMediaQuery } from "@/lib/pageState";
import { FileView } from "./FileView";
import { GoToFile } from "./GoToFile";
import { filesPanes, PHONE_WIDTH } from "./layout";
import { TreeView } from "./TreeView";

interface FilesViewProps {
  slug: string;
  revision: string;
  expanded: ReadonlySet<string>;
  /** The open file; null while none is open or while a mentioned path is still being looked up. */
  openPath: string | null;
  /** The line a link opened `openPath` at. */
  line: number | undefined;
  onToggle: (path: string) => void;
  onOpenFile: (path: string) => void;
}

/** The tree and the open file. Each pane scrolls on its own inside the window's height; `filesPanes` decides which panes a phone shows. */
export function FilesView({
  slug,
  revision,
  expanded,
  openPath,
  line,
  onToggle,
  onOpenFile,
}: FilesViewProps) {
  const phone = useMediaQuery(PHONE_WIDTH);
  const [treeAsked, setTreeAsked] = useState(false);
  const panes = filesPanes(phone, openPath !== null, treeAsked);
  const openFile = (path: string) => {
    setTreeAsked(false);
    onOpenFile(path);
  };
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-12 px-16 pt-12 pb-16 md:flex-row md:px-24">
      {panes.tree ? (
        <div className="flex min-h-0 flex-1 flex-col gap-8 md:w-file-list md:flex-none">
          <h2 className="shrink-0 px-6 font-title text-13 leading-tight font-semibold text-text-2">
            Files
          </h2>
          <GoToFile slug={slug} revision={revision} onOpenFile={openFile}>
            <TreeView
              slug={slug}
              revision={revision}
              expanded={expanded}
              openPath={openPath}
              onToggle={onToggle}
              onOpenFile={openFile}
            />
          </GoToFile>
        </div>
      ) : null}
      {panes.file && openPath !== null ? (
        <div className="flex min-h-0 min-w-0 flex-1 flex-col gap-8">
          {panes.treeButton ? (
            <Button
              size="sm"
              className="shrink-0 self-start"
              icon={<FolderTree aria-hidden size={14} />}
              onClick={() => {
                setTreeAsked(true);
              }}
            >
              Files
            </Button>
          ) : null}
          <FileView
            key={`${revision}:${openPath}:${String(line ?? "")}`}
            slug={slug}
            revision={revision}
            path={openPath}
            line={line}
          />
        </div>
      ) : null}
      {panes.file || phone ? null : (
        <p className="flex-1 px-16 pt-10 text-14 text-text-2">
          Open a file in the tree to read it.
        </p>
      )}
    </div>
  );
}
