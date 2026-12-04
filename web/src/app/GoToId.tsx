import { useRouter } from "@tanstack/react-router";
import { useId, useState } from "react";
import { controlClasses } from "@/components/form/Field";
import { describedBy, fieldIds } from "@/components/form/describedBy";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { resolveGoTo } from "./goToIdModel";

/** A box that opens the page of a fold id typed into it. `onOpen` runs after a page opens, so a menu can close. */
export function GoToId({
  slug,
  className,
  onOpen,
}: {
  slug: string;
  className?: string;
  onOpen?: () => void;
}) {
  const router = useRouter();
  const ids = fieldIds(useId());
  const [text, setText] = useState("");
  const [error, setError] = useState<string | null>(null);
  return (
    <form
      role="search"
      className={cn("relative", className)}
      onSubmit={(event) => {
        event.preventDefault();
        const result = resolveGoTo(text, slug);
        if (result.kind === "empty") {
          return;
        }
        if (result.kind === "invalid") {
          setError(result.message);
          return;
        }
        setText("");
        setError(null);
        onOpen?.();
        void router.navigate({ href: result.href });
      }}
    >
      <input
        id={ids.input}
        type="text"
        value={text}
        aria-label="Go to ID"
        placeholder="Go to ID"
        autoComplete="off"
        spellCheck={false}
        aria-invalid={error === null ? undefined : true}
        aria-describedby={describedBy(ids, { error: error !== null })}
        onChange={(event) => {
          setText(event.target.value);
          setError(null);
        }}
        className={cn(controlClasses, focusRing, "tabular-nums")}
      />
      {error === null ? null : (
        <p
          id={ids.error}
          role="alert"
          className="absolute top-full left-0 z-pop mt-4 w-max max-w-full rounded-s bg-surface px-8 py-4 text-13 font-medium text-bad"
        >
          {error}
        </p>
      )}
    </form>
  );
}
