import type { ComponentProps } from "react";
import { useAddressText } from "./addressText";

export type AddressInputProps = Omit<
  ComponentProps<"input">,
  "value" | "defaultValue" | "onChange" | "onFocus" | "onBlur"
> & {
  /** The text the address holds, empty when it holds none. */
  value: string;
  /** Takes each change of the text, as typed, to write it to the address. */
  onText: (text: string) => void;
};

/** A bare input for a search or filter whose value lives in the address; the caller gives its name and its look. */
export function AddressInput({ value, onText, ...rest }: AddressInputProps) {
  const { text, focus, type, blur } = useAddressText(value, onText);
  return (
    <input
      {...rest}
      value={text}
      onFocus={focus}
      onChange={(event) => {
        type(event.target.value);
      }}
      onBlur={blur}
    />
  );
}
