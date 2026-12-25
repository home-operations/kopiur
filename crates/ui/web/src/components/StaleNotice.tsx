import { RefreshCwOff } from "lucide-react";

import { ActionButton } from "./ActionButton";
import type { StaleRead } from "./readState";
import { formatClock, formatTimestamp } from "../util/format";

/**
 * The line over data that could not be refreshed: how old what is on screen
 * is, what the refresh said, and a Retry.
 *
 * It is a `status`, not an `alert`: nothing was lost and nothing needs doing
 * right now, and a poll that fails every few seconds must not interrupt a
 * screen reader each time. The full problem — why, and the fix — is the
 * notice's title; the page keeps its room for the data.
 */
export interface StaleNoticeProps {
  stale: StaleRead;
  /** Ask again now. Omitted where retrying cannot help. */
  onRetry?: (() => void) | undefined;
}

export function StaleNotice({ stale, onRetry }: StaleNoticeProps) {
  const { problem } = stale;
  const at = new Date(stale.at);
  return (
    <div className="page__section-head refresh-notice" role="status">
      <span className="refresh-notice__icon" aria-hidden="true">
        <RefreshCwOff size={14} strokeWidth={2} />
      </span>
      <span className="page__section-note" title={`${problem.why} Fix: ${problem.fix}`}>
        Could not refresh; showing data from{" "}
        <time dateTime={at.toISOString()} title={formatTimestamp(at)}>
          {formatClock(at)}
        </time>
        . {problem.what}
      </span>
      {onRetry !== undefined ? (
        <ActionButton variant="quiet" onClick={onRetry}>
          Retry
        </ActionButton>
      ) : null}
    </div>
  );
}
