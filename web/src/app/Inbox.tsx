import * as RadixPopover from "@radix-ui/react-popover";
import * as RadixTabs from "@radix-ui/react-tabs";
import { useQuery } from "@tanstack/react-query";
import {
  BellOff,
  BookOpen,
  Bot,
  CircleDollarSign,
  Link2,
  ChevronRight,
  CloudOff,
  FileWarning,
  FileX,
  FolderX,
  FolderClock,
  Gauge,
  GitBranch,
  GitMerge,
  GitPullRequest,
  Hand,
  Inbox as InboxIcon,
  KeyRound,
  Layers,
  MessagesSquare,
  OctagonAlert,
  SearchX,
  ShieldAlert,
  Target,
  Unplug,
  UserRound,
  Wrench,
  X,
  type LucideIcon,
} from "lucide-react";
import { useState, type ReactNode } from "react";
import { pendingGoalsQuery } from "@/api/goals";
import { pendingPlansQuery } from "@/api/planCandidates";
import {
  needsYouPeopleQuery,
  needsYouQuery,
  sessionQuery,
} from "@/api/queries";
import type { NeedsYouKind } from "@/api/workers";
import { Count } from "@/components/badge/Chip";
import {
  goalDecisionLines,
  type GoalDecisionLine,
} from "@/features/goals/decisions";
import { PlanRows } from "@/features/plan-reviews/PlanRows";
import { ChecksFileChip } from "@/features/proposals/ChecksFileChip";
import { Mono } from "@/components/mono/Mono";
import { buttonClasses } from "@/components/button/buttonStyles";
import { CodeText } from "@/components/code/CodeText";
import { ID_CLASSES } from "@/components/id/idStyles";
import {
  SEGMENT_LIST,
  segmentClasses,
} from "@/components/segments/segmentStyles";
import { Tooltip } from "@/components/overlay/Tooltip";
import { columnName } from "@/features/notifications/moves";
import { unreadCount } from "@/features/notifications/feed";
import { notificationStore, useFeed } from "@/features/notifications/store";
import {
  movesByTask,
  newText,
  type TaskMoves,
} from "@/features/notifications/updates";
import { formatAsOfMinute } from "@/format/time";
import { cn } from "@/lib/cn";
import { focusRing, insetFocusRing } from "@/lib/focus";
import { useLiveStatus } from "@/live/status";
import { useNow } from "@/live/useNow";
import { idHref } from "@/routes/paths";
import { PersonName } from "@/people/PersonName";
import {
  AgentChangeChoices,
  AgentChangeDialog,
  useAgentChangeChoices,
} from "./AgentChangeChoices";
import { CleanupFailed } from "./CleanupFailed";
import { HrefLink } from "./HrefLink";
import { SetupPreflight } from "./SetupPreflight";
import { SharedChangeDismiss, SharedFilesDialog } from "./SharedChangeDismiss";
import { RestartStalled } from "@/features/workers/RestartStalled";
import { listNote, listState } from "./listNote";
import { LimitActions } from "./LimitActions";
import { PauseControl } from "./PauseControl";
import { PanelNote } from "./PanelNote";
import {
  fullTitle,
  wrapsWhole,
  itemsFor,
  needsYouGroups,
  peopleText,
  type FilesSummary,
  type NeedsYouLine,
} from "./needsYouModel";
import { inboxLabel, inboxTab, type InboxTab } from "./inboxModel";

const ICONS: Record<NeedsYouKind, LucideIcon> = {
  question: MessagesSquare,
  permission: ShieldAlert,
  human_review: GitPullRequest,
  request_draft: InboxIcon,
  human_task: UserRound,
  knowledge_rule: BookOpen,
  blocker: Hand,
  integration_blocked: OctagonAlert,
  human_change: GitMerge,
  head_moved: GitBranch,
  folder_held: FolderClock,
  unstash_conflicted: FileWarning,
  checks_file_invalid_on_main: FileX,
  setup_preflight_failed: Wrench,
  cleanup_failed: FolderX,
  worker_unreachable: Unplug,
  worker_model_unreachable: CloudOff,
  claude_not_found: SearchX,
  notify_target_off: BellOff,
  agent_change: Bot,
  shared_changed: Link2,
  worker_stalled: Hand,
  usage_limit: Gauge,
  stale_claim: Hand,
  login_refused: KeyRound,
  cost_cap: CircleDollarSign,
  context_exhausted: Layers,
};

const MINUTE_MS = 60_000;

/** One row's frame: the icon, the words that may wrap, the time that stays on one line, and the chevron of a row that opens something. */
const ROW = "flex items-start gap-10 rounded-s px-10 py-8";
const ID = `${ID_CLASSES} font-semibold`;

/** A goal version that waits for a person's approval, opening that exact version. */
function GoalLine({
  line,
  now,
  onOpen,
}: {
  line: GoalDecisionLine;
  now: number;
  onOpen: () => void;
}) {
  return (
    <li>
      <HrefLink
        href={line.href}
        onClick={onOpen}
        className={cn(ROW, "hover:bg-sunken", insetFocusRing)}
      >
        <Target
          aria-hidden="true"
          size={16}
          className="mt-2 shrink-0 text-text-2"
        />
        <div className="flex min-w-0 flex-1 flex-wrap items-baseline gap-x-10 gap-y-2">
          <span className="min-w-0 grow basis-2/3 text-14 wrap-anywhere text-text">
            {line.title}
            {line.replaces !== null
              ? ` · replaces active v${String(line.replaces)}`
              : null}
          </span>
          <span className="shrink-0 text-13 whitespace-nowrap text-text-2 tabular-nums">
            {formatAsOfMinute(now, line.since)}
          </span>
          <span className="line-clamp-2 min-w-0 basis-full text-13 wrap-anywhere text-text-2">
            {line.outcome}
            {line.submittedBy ? (
              <>
                {" · submitted by "}
                <PersonName name={line.submittedBy} />
              </>
            ) : null}
          </span>
        </div>
        <ChevronRight
          aria-hidden="true"
          size={16}
          className="mt-2 shrink-0 text-text-2"
        />
      </HrefLink>
    </li>
  );
}

/** `5 files: README.md and 4 more`, with the path in the path face. */
function FilesWords({ files }: { files: FilesSummary }) {
  return (
    <>
      {files.count}: <Mono className="text-text">{files.first}</Mono>
      {files.more > 0 ? ` and ${String(files.more)} more` : null}
    </>
  );
}

function NeedLine({
  line,
  now,
  onOpen,
  choices,
  onFiles,
}: {
  line: NeedsYouLine;
  now: number;
  onOpen: () => void;
  /** The controls a line that takes the human's choice in place shows under its words. */
  choices?: ReactNode;
  /** Opens the line's files, for a line whose files can be shown. */
  onFiles?: () => void;
}) {
  const Icon = ICONS[line.kind];
  const full = fullTitle(line);
  const content = (
    <>
      <Icon
        aria-hidden="true"
        size={16}
        className="mt-2 shrink-0 text-text-2"
      />
      <div className="flex min-w-0 flex-1 flex-wrap items-baseline gap-x-10 gap-y-2">
        <span
          className={cn(
            "min-w-0 grow basis-2/3 text-14 wrap-anywhere text-text",
            line.inline && "line-clamp-2",
          )}
        >
          {line.person ? (
            <>
              <PersonName
                name={line.person}
                className="font-semibold whitespace-nowrap"
              />{" "}
            </>
          ) : null}
          {line.chip ? (
            <>
              <span className={ID}>{line.chip}</span>{" "}
            </>
          ) : null}
          <CodeText text={line.text} />
          {line.checksFile ? (
            <>
              {" "}
              <ChecksFileChip version={{ changes_checks_file: true }} />
            </>
          ) : null}
          {line.task && !line.inline ? (
            <>
              {" on "}
              <span className={ID}>{line.task}</span>
            </>
          ) : null}
          {line.inline && line.title ? (
            <>
              {": "}
              <span>
                <CodeText text={line.title} />
              </span>
            </>
          ) : null}
        </span>
        <span className="shrink-0 text-13 whitespace-nowrap text-text-2 tabular-nums">
          {formatAsOfMinute(now, line.since)}
        </span>
        {!line.inline && line.title ? (
          <span
            className={cn(
              "min-w-0 basis-full text-13 text-text-2",
              wrapsWhole(line) ? "wrap-anywhere" : "truncate",
            )}
          >
            <CodeText text={line.title} caption />
          </span>
        ) : null}
        {line.files ? (
          <span className="min-w-0 basis-full text-13 wrap-anywhere text-text-2">
            {onFiles ? (
              <button
                type="button"
                onClick={onFiles}
                className={cn(
                  "rounded-s text-left underline-offset-2 hover:underline",
                  focusRing,
                )}
              >
                <FilesWords files={line.files} />
                <span className="sr-only">, show the changes</span>
              </button>
            ) : (
              <FilesWords files={line.files} />
            )}
          </span>
        ) : null}
        {choices && line.href === null ? (
          <div className="min-w-0 basis-full pt-4">{choices}</div>
        ) : null}
      </div>
    </>
  );
  if (line.href === null) {
    return (
      <li>
        <div className={ROW}>
          {content}
          <span aria-hidden="true" className="w-16 shrink-0" />
        </div>
      </li>
    );
  }
  const link = (
    <HrefLink
      href={line.href}
      onClick={onOpen}
      className={cn(ROW, "hover:bg-sunken", insetFocusRing)}
    >
      {content}
      <ChevronRight
        aria-hidden="true"
        size={16}
        className="mt-2 shrink-0 text-text-2"
      />
    </HrefLink>
  );
  return (
    <li>
      {full === null ? link : <Tooltip content={full}>{link}</Tooltip>}
      {choices ? (
        // A control inside the link would open the line's screen too, so the controls of a line that opens one sit under it, in line with its words.
        <div className="flex gap-10 px-10 pb-8">
          <span aria-hidden="true" className="w-16 shrink-0" />
          <div className="min-w-0 flex-1">{choices}</div>
        </div>
      ) : null}
    </li>
  );
}

function MovesRow({
  slug,
  row,
  fresh,
  now,
  onOpen,
}: {
  slug: string;
  row: TaskMoves;
  fresh: boolean;
  now: number;
  onOpen: () => void;
}) {
  const last = row.path.length - 1;
  return (
    <li className="flex items-start gap-10 rounded-s py-8 pr-4 pl-10 hover:bg-sunken">
      <span
        aria-hidden="true"
        className={cn(
          "mt-7 size-8 shrink-0 rounded-full",
          fresh ? "bg-accent" : "bg-transparent",
        )}
      />
      <HrefLink
        href={idHref(slug, "task", row.task)}
        onClick={onOpen}
        className={cn(
          "flex min-w-0 flex-1 flex-wrap items-baseline gap-x-10 gap-y-2 rounded-s",
          focusRing,
        )}
      >
        <span className="min-w-0 grow basis-2/3 text-14 wrap-anywhere text-text">
          <span className={ID}>{row.task}</span> moved{" "}
          <span className="sr-only">
            {row.path.map(columnName).join(" to ")}
          </span>
          <span aria-hidden="true">
            {row.path.map((status, index) => (
              <span key={index}>
                {index > 0 ? (
                  <span className="text-text-2">{" → "}</span>
                ) : null}
                <span
                  className={cn(
                    "whitespace-nowrap",
                    index === last && "font-semibold",
                  )}
                >
                  {columnName(status)}
                </span>
              </span>
            ))}
          </span>
        </span>
        <span className="shrink-0 text-13 whitespace-nowrap text-text-2 tabular-nums">
          {formatAsOfMinute(now, row.at)}
        </span>
        {row.title === null ? null : (
          <span className="min-w-0 basis-full text-13 wrap-anywhere text-text-2">
            {row.title}
          </span>
        )}
      </HrefLink>
      <button
        type="button"
        aria-label={`Clear the moves of ${row.task}`}
        onClick={() => {
          notificationStore.clearTask(slug, row.task);
        }}
        className={cn(
          "grid size-24 shrink-0 place-items-center rounded-s text-text-2 hover:bg-line hover:text-text",
          focusRing,
        )}
      >
        <X aria-hidden="true" size={14} />
      </button>
    </li>
  );
}

/** A tab of the Inbox as a segment of the shared switch, the two sharing the width. */
function tabClasses(current: boolean): string {
  return cn(
    segmentClasses(current),
    "inline-flex flex-1 items-center justify-center gap-6 whitespace-nowrap",
    focusRing,
  );
}

/** The top bar's one place for what waits for the human (Needs you) and the card moves since they last looked (Updates). Its gold count holds only what waits. */
export function Inbox({ slug }: { slug: string }) {
  const needs = useQuery(needsYouQuery(slug));
  const plans = useQuery(pendingPlansQuery(slug));
  const goals = useQuery(pendingGoalsQuery(slug));
  const session = useQuery(sessionQuery());
  const feed = useFeed(slug);
  const status = useLiveStatus();
  // A stalled worker's line says for how long fold saw nothing, so the time moves each minute while one shows.
  const stalls = (needs.data ?? []).some(
    (item) => item.kind === "worker_stalled",
  );
  const now = useNow(status.state === "reconnecting" || stalls, MINUTE_MS);
  const [open, setOpen] = useState(false);
  const [tab, setTab] = useState<InboxTab>("needs");
  const [fresh, setFresh] = useState<ReadonlySet<string>>(new Set());
  const agentChange = useAgentChangeChoices(slug);
  const items = itemsFor(needs.data ?? [], session.data?.human ?? null);
  const groups = needsYouGroups(slug, items, now);
  const people = peopleText(
    useQuery(needsYouPeopleQuery(slug)).data ?? [],
    now,
  );
  const approvals = goalDecisionLines(slug, goals.data ?? []);
  const pending = (plans.data?.length ?? 0) + approvals.length;
  const count = items.length + pending;
  const note = listNote(listState(needs), groups.length, {
    loading: "Loading what waits for you",
    failed: "Needs you could not load.",
    empty: "Nothing waits for you.",
  });
  const rows = movesByTask(feed);
  const unread = unreadCount(feed);
  // The popover layer sits above the dialog layer, so the Inbox steps aside while one of its dialogs is open and comes back when it closes.
  const [sharedShown, setSharedShown] = useState(false);
  const shown = open && agentChange.asking === null && !sharedShown;
  const sharedCount = items.filter(
    (item) => item.kind === "shared_changed",
  ).length;
  const filesOpener = (line: NeedsYouLine): (() => void) | undefined => {
    const change = line.settle;
    if (change !== null) {
      return () => {
        agentChange.ask("review", change);
      };
    }
    if (line.dismiss !== null) {
      return () => {
        setSharedShown(true);
      };
    }
    return undefined;
  };
  const close = () => {
    setOpen(false);
  };
  const showUpdates = () => {
    setFresh(new Set(feed.filter((e) => e.unread).map((e) => e.task)));
    void notificationStore.refill(slug);
    notificationStore.markRead(slug);
  };
  const changeTab = (next: InboxTab) => {
    setTab(next);
    if (next === "updates") {
      showUpdates();
    } else if (
      items.some(
        (item) => item.kind === "usage_limit" || item.kind === "login_refused",
      )
    ) {
      // Host sign-ins can add or remove a choice without a project event.
      void needs.refetch();
    }
  };
  return (
    <RadixPopover.Root
      open={shown}
      onOpenChange={(next) => {
        if (next) {
          changeTab(inboxTab(count));
        } else if (tab === "updates") {
          notificationStore.markRead(slug);
        }
        setOpen(next);
      }}
    >
      <RadixPopover.Trigger asChild>
        <button
          type="button"
          aria-label={inboxLabel(count, unread)}
          className={cn(
            buttonClasses("quiet", "md"),
            "shrink-0 max-wide:min-h-44 max-wide:px-10",
            focusRing,
          )}
        >
          <InboxIcon aria-hidden="true" size={16} className="wide:hidden" />
          <span className="max-wide:sr-only">Inbox</span>
          {count > 0 ? <Count value={count} /> : null}
        </button>
      </RadixPopover.Trigger>
      <RadixPopover.Portal>
        <RadixPopover.Content
          align="end"
          sideOffset={6}
          collisionPadding={16}
          aria-label="Inbox"
          className="z-pop flex max-h-(--radix-popover-content-available-height) w-inbox max-w-(--width-popover-max) flex-col overflow-hidden rounded-m bg-surface shadow-pop outline-none"
        >
          <RadixTabs.Root
            value={tab}
            onValueChange={(value) => {
              changeTab(value === "updates" ? "updates" : "needs");
            }}
            className="flex min-h-0 flex-col"
          >
            <RadixTabs.List
              aria-label="Inbox"
              className={cn(
                SEGMENT_LIST,
                "mx-12 mt-12 mb-4 shrink-0 flex-nowrap",
              )}
            >
              <RadixTabs.Trigger
                value="needs"
                className={tabClasses(tab === "needs")}
              >
                Needs you
                {count > 0 ? <Count value={count} /> : null}
              </RadixTabs.Trigger>
              <RadixTabs.Trigger
                value="updates"
                className={tabClasses(tab === "updates")}
              >
                Updates
                {newText(unread) === null ? null : (
                  <span className="text-13 font-medium text-text-2">
                    {newText(unread)}
                  </span>
                )}
              </RadixTabs.Trigger>
            </RadixTabs.List>
            <RadixTabs.Content
              value="needs"
              className={cn(
                "min-h-0 overflow-y-auto px-6 pb-10",
                insetFocusRing,
              )}
            >
              {plans.isError ? (
                <PanelNote
                  note={{ failed: true, text: "Plan reviews could not load." }}
                  onRetry={() => void plans.refetch()}
                  className="px-10 py-12"
                />
              ) : null}
              {goals.isError ? (
                <PanelNote
                  note={{
                    failed: true,
                    text: "Goal approvals could not load.",
                  }}
                  onRetry={() => void goals.refetch()}
                  className="px-10 py-12"
                />
              ) : null}
              {approvals.length > 0 ? (
                <section aria-label="Goal approvals">
                  <h3 className="px-10 pt-12 pb-4 font-title text-13 font-semibold text-text-2">
                    Goal approvals
                  </h3>
                  <ul>
                    {approvals.map((line) => (
                      <GoalLine
                        key={line.key}
                        line={line}
                        now={now}
                        onOpen={close}
                      />
                    ))}
                  </ul>
                </section>
              ) : null}
              {plans.data && plans.data.length > 0 ? (
                <section aria-label="Plan reviews">
                  <h3 className="px-10 pt-12 pb-4 font-title text-13 font-semibold text-text-2">
                    Plan reviews
                  </h3>
                  <PlanRows slug={slug} plans={plans.data} onOpen={close} />
                </section>
              ) : null}
              {note &&
              (note.failed ||
                (!pending &&
                  !plans.isError &&
                  !plans.isPending &&
                  !goals.isError &&
                  !goals.isPending)) ? (
                <PanelNote
                  note={note}
                  onRetry={() => void needs.refetch()}
                  className="px-10 py-12"
                />
              ) : (
                groups.map((group) => (
                  <section key={group.id} aria-label={group.title}>
                    <h3 className="px-10 pt-12 pb-4 font-title text-13 font-semibold text-text-2">
                      {group.title}
                    </h3>
                    <ul>
                      {group.lines.map((line) => (
                        <NeedLine
                          key={line.key}
                          line={line}
                          now={now}
                          onOpen={close}
                          onFiles={filesOpener(line)}
                          choices={
                            line.runHref !== null ? (
                              <HrefLink
                                href={line.runHref}
                                onClick={close}
                                className={cn(
                                  "rounded-s text-13 text-text-2 underline underline-offset-2 hover:text-text",
                                  focusRing,
                                )}
                              >
                                Open the check run
                              </HrefLink>
                            ) : line.settle ? (
                              <AgentChangeChoices
                                choices={agentChange}
                                change={line.settle}
                              />
                            ) : line.restart !== null ? (
                              <RestartStalled slug={slug} name={line.restart} />
                            ) : line.setup !== null ? (
                              // A newer failure starts the line's write over, so no result of an older run stays under it.
                              <SetupPreflight
                                key={line.since}
                                slug={slug}
                                setup={line.setup}
                              />
                            ) : line.cleanup !== null ? (
                              <CleanupFailed
                                slug={slug}
                                cleanup={line.cleanup}
                              />
                            ) : line.selection ? (
                              <div className="flex flex-col items-start gap-12">
                                <LimitActions
                                  slug={slug}
                                  provider={line.selection.provider}
                                  selected={line.selection.selected}
                                  accounts={line.switchTo}
                                  waiting={line.waiting}
                                  onNavigate={close}
                                  refreshing={
                                    needs.isFetching ||
                                    needs.isStale ||
                                    needs.isError
                                  }
                                />
                                {line.actions.includes("pause") ? (
                                  <PauseControl
                                    slug={slug}
                                    className="items-start"
                                  />
                                ) : null}
                              </div>
                            ) : line.actions.includes("pause") ? (
                              <PauseControl
                                slug={slug}
                                className="items-start"
                              />
                            ) : line.dismiss === null ? undefined : (
                              <SharedChangeDismiss
                                slug={slug}
                                count={line.dismiss}
                              />
                            )
                          }
                        />
                      ))}
                    </ul>
                  </section>
                ))
              )}
              {people === null || groups.length === 0 ? null : (
                <p className="px-10 pt-12 text-13 text-text-2">
                  Waiting by person: {people}
                </p>
              )}
            </RadixTabs.Content>
            <RadixTabs.Content
              value="updates"
              className={cn("flex min-h-0 flex-col", insetFocusRing)}
            >
              {rows.length === 0 ? (
                <p className="px-16 py-12 text-14 text-text-2">No card moves</p>
              ) : (
                <>
                  <ul className="min-h-0 overflow-y-auto px-6 pt-4 pb-6">
                    {rows.map((row) => (
                      <MovesRow
                        key={row.task}
                        slug={slug}
                        row={row}
                        fresh={fresh.has(row.task)}
                        now={now}
                        onOpen={close}
                      />
                    ))}
                  </ul>
                  <div className="flex shrink-0 justify-end px-12 pt-4 pb-10">
                    <button
                      type="button"
                      onClick={() => {
                        notificationStore.clearAll(slug);
                      }}
                      className={cn(
                        "rounded-s px-6 py-4 font-title text-14 font-semibold text-accent hover:bg-sunken",
                        focusRing,
                      )}
                    >
                      Clear all
                    </button>
                  </div>
                </>
              )}
            </RadixTabs.Content>
          </RadixTabs.Root>
        </RadixPopover.Content>
      </RadixPopover.Portal>
      <AgentChangeDialog choices={agentChange} />
      <SharedFilesDialog
        slug={slug}
        count={sharedCount}
        now={now}
        open={sharedShown}
        onClose={() => {
          setSharedShown(false);
        }}
      />
    </RadixPopover.Root>
  );
}
