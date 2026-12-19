import {
  useMutation,
  useQuery,
  useQueryClient,
  useSuspenseQuery,
} from "@tanstack/react-query";
import { useRouter } from "@tanstack/react-router";
import {
  ArrowLeft,
  MessageSquarePlus,
  MessagesSquare,
  Search,
  SearchX,
} from "lucide-react";
import { useState } from "react";
import { keys } from "@/api/keys";
import {
  answerAsk,
  mainThreadsQuery,
  sendMessage,
  type NewMessage,
  type ThreadView,
} from "@/api/messages";
import { olderNotListed } from "@/api/pages";
import { pendingPlansQuery } from "@/api/planCandidates";
import {
  messagesQuery,
  needsYouQuery,
  sessionQuery,
  threadQuery,
  workersQuery,
} from "@/api/queries";
import { HrefLink } from "@/app/HrefLink";
import { Count } from "@/components/badge/Chip";
import { buttonClasses } from "@/components/button/buttonStyles";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { useMediaQuery } from "@/lib/pageState";
import { pinKey, pinnedKey, type Pin } from "@/lib/pin";
import { IconButton } from "@/components/button/Button";
import { Tooltip } from "@/components/overlay/Tooltip";
import { EmptyPanel } from "@/components/states/EmptyPanel";
import { ErrorBanner } from "@/components/states/ErrorBanner";
import { Skeleton } from "@/components/states/Skeleton";
import { projectPath } from "@/routes/paths";
import { ChatList } from "./ChatList";
import { answeredKeys } from "./answered";
import { ChatPanel } from "./ChatPanel";
import { groupChats } from "./chats";
import {
  chatCount,
  filterOptions,
  filterThreads,
  findThread,
  searchThreads,
  showOptions,
  withShow,
  type ThreadFilter,
} from "./filters";
import { FeedbackDialog } from "./FeedbackDialog";
import { MainComposer } from "./MainComposer";
import {
  isMissingThread,
  mainOffer,
  missingChatTitle,
  openChat,
  visibleChats,
} from "./openThread";
import { messagesHref, type MessagesSearch } from "./search";
import { openAskIds } from "./sets";
import { ThreadFilterMenu } from "./ThreadFilterMenu";
import { paneShown, WIDE_LAYOUT } from "./readGate";

interface MessagesScreenProps {
  slug: string;
  search: MessagesSearch;
}

/** A human's own conversations can occur in both pages, while another person's may only be in the shared list. */
function withShared(personal: ThreadView[], shared?: ThreadView[]) {
  if (!shared?.length) return personal;
  const byId = new Map(personal.map((thread) => [thread.id, thread]));
  for (const thread of shared) {
    const current = byId.get(thread.id);
    // Prefer the personal projection for the same history, including its delivery receipts.
    if (!current || thread.messages.length > current.messages.length) {
      byId.set(thread.id, thread);
    }
  }
  return [...byId.values()];
}

export function MessagesScreen({ slug, search }: MessagesScreenProps) {
  const { data: listing, dataUpdatedAt } = useSuspenseQuery(
    messagesQuery(slug),
  );
  const router = useRouter();
  const queryClient = useQueryClient();
  const session = useQuery(sessionQuery()).data;
  const you = session?.human ?? null;
  const shared = useQuery({
    ...mainThreadsQuery(slug),
    enabled: session?.authenticated === true && you !== null,
  });
  const data = withShared(listing.items, shared.data?.items);
  const now = Math.max(dataUpdatedAt, shared.dataUpdatedAt);
  const plans = useQuery(pendingPlansQuery(slug)).data;
  const offer = mainOffer(useQuery(workersQuery(slug)));
  const [feedback, setFeedback] = useState(false);
  const [receipt, setReceipt] = useState<{
    slug: string;
    human: string | null;
    thread: string;
    id: string;
  } | null>(null);
  const [query, setQuery] = useState("");
  const send = useMutation({
    mutationFn: (input: NewMessage) => sendMessage(slug, input),
    // The daemon's answer decides whether a thread still awaits a human, so the list is refetched rather than patched.
    onSuccess: () =>
      queryClient.invalidateQueries({ queryKey: keys.messages(slug) }),
  });
  // The card stays pending until the reads that show the set are read again, so the set leaves only once the daemon closed it.
  const answer = useMutation({
    mutationFn: async (input: { ask: string; answers: string[] }) => {
      await answerAsk(slug, input.ask, input.answers);
      await Promise.all(
        answeredKeys(slug, { ask: input.ask }).map((queryKey) =>
          queryClient.invalidateQueries({ queryKey }),
        ),
      );
    },
  });
  const openAsks = openAskIds(useQuery(needsYouQuery(slug)).data ?? [], you);

  const filter: ThreadFilter = {
    agent: search.agent,
    task: search.task,
    proposal: search.proposal,
    waiting: search.waiting,
    questions: search.questions,
    mine: search.mine,
  };
  const missing =
    search.thread !== undefined && findThread(data, search.thread) === null
      ? search.thread
      : null;
  // A thread the listing did not reach is read on its own and joins the chat of its agent.
  const unlisted = useQuery({
    ...threadQuery(slug, missing ?? ""),
    enabled: missing !== null,
  });
  const all =
    missing !== null && unlisted.data ? [...data, unlisted.data] : data;
  const chats = groupChats(all);
  const kept = filterThreads(all, filter, you, openAsks);
  const visible = visibleChats(chats, kept);
  const shown = visibleChats(visible, searchThreads(kept, query));
  // The pane keeps the chat it showed while the address and the filters stay the same, so a message in another chat does not move it.
  const scope = messagesHref(slug, search);
  const [pin, setPin] = useState<Pin | null>(null);
  const target = openChat(
    all,
    chats,
    visible,
    search,
    pinnedKey(pin, scope),
    offer === "compose",
  );
  // Nothing is pinned before the main setting is read, so the newest main thread can still become the default once it is.
  const pinned = pinKey(
    pin,
    scope,
    target.kind === "listed" && offer !== "checking"
      ? (target.chat?.key ?? null)
      : null,
  );
  if (pinned !== pin) setPin(pinned);
  const composing = search.main === true;
  const open = !composing && target.kind === "listed" ? target.chat : null;
  const requested = composing ? "main" : (search.thread ?? search.chat);
  const paneOnScreen = paneShown(requested, useMediaQuery(WIDE_LAYOUT));
  const listHref = messagesHref(slug, filter);

  function go(next: MessagesSearch) {
    void router.navigate({ href: messagesHref(slug, next) });
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col items-stretch overflow-hidden lg:flex-row">
      <div
        className={cn(
          "min-h-0 flex-1 flex-col lg:flex lg:w-thread-list lg:flex-none lg:bg-surface",
          requested === undefined ? "flex" : "hidden",
        )}
      >
        <h1 className="sr-only">Messages</h1>
        <div className="flex shrink-0 flex-col gap-10 px-16 pt-12 pb-6 lg:pt-16 lg:pb-8">
          <div className="flex items-center gap-8">
            <label className="flex min-w-0 flex-1 items-center gap-8 rounded-s bg-fill px-12 py-9 has-[input:focus-visible]:outline-2 has-[input:focus-visible]:outline-offset-2 has-[input:focus-visible]:outline-accent max-sm:min-h-44">
              <Search
                aria-hidden="true"
                size={16}
                className="shrink-0 text-text-2"
              />
              <input
                type="search"
                aria-label="Search chats"
                placeholder="Search chats, agents, tasks"
                value={query}
                onChange={(event) => {
                  setQuery(event.target.value);
                }}
                className="min-w-0 flex-1 bg-transparent text-15 leading-tight text-text outline-none placeholder:text-text-2"
              />
            </label>
            <Tooltip content="Send feedback">
              <IconButton
                aria-label="Send feedback"
                variant="quiet"
                className="max-sm:size-44"
                onClick={() => {
                  setFeedback(true);
                }}
              >
                <MessageSquarePlus aria-hidden="true" size={16} />
              </IconButton>
            </Tooltip>
          </div>
          <div className="flex items-center justify-between gap-8">
            <ThreadFilterMenu
              filter={filter}
              shows={showOptions(you, openAsks.size)}
              options={filterOptions(data)}
              onShow={(next) => {
                go(withShow(filter, next));
              }}
              onNarrow={(key, value) => {
                go({
                  ...filter,
                  [key]: value,
                });
              }}
            />
            <p className="shrink-0 text-13 text-text-2">
              {chatCount(shown.length)}
            </p>
          </div>
          <div className="flex flex-wrap items-center justify-between gap-8">
            {offer === "compose" ? (
              <HrefLink
                href={messagesHref(slug, { main: true })}
                aria-current={composing ? "page" : undefined}
                className={cn(
                  buttonClasses("primary", "sm"),
                  focusRing,
                  "max-sm:min-h-44",
                )}
              >
                <MessageSquarePlus aria-hidden="true" size={16} />
                Message main
              </HrefLink>
            ) : null}
            <HrefLink
              href={projectPath(slug, "plan-reviews")}
              className={cn(
                "inline-flex items-center gap-6 rounded-s text-14 font-semibold text-accent hover:underline max-sm:min-h-44",
                focusRing,
              )}
            >
              Plan reviews
              {plans?.length ? <Count value={plans.length} /> : null}
            </HrefLink>
          </div>
        </div>
        <div className="flex min-h-0 flex-1 flex-col overflow-y-auto px-8 pt-4 pb-16">
          {shared.isError ? (
            <ErrorBanner
              title="Shared main threads could not load."
              message="Your own messages are still shown."
              onRetry={() => void shared.refetch()}
            />
          ) : null}
          {shown.length === 0 ? (
            <div className="px-8 py-8">
              <EmptyPanel
                icon={MessagesSquare}
                className="lg:bg-fill"
                title={
                  data.length === 0 ? "No messages yet" : "No chat matches"
                }
              >
                {data.length === 0
                  ? offer === "compose"
                    ? "Start a thread with main or send feedback on a task."
                    : "Send feedback on a task to start a thread."
                  : "Change or clear the search and the filters to see more chats."}
              </EmptyPanel>
            </div>
          ) : (
            <ChatList
              chats={shown}
              selected={paneOnScreen ? (open?.key ?? null) : null}
              now={now}
              you={you}
              open={openAsks}
              hrefOf={(chat) =>
                messagesHref(
                  slug,
                  chat.threads[0]?.main
                    ? { ...filter, thread: chat.threads[0].id }
                    : chat.agent === null
                      ? { ...filter, thread: chat.key }
                      : { ...filter, chat: chat.key },
                )
              }
            />
          )}
          {shared.data?.more ? (
            <p className="px-12 pt-12 text-13 text-text-2">
              {olderNotListed(shared.data.items.length, "shared main threads")}
            </p>
          ) : null}
          {listing.more ? (
            <p className="px-12 pt-12 text-13 text-text-2">
              {olderNotListed(listing.items.length, "threads")}
            </p>
          ) : null}
        </div>
      </div>
      <div
        className={cn(
          "min-h-0 min-w-0 flex-1 flex-col lg:flex",
          requested === undefined ? "hidden" : "flex",
        )}
      >
        {composing ? (
          <section
            aria-label="Main"
            className="flex min-h-0 flex-1 flex-col overflow-y-auto bg-bg pb-12"
          >
            <header className="flex items-center gap-8 px-12 py-12 lg:px-28 lg:pt-20">
              <HrefLink
                href={listHref}
                aria-label="Back to chats"
                className={cn(
                  buttonClasses("quiet", "md"),
                  focusRing,
                  "lg:hidden",
                )}
              >
                <ArrowLeft aria-hidden="true" size={20} />
              </HrefLink>
              <h2 className="font-title text-16 font-semibold text-text lg:text-21">
                Main
              </h2>
            </header>
            {offer === "compose" ? (
              <>
                <p className="mb-auto max-w-measure px-16 pb-16 text-15 text-text-2 lg:px-28">
                  Start a project conversation without a task. Anyone on this
                  project can read and reply.
                </p>
                <MainComposer
                  slug={slug}
                  thread={null}
                  onSent={({ id, thread }) => {
                    setReceipt({ slug, human: you, id, thread });
                    go({ thread });
                  }}
                />
              </>
            ) : offer === "personal" ? (
              <p className="max-w-measure px-16 pb-16 text-15 text-text-2 lg:px-28">
                This project uses a personal main session. Talk with main in its
                terminal, or send feedback on a task.
              </p>
            ) : (
              <p
                role="status"
                className="px-16 pb-16 text-15 text-text-2 lg:px-28"
              >
                Checking main…
              </p>
            )}
          </section>
        ) : target.kind === "listed" ? null : (
          <div className="flex min-h-0 flex-1 flex-col gap-8 p-16 lg:p-28">
            <HrefLink
              href={listHref}
              className={cn(
                buttonClasses("quiet", "md"),
                focusRing,
                "self-start lg:hidden",
              )}
            >
              <ArrowLeft aria-hidden="true" size={15} />
              Chats
            </HrefLink>
            {target.kind === "unlisted" ? (
              <>
                {receipt?.slug === slug &&
                receipt.human === you &&
                receipt.thread === target.id ? (
                  <p role="status" className="text-14 text-text">
                    Saved {receipt.id}
                  </p>
                ) : null}
                <UnlistedThread
                  id={target.id}
                  error={unlisted.error}
                  onRetry={() => void unlisted.refetch()}
                />
              </>
            ) : (
              <EmptyPanel icon={SearchX} title={missingChatTitle(target.key)}>
                No message of the project is between you and this agent.
              </EmptyPanel>
            )}
          </div>
        )}
        {open ? (
          <ChatPanel
            key={`${slug} ${open.key} ${search.thread ?? ""}`}
            plans={plans}
            slug={slug}
            chat={open}
            link={search.thread}
            now={now}
            backHref={listHref}
            shown={paneOnScreen}
            open={openAsks}
            onReply={async (replyTo, body) => {
              await send.mutateAsync({ reply_to: replyTo, body });
            }}
            onAnswer={async (ask, answers) => {
              await answer.mutateAsync({ ask, answers });
            }}
          />
        ) : null}
      </div>
      <FeedbackDialog
        slug={slug}
        open={feedback}
        onOpenChange={setFeedback}
        onSend={async (task, body) => {
          const sent = await send.mutateAsync({ task, body });
          // A set filter could hide the new thread, so the screen opens it with none.
          go({ thread: sent.thread });
        }}
      />
    </div>
  );
}

function UnlistedThread({
  id,
  error,
  onRetry,
}: {
  id: string;
  error: unknown;
  onRetry: () => void;
}) {
  if (isMissingThread(error)) {
    return (
      <EmptyPanel icon={SearchX} title={`${id} does not exist`}>
        The project has no such message.
      </EmptyPanel>
    );
  }
  if (error !== null) {
    return (
      <ErrorBanner
        title="The thread could not load."
        message="The daemon did not answer."
        onRetry={onRetry}
      />
    );
  }
  return <Skeleton className="flex-1" />;
}

export function MessagesPending() {
  return (
    <div className="flex flex-col gap-16 p-16 lg:flex-row">
      <Skeleton className="lg:w-thread-list lg:shrink-0" />
      <Skeleton className="flex-1" />
    </div>
  );
}
