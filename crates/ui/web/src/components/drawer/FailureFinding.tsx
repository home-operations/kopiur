import type { FailureView } from "../../api/types";
import { Finding } from "../Finding";
import { healthLamp } from "../health";

/** What the operator's retry classification tells the reader to do next. */
export interface RetryFix {
  /** `retryRecommended: true` — the retry advice for this kind. */
  yes: string;
  /** `retryRecommended: false` — why retrying alone will not help. */
  no: string;
}

/**
 * A failed run's `FailureView` as a finding, in one slot mapping for every
 * drawer: the classified error is the title, the message is what happened,
 * the failed mover step is why, the retry classification is the fix (on the
 * fix plate, where the eye looks for the next step), and the mover's exit
 * code is the faint meta. An unclassified retry (`null`) draws no fix rather
 * than guessing one.
 */
export function FailureFinding({
  failure,
  retryFix,
}: {
  failure: FailureView;
  retryFix: RetryFix;
}) {
  const { op, exitCode, retryRecommended } = failure;
  return (
    <section className="drawer__region" aria-label="Why it failed">
      <Finding
        title={failure.kopiaErrorClass ?? "Failure"}
        what={failure.message ?? "The operator recorded a failure with no message."}
        why={
          op !== null && op !== undefined
            ? `The ${op} step of the mover Job is what failed.`
            : undefined
        }
        fix={
          retryRecommended === true
            ? retryFix.yes
            : retryRecommended === false
              ? retryFix.no
              : undefined
        }
        lamp={healthLamp("failed")}
        meta={
          exitCode !== null && exitCode !== undefined ? (
            <span className="mono">mover exit code {exitCode}</span>
          ) : undefined
        }
      />
    </section>
  );
}
