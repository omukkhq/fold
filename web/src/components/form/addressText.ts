import { useState } from "react";

/**
 * The text of an input whose value lives in the address. The address changes after the keystroke and may keep less than was typed, such as no space at the end, so an input that showed it back would lose characters and move the caret. While the input has the focus it shows what was typed; without the focus it shows `address`.
 */
export function useAddressText(
  address: string,
  onText: (text: string) => void,
) {
  const [typed, setTyped] = useState<string | null>(null);
  return {
    text: typed ?? address,
    focus: () => {
      setTyped(address);
    },
    type: (text: string) => {
      setTyped(text);
      onText(text);
    },
    blur: () => {
      setTyped(null);
    },
  };
}
