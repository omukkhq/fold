// @vitest-environment jsdom
import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { useAddressText } from "./addressText";

afterEach(cleanup);

function setup(address = "") {
  const onText = vi.fn();
  const view = renderHook(
    (props: { address: string }) => useAddressText(props.address, onText),
    { initialProps: { address } },
  );
  return { ...view, onText };
}

describe("useAddressText", () => {
  it("follows the address while the input has no focus", () => {
    const { result, rerender } = setup("login");
    expect(result.current.text).toBe("login");
    rerender({ address: "form" });
    expect(result.current.text).toBe("form");
  });

  it("keeps the typed text while the input has the focus, whatever the address holds", () => {
    const { result, rerender, onText } = setup("two");
    act(() => {
      result.current.focus();
    });
    expect(result.current.text).toBe("two");
    act(() => {
      result.current.type("two ");
    });
    expect(onText).toHaveBeenLastCalledWith("two ");
    // The address keeps the trimmed text.
    rerender({ address: "two" });
    expect(result.current.text).toBe("two ");
    rerender({ address: "" });
    expect(result.current.text).toBe("two ");
  });

  it("keeps an emptied input empty while the address still holds the old text", () => {
    const { result, onText } = setup("login");
    act(() => {
      result.current.focus();
    });
    act(() => {
      result.current.type("");
    });
    expect(result.current.text).toBe("");
    expect(onText).toHaveBeenLastCalledWith("");
  });

  it("shows the address again when the input loses the focus", () => {
    const { result, rerender } = setup();
    act(() => {
      result.current.focus();
    });
    act(() => {
      result.current.type("  login ");
    });
    rerender({ address: "login" });
    act(() => {
      result.current.blur();
    });
    expect(result.current.text).toBe("login");
  });
});
