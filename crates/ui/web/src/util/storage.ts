/**
 * A number remembered per browser in `localStorage`.
 *
 * Storage can be blocked (private windows, policies) or hold anything a
 * person or an older bundle left there, so a read never throws and a blank or
 * unparsable value reads as absent; a write that cannot land is dropped — the
 * caller still has the value it was given, it just is not remembered.
 * Range checks are the caller's: what counts as a sensible width or share
 * differs per store.
 */

/** The number stored under `key`, or `null` when there is none worth parsing. */
export function readNumber(key: string): number | null {
  try {
    const raw = window.localStorage.getItem(key);
    if (raw === null || raw.trim() === "") return null;
    const parsed = Number(raw);
    return Number.isFinite(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

/** Remember `value` under `key`; silently forgotten when storage refuses. */
export function writeNumber(key: string, value: number): void {
  try {
    window.localStorage.setItem(key, String(value));
  } catch {
    // Not remembered this time.
  }
}
