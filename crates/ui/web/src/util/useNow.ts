/**
 * The console's one ticking clock.
 *
 * A relative time ("42s ago", "in 5m") is computed at render, so it is only
 * as fresh as the last render — and with reads that poll but re-render only
 * when the answer changed, a quiet page would otherwise freeze its ages at
 * whatever they were when it loaded, and a browse session's countdown would
 * never count. `useNow` re-renders its reader on a pace and hands it the
 * time.
 *
 * Two properties are deliberate:
 *
 * - **One timer**, however many readers. Every table, drawer and countdown
 *   subscribes to the same one-second interval and is woken on its own pace;
 *   the interval runs only while something is subscribed.
 * - **The value is the real time, on every render.** It is `new Date()` at
 *   render, not the instant of the last tick: a render caused by something
 *   else — new data arriving between ticks — must not date that data against
 *   a clock that is seconds behind, which is how a run that has just finished
 *   would read "in 3s".
 *
 * A hidden tab is not ticked (nobody is reading it); it catches up the moment
 * it is shown.
 */

import { useEffect, useReducer } from "react";

/** The pace of the shared timer, and the fastest any reader can tick. */
const TICK_MS = 1_000;

/** How often a reader showing ages re-renders unless it asks otherwise. */
export const NOW_EVERY_MS = 5_000;

interface Reader {
  every: number;
  /** When this reader was last woken, in epoch milliseconds. */
  last: number;
  wake: () => void;
}

const readers = new Set<Reader>();
let timer: ReturnType<typeof setInterval> | undefined;

function tick(force: boolean): void {
  if (document.hidden) {
    return;
  }
  const now = Date.now();
  for (const reader of readers) {
    if (force || now - reader.last >= reader.every) {
      reader.last = now;
      reader.wake();
    }
  }
}

const onVisible = () => {
  tick(true);
};

function subscribe(reader: Reader): () => void {
  readers.add(reader);
  if (timer === undefined) {
    timer = setInterval(() => {
      tick(false);
    }, TICK_MS);
    document.addEventListener("visibilitychange", onVisible);
  }
  return () => {
    readers.delete(reader);
    if (readers.size === 0 && timer !== undefined) {
      clearInterval(timer);
      timer = undefined;
      document.removeEventListener("visibilitychange", onVisible);
    }
  };
}

/** How many readers the clock is waking — for the test that it stops. */
export function clockSubscribers(): number {
  return readers.size;
}

/**
 * The current time, re-read every `every` milliseconds (to the nearest
 * second). Use the default for ages; pass `1000` for a countdown whose last
 * minute is shown in seconds.
 */
export function useNow(every: number = NOW_EVERY_MS): Date {
  const [, wake] = useReducer((ticks: number) => ticks + 1, 0);
  useEffect(() => subscribe({ every, last: Date.now(), wake }), [every]);
  return new Date();
}
