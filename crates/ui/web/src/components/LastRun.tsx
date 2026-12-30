import { Finding } from "./Finding";
import { LampBadge } from "./HealthBadge";
import { healthLamp } from "./health";
import { splitFix } from "./attention";
import {
  NO_COMPLETED_RUN,
  NO_VERDICT_YET,
  NO_VERDICT_YET_WHY,
  READY_GATED,
  type RunOutcomeRow,
  lastRun,
  lastRunFailure,
  lastRunLamp,
  readinessGated,
} from "./runOutcome";
import { Message } from "./Message";

/**
 * A row's last-run verdict, in a table cell: the pill in the operator's word,
 * the failure in the operator's words beneath it, and — when
 * `spec.readiness.mode` is `RunOutcome` — that `Ready` waits on it.
 *
 * Before any run completes there is no verdict, and the cell says so quietly:
 * it is not a failure, and a pill would have to claim a state nobody reported.
 *
 * `verdict="note"` is for a cell that already leads with the kind's own state
 * pill (a schedule's "N failed runs"): a second pill saying the same thing
 * would be two lamps for one fact, so a succeeded run is a muted clause there.
 * A failed run is never demoted to muted text — it keeps the pill unless
 * `failureShown` says the state pill above already carries it.
 */
export function LastRunCell({
  row,
  verdict = "pill",
  failureShown = false,
  started = false,
}: {
  row: RunOutcomeRow;
  verdict?: "pill" | "note";
  /** The cell's own state pill already says the run failed. */
  failureShown?: boolean;
  /**
   * The row shows a run time although no verdict is recorded (a maintenance
   * track's `lastRunAt`): "no completed run" beside "3s ago" would contradict
   * it, so the cell says the verdict is what is missing.
   */
  started?: boolean;
}) {
  const outcome = lastRun(row);
  const lamp = lastRunLamp(outcome);
  const failed = outcome === "failed";
  return (
    <div className="run-outcome">
      {lamp === null ? (
        started ? (
          <span className="run-outcome__none" title={NO_VERDICT_YET_WHY}>
            {NO_VERDICT_YET}
          </span>
        ) : (
          <span className="run-outcome__none">{NO_COMPLETED_RUN}</span>
        )
      ) : failed ? (
        failureShown ? null : (
          // Under a "Last run" heading the word is the verdict; beside another
          // pill it has to say which fact it is.
          <LampBadge lamp={verdict === "pill" ? lamp : { ...lamp, word: "Last run failed" }} />
        )
      ) : verdict === "pill" ? (
        <LampBadge lamp={lamp} />
      ) : (
        <span className="run-outcome__none">last run succeeded</span>
      )}
      {failed ? <FailureNote message={lastRunFailure(row)} /> : null}
      {readinessGated(row.readinessMode) ? (
        <span className="table__note">{READY_GATED}</span>
      ) : null}
    </div>
  );
}

/**
 * The failure message in a cell: three lines of it, the whole of it on hover.
 * The drawer shows it unclipped.
 */
function FailureNote({ message }: { message: string }) {
  return (
    <span className="table__note run-outcome__why" title={message}>
      <Message text={message} />
    </span>
  );
}

/**
 * A failed last run as a finding, for the top of a drawer: what the operator
 * said, its own `Fix:` on the fix plate, and — under `RunOutcome` — that this
 * is also why the object is not Ready. Nothing when the run succeeded or none
 * has completed.
 */
export function LastRunFinding({ row }: { row: RunOutcomeRow }) {
  if (lastRun(row) !== "failed") return null;
  const problem = splitFix(lastRunFailure(row));
  return (
    <section className="drawer__region" aria-label="Why the last run failed">
      <Finding
        title="Last run failed"
        what={problem.what}
        why={
          readinessGated(row.readinessMode)
            ? "spec.readiness.mode is RunOutcome, so this object is not Ready until a run succeeds."
            : undefined
        }
        fix={problem.fix}
        lamp={healthLamp("failed")}
      />
    </section>
  );
}
