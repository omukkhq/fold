import * as RadixPopover from "@radix-ui/react-popover";
import type { ReactNode } from "react";
import { cn } from "@/lib/cn";

interface PopoverProps {
  /** The element that opens the popover. */
  trigger: ReactNode;
  children: ReactNode;
  align?: "start" | "center" | "end";
  /** The name of the panel, for a panel that holds more than one control. */
  label?: string;
  /** Classes of the panel, such as its width. */
  className?: string;
  /** Set both to control whether the panel is open, such as to close it after a pick. */
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
}

export function Popover({
  trigger,
  children,
  align = "start",
  label,
  className,
  open,
  onOpenChange,
}: PopoverProps) {
  return (
    <RadixPopover.Root open={open} onOpenChange={onOpenChange}>
      <RadixPopover.Trigger asChild>{trigger}</RadixPopover.Trigger>
      <RadixPopover.Portal>
        <RadixPopover.Content
          align={align}
          sideOffset={4}
          aria-label={label}
          className={cn(
            "z-pop rounded-m bg-surface p-12 text-14 text-text shadow-pop outline-none",
            className,
          )}
        >
          {children}
        </RadixPopover.Content>
      </RadixPopover.Portal>
    </RadixPopover.Root>
  );
}
