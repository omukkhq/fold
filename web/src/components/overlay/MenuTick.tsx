import * as DropdownMenu from "@radix-ui/react-dropdown-menu";
import { Check } from "lucide-react";

/** The tick of a checkbox or radio item of a dropdown menu; it keeps its room while the item is off, so the labels line up. */
export function MenuTick() {
  return (
    <span className="inline-flex size-16 shrink-0 items-center justify-center">
      <DropdownMenu.ItemIndicator>
        <Check aria-hidden="true" size={16} />
      </DropdownMenu.ItemIndicator>
    </span>
  );
}
