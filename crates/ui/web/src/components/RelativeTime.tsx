import type { ReactNode } from "react";

import { formatTimestamp, relativeTime } from "../util/format";

/**
 * A relative instant (`42s ago`, `in 5m`) or the words for its absence — the
 * one element every table, drawer and overview row uses for "when".
 *
 * The hover title is always the absolute local instant (`formatTimestamp`),
 * never the raw RFC3339 and never missing: primitives.md "Time" makes the
 * absolute instant the cell's `title` and a `<time datetime>`. `now` is
 * passed in, never read here, so every cell of one render agrees on the
 * clock.
 *
 * An absent (null, undefined or empty) `at` renders the caller's `absent`
 * node — each site words its own absence ("never fired", "not started", a
 * loud lamp, a `NotReported`), because those absences mean different things.
 */
export function RelativeTime({
  at,
  now,
  absent,
  className,
}: {
  at: string | null | undefined;
  now: Date;
  absent: ReactNode;
  className?: string | undefined;
}) {
  if (at === null || at === undefined || at.length === 0) {
    return <>{absent}</>;
  }
  return (
    <time className={className} dateTime={at} title={formatTimestamp(at)}>
      {relativeTime(at, now)}
    </time>
  );
}
