import { useState } from "react";

/**
 * What a confirmation was opened on, held for as long as it stays open.
 *
 * Every confirmation on this console sits over data that is re-read every few
 * seconds. A panel that derived its question from the live value would change
 * its meaning under the reader: "Suspend" becomes "Resume" between reading
 * the sentence and pressing the button, and the click does the opposite of
 * what was read. So the panel captures what it offered at the moment it
 * opened, acts on *that*, and compares it with the live value to notice — and
 * say — when the world moved.
 *
 * `undefined` while closed; the next opening captures afresh.
 */
export function useAtOpen<T>(open: boolean, value: T): T | undefined {
  const [held, setHeld] = useState<{ value: T } | null>(null);
  // Adopted during render, so the first frame of an open panel already holds it.
  if (open && held === null) {
    setHeld({ value });
  } else if (!open && held !== null) {
    setHeld(null);
  }
  if (!open) return undefined;
  return held !== null ? held.value : value;
}

/**
 * A panel's open state, whether its parent controls it (`open` given) or it
 * keeps its own — for a control that must know when it is open
 * (`useAtOpen`) and so cannot leave that to `ActionPanel`.
 */
export function useOpenState(
  open: boolean | undefined,
  onOpenChange: ((open: boolean) => void) | undefined,
): [boolean, (next: boolean) => void] {
  const [own, setOwn] = useState(false);
  return [
    open ?? own,
    (next) => {
      if (open === undefined) setOwn(next);
      onOpenChange?.(next);
    },
  ];
}
