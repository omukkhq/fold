import { Check } from "lucide-react";
import { useState, type ReactNode } from "react";
import { copyOutcome, type CopyState } from "@/components/mono/commitCopy";
import { Button, type ButtonProps } from "./Button";

interface CopyButtonProps {
  /** What goes to the clipboard. */
  text: string;
  /** The button's name, such as `Copy path`. */
  children: ReactNode;
  /** Shown until the copy goes through; a check mark then takes its place. */
  icon: ReactNode;
  size?: ButtonProps["size"];
  variant?: ButtonProps["variant"];
}

/** Copies a text; a status line tells a screen reader whether the copy went through, and the icon turns to a check mark after a copy. */
export function CopyButton({
  text,
  children,
  icon,
  size = "sm",
  variant = "ghost",
}: CopyButtonProps) {
  const [state, setState] = useState<CopyState>("idle");
  return (
    <Button
      size={size}
      variant={variant}
      icon={
        state === "copied" ? (
          <Check aria-hidden size={size === "sm" ? 14 : 16} />
        ) : (
          icon
        )
      }
      onClick={() => {
        void copyOutcome(text, navigator.clipboard).then(setState);
      }}
      onBlur={() => {
        setState("idle");
      }}
    >
      {children}
      <span role="status" className="sr-only">
        {state === "copied" ? "Copied" : state === "failed" ? "Not copied" : ""}
      </span>
    </Button>
  );
}
