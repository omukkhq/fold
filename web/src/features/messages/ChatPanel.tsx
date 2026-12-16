import { PersonList, PersonName } from "@/people/PersonName";
import { zodResolver } from "@hookform/resolvers/zod";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  Fragment,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { Controller, useForm } from "react-hook-form";
import {
  ArrowLeft,
  ClipboardList,
  GitPullRequest,
  SquareKanban,
  type LucideIcon,
} from "lucide-react";
import { HrefLink } from "@/app/HrefLink";
import { markThreadRead } from "@/api/messages";
import type { PlanSummary } from "@/api/planCandidates";
import { sessionQuery } from "@/api/queries";
import { IdLink } from "@/components/id/IdLink";
import { useChatPlans } from "@/features/plan-reviews/ChatPlans";
import type { IdKind } from "@/format/ids";
import { failureText } from "@/format/failure";
import { cn } from "@/lib/cn";
import { focusRing, insetFocusRing } from "@/lib/focus";
import { useMediaQuery, usePageVisible } from "@/lib/pageState";
import { idHref } from "@/routes/paths";
import {
  aboutOptions,
  aboutValue,
  chatReplyTarget,
  replyHint,
} from "./chatReply";
import {
  chatMessages,
  chatName,
  chatParticipants,
  headerContexts,
  messageContext,
  threadsByMessage,
  type AgentChat,
} from "./chats";
import { replySchema, type ReplyValues } from "./compose";
import { withDays } from "./days";
import { unreadBy } from "./delivery";
import { replyPlaceholder } from "./filters";
import {
  browserSizeObserver,
  followNewest,
  followResizes,
  isFollowing,
  toBottom,
  toMessage,
} from "./follow";
import { answeredKeys, markResetDue, threadCanMarkAnswered } from "./answered";
import { useMarkAnsweredBar } from "./MarkAnswered";
import { MessageItem } from "./MessageItem";
import { MainComposer } from "./MainComposer";
import { chatAnchor } from "./openThread";
import { chosenAnswers } from "./question";
import { QuestionSetCard } from "./QuestionSetCard";
import { readsDue, WIDE_LAYOUT } from "./readGate";
import { ReplyBox } from "./ReplyBox";
import {
  alreadyAnswered,
  answeredAway,
  chatSets,
  leftText,
  markScope,
} from "./sets";

interface ChatPanelProps {
  slug: string;
  chat: AgentChat;
  plans?: PlanSummary[];
  /** The thread or message the address names; the chat opens at it. */
  link?: string;
  now: number;
  /** The asks that wait for the signed-in human, as Needs you lists them. */
  open: ReadonlySet<string>;
  /** Resolves once the daemon has taken the reply; rejects with its error. */
  onReply: (replyTo: string, body: string) => Promise<void>;
  /** Resolves once the daemon has stored the one reply with every answer of the set and the screen read the asks again; rejects with its error. */
  onAnswer: (ask: string, answers: string[]) => Promise<void>;
  /** The chat list's address, for the back arrow at phone width. */
  backHref?: string;
  /** The pane is on the screen; a hidden pane marks nothing read. */
  shown?: boolean;
}

const CONTEXT_ICONS: Partial<Record<IdKind, LucideIcon>> = {
  task: SquareKanban,
  proposal: GitPullRequest,
  request: ClipboardList,
};

/** A task, proposal or request the chat is about, as its icon and id. */
function SubjectLink({
  slug,
  kind,
  id,
}: {
  slug: string;
  kind: IdKind;
  id: string;
}) {
  const Icon = CONTEXT_ICONS[kind] ?? SquareKanban;
  return (
    <IdLink
      href={idHref(slug, kind, id)}
      className="inline-flex items-center gap-5 font-medium"
    >
      <Icon aria-hidden="true" size={14} className="shrink-0" />
      {id}
    </IdLink>
  );
}

/** Every message between the signed-in human and one agent, across its threads, with the oldest question set that waits for an answer on a card above the reply box. */
export function ChatPanel({
  slug,
  chat,
  plans,
  link,
  now,
  open,
  onReply,
  onAnswer,
  backHref,
  shown = true,
}: ChatPanelProps) {
  const you = useQuery(sessionQuery()).data?.human ?? null;
  const messages = chatMessages(chat);
  const threadOf = threadsByMessage(chat);
  const review = useChatPlans(slug, plans);
  const newest = messages.at(-1)?.id ?? null;
  const [anchor] = useState(() => chatAnchor(chat, link, open));
  const mainThread = chat.threads[0]?.main ? chat.threads[0] : null;
  const sets = useMemo(
    () => (mainThread && !you ? [] : chatSets(chat, open)),
    [chat, mainThread, open, you],
  );
  const current = sets[0] ?? null;
  const [aboutState, setAbout] = useState<string | null>(null);
  // The reply thread is fixed once shown, so a new thread or set elsewhere never redirects typed text; only the person's choice moves it.
  const about = aboutValue(chat, current, aboutState);
  if (about !== aboutState) setAbout(about);
  // The line that stays once the shown set has left, until the person starts on the next one.
  const [left, setLeft] = useState<{ sent: boolean } | null>(null);
  const target = chatReplyTarget(chat, you, current, about, open);
  const options = aboutOptions(chat);
  // Other humans can have outstanding asks in this same shared thread. Never
  // fall back to closing the whole thread when our own card is absent.
  const scope = markScope(
    current,
    mainThread ? undefined : chat.threads.find(threadCanMarkAnswered),
  );
  const markableId = scope?.ask ?? scope?.thread ?? null;
  const mark = useMarkAnsweredBar(slug, scope ?? { thread: "" });
  const resetMark = mark.reset;
  const offered = useRef(markableId);
  useEffect(() => {
    if (markResetDue(offered.current, markableId)) resetMark();
    if (markableId !== null) offered.current = markableId;
  }, [markableId, resetMark]);
  const visible = usePageVisible();
  const wide = useMediaQuery(WIDE_LAYOUT);

  // The `message.acknowledged` event of each call refreshes the chat.
  const marked = useRef(new Map<string, string>());
  useEffect(() => {
    const unread = chat.threads.flatMap((t) => {
      const id = unreadBy(t.messages, you);
      return id === null ? [] : [{ thread: t.id, unread: id }];
    });
    for (const call of readsDue(unread, shown, visible, marked.current)) {
      marked.current.set(call.thread, call.unread);
      markThreadRead(slug, call.thread).catch(() => undefined);
    }
  }, [slug, chat.threads, you, shown, visible]);

  const {
    control,
    handleSubmit,
    reset,
    setError,
    formState: { errors, isSubmitting },
  } = useForm<ReplyValues>({
    resolver: zodResolver(replySchema),
    defaultValues: { body: "" },
  });

  const scroller = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLOListElement>(null);
  const following = useRef(true);
  const anchored = useRef(false);
  // A chat opens at the linked message, else at its newest; a new message scrolls into view only for a reader at the bottom.
  useLayoutEffect(() => {
    const box = scroller.current;
    if (!box) return;
    if (!anchored.current) {
      anchored.current = true;
      const at =
        anchor === null || anchor === newest
          ? null
          : box.querySelector(`[data-message="${anchor}"]`);
      if (at instanceof HTMLElement) {
        toMessage(box, at.offsetTop);
        following.current = false;
        return;
      }
    }
    if (following.current) {
      toBottom(box);
    }
  }, [anchor, newest, messages.length]);
  useEffect(() => {
    const box = scroller.current;
    const list = content.current;
    if (!box || !list) {
      return undefined;
    }
    return followResizes(box, [box, list], following, browserSizeObserver);
  }, []);

  // The new message may render before or after the send resolves; the layout effect covers the later case.
  const reply = async (replyTo: string, body: string) => {
    await onReply(replyTo, body);
    followNewest(scroller.current, following);
  };

  const cardHeading = useRef<HTMLHeadingElement>(null);
  const replyBox = useRef<HTMLTextAreaElement | null>(null);
  // The set leaves while its answer is still in flight, because the screen reads the asks again before the send resolves.
  const sending = useRef<string | null>(null);
  // An answered set leaves with the control that sent it and drops the focus; the next set, else the reply box, takes it.
  const currentId = current?.message.id ?? null;
  const shownSet = useRef(currentId);
  useEffect(() => {
    const before = shownSet.current;
    shownSet.current = currentId;
    if (!answeredAway(before, sets)) return;
    setLeft({ sent: sending.current === before });
    sending.current = null;
    const active = document.activeElement;
    if (active !== null && active !== document.body) return;
    if (currentId === null) {
      replyBox.current?.focus();
    } else {
      cardHeading.current?.focus();
    }
  }, [currentId, sets]);

  const queryClient = useQueryClient();
  const answer = async (ask: string, answers: string[]) => {
    sending.current = ask;
    try {
      await onAnswer(ask, answers);
    } catch (error) {
      sending.current = null;
      if (alreadyAnswered(error)) {
        for (const queryKey of answeredKeys(slug, { ask })) {
          void queryClient.invalidateQueries({ queryKey });
        }
      }
      throw error;
    }
    followNewest(scroller.current, following);
  };

  const send = async ({ body }: ReplyValues) => {
    if (!target) {
      return;
    }
    try {
      await reply(target.replyTo, body.trim());
      reset();
    } catch (error) {
      setError("root", { message: `Not sent: ${failureText(error)}` });
    }
  };

  const name = mainThread ? `Main · ${mainThread.id}` : chatName(chat);
  const contexts = headerContexts(chat);
  const chosen = new Set(chat.threads.flatMap((t) => [...chosenAnswers(t)]));
  const replyThread = target?.thread ?? chat.threads[0];
  return (
    <section
      aria-label={name}
      className="flex min-h-0 min-w-0 flex-1 flex-col bg-bg"
    >
      <header className="flex shrink-0 items-start gap-6 bg-surface py-8 pr-12 pl-6 lg:gap-16 lg:bg-transparent lg:px-28 lg:pt-20 lg:pb-12">
        {backHref === undefined ? null : (
          <HrefLink
            href={backHref}
            aria-label="Back to chats"
            className={cn(
              "grid size-44 shrink-0 place-items-center rounded-m text-text hover:bg-sunken lg:hidden",
              focusRing,
            )}
          >
            <ArrowLeft aria-hidden="true" size={20} />
          </HrefLink>
        )}
        <div className="flex min-w-0 flex-1 flex-col gap-4 max-lg:py-4 lg:gap-6">
          <h2 className="line-clamp-2 font-title text-16 leading-tight font-semibold text-text lg:line-clamp-none lg:max-w-measure lg:text-21">
            {mainThread || chat.agent === null ? (
              name
            ) : (
              <PersonName name={chat.agent} />
            )}
          </h2>
          <p className="flex flex-wrap items-center gap-x-10 gap-y-2 text-13 lg:gap-x-14 lg:gap-y-4 lg:text-14">
            {contexts.shown.map((context) => (
              <SubjectLink
                key={context.id}
                slug={slug}
                kind={context.kind}
                id={context.id}
              />
            ))}
            {contexts.more === 0 ? null : (
              <span className="text-text-2 tabular-nums">
                <span aria-hidden="true">+{contexts.more}</span>
                <span className="sr-only">{contexts.more} more</span>
              </span>
            )}
            <span className="text-text">
              <PersonList
                names={chatParticipants(chat)}
                you={you}
                youWord
                nameClassName="text-13 lg:text-14"
              />
            </span>
          </p>
        </div>
        {scope === null ? null : (
          <div className="flex shrink-0 items-start gap-8">{mark.button}</div>
        )}
      </header>
      {mark.lines === null ? null : (
        <div className="flex shrink-0 flex-col gap-2 bg-surface px-12 pb-8 lg:bg-transparent lg:px-28">
          {mark.lines}
        </div>
      )}

      <div
        ref={scroller}
        onScroll={(event) => {
          following.current = isFollowing(event.currentTarget);
        }}
        role="region"
        aria-label="Messages"
        tabIndex={0}
        className={cn(
          "relative flex min-h-0 flex-1 flex-col overflow-y-auto px-16 lg:px-28",
          insetFocusRing,
        )}
      >
        <ol
          ref={content}
          className="mt-auto flex w-full max-w-thread-column flex-col gap-18 pt-14 pb-12 lg:gap-24 lg:pt-6 lg:pb-20"
        >
          {withDays(messages, now).map((item) => {
            if (item.kind === "day") {
              return (
                <li
                  key={item.key}
                  className="font-title text-13 leading-tight font-semibold text-text-2"
                >
                  {item.label}
                </li>
              );
            }
            const thread = threadOf.get(item.message.id);
            if (thread === undefined) return null;
            const queued = sets.findIndex(
              (q) => q.message.id === item.message.id,
            );
            return (
              <Fragment key={item.key}>
                <MessageItem
                  slug={slug}
                  thread={thread}
                  message={item.message}
                  now={now}
                  you={you}
                  chosen={chosen.has(item.message.id)}
                  context={messageContext(item.message, thread)}
                  docked={queued < 0 ? null : queued === 0 ? "shown" : "queued"}
                  onDock={() => {
                    cardHeading.current?.focus();
                  }}
                />
                {review.cardsFor(item.message.id)}
              </Fragment>
            );
          })}
        </ol>
      </div>

      {review.dialog}
      {left === null ? null : (
        <p
          role="status"
          className={cn(
            "shrink-0 px-16 pb-6 text-14 lg:px-28",
            left.sent ? "text-ok" : "text-text-2",
          )}
        >
          {leftText(left.sent)}
        </p>
      )}
      {current === null ? null : (
        <QuestionSetCard
          key={current.message.id}
          slug={slug}
          set={current}
          more={sets.length - 1}
          headingRef={cardHeading}
          onAnswer={answer}
          onStart={() => {
            setLeft(null);
          }}
        />
      )}

      {mainThread ? (
        <MainComposer
          slug={slug}
          thread={mainThread}
          hint={replyHint(mainThread, open)}
          boxRef={(element) => {
            replyBox.current = element;
          }}
          onSent={() => {
            followNewest(scroller.current, following);
          }}
        />
      ) : (
        <Controller
          control={control}
          name="body"
          render={({ field }) => (
            <ReplyBox
              slug={slug}
              value={field.value}
              onValueChange={field.onChange}
              onBlur={field.onBlur}
              boxRef={(element) => {
                replyBox.current = element;
                field.ref(element);
              }}
              placeholder={
                replyThread === undefined
                  ? "Reply…"
                  : replyPlaceholder(replyThread, wide)
              }
              pending={isSubmitting}
              answering={target?.answers?.sender ?? null}
              hint={replyHint(target?.thread ?? null, open)}
              about={
                options.length < 2 ? null : (
                  <label className="flex min-w-0 flex-1 items-center gap-6 sm:flex-none">
                    <span className="shrink-0">About</span>
                    <select
                      value={about ?? ""}
                      disabled={isSubmitting}
                      onChange={(event) => {
                        setAbout(event.target.value);
                      }}
                      className={cn(
                        "min-w-0 flex-1 truncate rounded-s bg-fill px-8 py-3 text-13 text-text max-sm:min-h-44 sm:flex-none",
                        focusRing,
                      )}
                    >
                      {options.map((option) => (
                        <option key={option.value} value={option.value}>
                          {option.label}
                        </option>
                      ))}
                    </select>
                  </label>
                )
              }
              invalid={errors.body?.message ?? null}
              failure={errors.root?.message ?? null}
              onSubmit={(event) => void handleSubmit(send)(event)}
            />
          )}
        />
      )}
    </section>
  );
}
