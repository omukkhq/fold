import * as RadixTabs from "@radix-ui/react-tabs";
import {
  useInfiniteQuery,
  useIsFetching,
  useQueryClient,
} from "@tanstack/react-query";
import { ArrowDownToLine, RefreshCw, Search } from "lucide-react";
import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import type { LogRead } from "@/api/checkLog";
import { apiErrorCode } from "@/api/errors";
import { keys } from "@/api/keys";
import type { CheckRun } from "@/api/proposals";
import { checkLogQuery } from "@/api/queries";
import { Button } from "@/components/button/Button";
import { TextField } from "@/components/form/controls";
import {
  SEGMENT_LIST,
  segmentClasses,
} from "@/components/segments/segmentStyles";
import { Tooltip } from "@/components/overlay/Tooltip";
import { EmptyPanel } from "@/components/states/EmptyPanel";
import { FailurePanel } from "@/components/states/FailurePanel";
import { Skeleton } from "@/components/states/Skeleton";
import { isFollowing, toBottom } from "@/features/messages/follow";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { refreshCheckRunNow, watchLiveLog } from "@/live/checkOutput";
import { LogBox } from "./LogBox";
import {
  isLogView,
  joinPages,
  LOG_VIEWS,
  noLines,
  NOT_WHOLE_NOTE,
  parseRange,
  parseSearch,
  readSummary,
  runningLog,
  startRead,
  type LogViewKey,
} from "./logView";

export function ReadFailure({
  error,
  onRetry,
}: {
  error: unknown;
  onRetry: () => void;
}) {
  return (
    <FailurePanel
      title="The log could not be read."
      text="The daemon answered with an error. Nothing is lost; try again."
      code={apiErrorCode(error)}
      action={
        <Button
          size="sm"
          icon={<RefreshCw aria-hidden="true" size={14} />}
          onClick={onRetry}
        >
          Retry
        </Button>
      }
    />
  );
}

/**
 * The output so far of the running command. While `Following the end` is on, it stays at its newest line and the run is read again as its output notices arrive, at most once in `LIVE_LOG_INTERVAL_MS`. Scrolling up turns following off; only the toggle turns it on again.
 */
export function LiveLog({
  slug,
  run,
  running,
  wait,
}: {
  slug: string;
  run: string;
  running: NonNullable<CheckRun["running"]>;
  /** Why the command has written nothing: the wait before it starts. */
  wait: string | null;
}) {
  const queryClient = useQueryClient();
  const box = useRef<HTMLDivElement>(null);
  const [following, setFollowing] = useState(true);
  const reading =
    useIsFetching({ queryKey: keys.checkRun(slug, run), exact: true }) > 0;
  useEffect(
    () => watchLiveLog(queryClient, slug, run, following),
    [queryClient, slug, run, following],
  );
  useLayoutEffect(() => {
    if (following && box.current) toBottom(box.current);
  }, [running.log, following]);
  const text = runningLog(running);
  return (
    <div className="flex min-w-0 flex-col gap-8">
      <div className="flex flex-wrap items-center gap-8">
        <Tooltip content="Keep the newest line in view and read the output as it arrives.">
          <Button
            size="sm"
            aria-pressed={following}
            icon={<ArrowDownToLine aria-hidden="true" size={14} />}
            onClick={() => {
              setFollowing(!following);
            }}
          >
            Following the end
          </Button>
        </Tooltip>
        <Tooltip content="Read the output now.">
          <Button
            size="sm"
            icon={<RefreshCw aria-hidden="true" size={14} />}
            pending={reading}
            pendingLabel="Reading…"
            onClick={() => {
              refreshCheckRunNow(queryClient, slug, run);
            }}
          >
            Refresh
          </Button>
        </Tooltip>
      </div>
      {text.lines.length === 0 ? (
        <EmptyPanel title="No output yet">
          {wait ?? "The command has written nothing so far."}
        </EmptyPanel>
      ) : (
        <LogBox
          ref={box}
          text={text}
          label={`Output of ${running.name} so far`}
          className="max-h-(--height-preview) overflow-y-auto"
          onScroll={(element) => {
            if (!isFollowing(element)) setFollowing(false);
          }}
        />
      )}
    </div>
  );
}

/** The lines one read of an ended command's whole log selects, a page at a time. */
function ReadLog({
  slug,
  run,
  read,
}: {
  slug: string;
  run: string;
  read: LogRead;
}) {
  const query = useInfiniteQuery(checkLogQuery(slug, run, read));
  if (query.isPending) return <Skeleton />;
  if (!query.data) {
    return (
      <ReadFailure error={query.error} onRetry={() => void query.refetch()} />
    );
  }
  const joined = joinPages(query.data.pages);
  if (joined.lines.length === 0) {
    const empty = noLines(joined);
    return <EmptyPanel title={empty.title}>{empty.text}</EmptyPanel>;
  }
  return (
    <div className="flex min-w-0 flex-col gap-8">
      <p role="status" className="text-13 text-text-2">
        {readSummary(joined)}
      </p>
      <LogBox
        text={{
          lines: joined.lines,
          numbered: true,
          note: joined.whole ? null : NOT_WHOLE_NOTE,
        }}
      />
      {query.isFetchNextPageError ? (
        <ReadFailure
          error={query.error}
          onRetry={() => void query.fetchNextPage()}
        />
      ) : query.hasNextPage ? (
        <Button
          size="sm"
          className="self-start"
          pending={query.isFetchingNextPage}
          pendingLabel="Reading…"
          onClick={() => void query.fetchNextPage()}
        >
          Show more
        </Button>
      ) : null}
    </div>
  );
}

function ReadForm({
  onSubmit,
  children,
}: {
  onSubmit: () => void;
  children: ReactNode;
}) {
  return (
    <form
      noValidate
      className="flex flex-wrap items-start gap-12"
      onSubmit={(event) => {
        event.preventDefault();
        onSubmit();
      }}
    >
      {children}
    </form>
  );
}

function RangeLog({
  slug,
  run,
  check,
}: {
  slug: string;
  run: string;
  check: string;
}) {
  const [from, setFrom] = useState("");
  const [to, setTo] = useState("");
  const [errors, setErrors] = useState<{ from?: string; to?: string }>({});
  const [read, setRead] = useState<LogRead | null>(null);
  return (
    <div className="flex min-w-0 flex-col gap-12">
      <ReadForm
        onSubmit={() => {
          const input = parseRange(check, from, to);
          setErrors("errors" in input ? input.errors : {});
          setRead("read" in input ? input.read : null);
        }}
      >
        <TextField
          label="First line"
          inputMode="numeric"
          value={from}
          error={errors.from}
          onChange={(event) => {
            setFrom(event.target.value);
          }}
        />
        <TextField
          label="Last line"
          inputMode="numeric"
          value={to}
          error={errors.to}
          hint="Empty: read on from the first line."
          onChange={(event) => {
            setTo(event.target.value);
          }}
        />
        <Button type="submit" className="mt-22">
          Show lines
        </Button>
      </ReadForm>
      {read === null ? null : <ReadLog slug={slug} run={run} read={read} />}
    </div>
  );
}

function SearchLog({
  slug,
  run,
  check,
}: {
  slug: string;
  run: string;
  check: string;
}) {
  const [text, setText] = useState("");
  const [error, setError] = useState<string>();
  const [read, setRead] = useState<LogRead | null>(null);
  return (
    <div className="flex min-w-0 flex-col gap-12">
      <ReadForm
        onSubmit={() => {
          const input = parseSearch(check, text);
          setError("error" in input ? input.error : undefined);
          setRead("read" in input ? input.read : null);
        }}
      >
        <TextField
          label="Text to find"
          value={text}
          error={error}
          hint="Matches the exact text, upper and lower case included."
          onChange={(event) => {
            setText(event.target.value);
          }}
        />
        <Button
          type="submit"
          className="mt-22"
          icon={<Search aria-hidden="true" size={14} />}
        >
          Search
        </Button>
      </ReadForm>
      {read === null ? null : <ReadLog slug={slug} run={run} read={read} />}
    </div>
  );
}

/** A failed command's log: its stored end first, and its whole log from the start, by line range or by search. */
export function FailedLog({
  slug,
  run,
  check,
  view,
  onView,
  end,
}: {
  slug: string;
  run: string;
  check: string;
  view: LogViewKey;
  onView: (view: LogViewKey) => void;
  end: ReactNode;
}) {
  const parts: Record<LogViewKey, ReactNode> = {
    end,
    start: <ReadLog slug={slug} run={run} read={startRead(check)} />,
    lines: <RangeLog slug={slug} run={run} check={check} />,
    search: <SearchLog slug={slug} run={run} check={check} />,
  };
  return (
    <RadixTabs.Root
      value={view}
      onValueChange={(value) => {
        if (isLogView(value)) onView(value);
      }}
      className="flex min-w-0 flex-col gap-12"
    >
      <RadixTabs.List
        aria-label="Part of the log"
        className={cn(SEGMENT_LIST, "self-start")}
      >
        {LOG_VIEWS.map((option) => (
          <RadixTabs.Trigger
            key={option.key}
            value={option.key}
            className={cn(segmentClasses(view === option.key), focusRing)}
          >
            {option.label}
          </RadixTabs.Trigger>
        ))}
      </RadixTabs.List>
      {LOG_VIEWS.map((option) => (
        <RadixTabs.Content key={option.key} value={option.key}>
          {parts[option.key]}
        </RadixTabs.Content>
      ))}
    </RadixTabs.Root>
  );
}
