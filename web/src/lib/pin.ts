/** What a screen showed when its address named nothing, kept while the address stays the same. `scope` is that address, so a new one starts again. */
export interface Pin {
  scope: string;
  key: string;
}

/** The key a screen falls back to when its address names nothing: the pinned key of this `scope`. */
export function pinnedKey(pin: Pin | null, scope: string): string | null {
  return pin?.scope === scope ? pin.key : null;
}

/** The pin after the screen showed `shown`: the same pin while it names that key in that scope, so a render that changes nothing changes no state. A screen that shows nothing, or whose address names what it shows, holds no pin. */
export function pinKey(
  pin: Pin | null,
  scope: string,
  shown: string | null,
): Pin | null {
  if (shown === null) return null;
  return pin?.scope === scope && pin.key === shown
    ? pin
    : { scope, key: shown };
}
