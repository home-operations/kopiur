/**
 * Reading what the operator recorded about runs: the `LastRunSucceeded`
 * condition every `SnapshotPolicy`, `SnapshotSchedule` and `Maintenance`
 * carries, `spec.readiness.mode`, and a policy's GitOps manual trigger.
 *
 * # Three answers, never two
 *
 * `lastRunSucceeded` is `true`, `false` or absent, and the absent one is not a
 * quiet `true`: no run has completed yet (or the operator predates the
 * condition), so the console says exactly that. It is not a failure either —
 * a brand-new policy that has not fired is nothing to fix — which is why the
 * absence is worded quietly and never reaches the overview's attention list.
 *
 * Every lamp here is the operator's own verdict in the operator's own word. A
 * phase this bundle has never seen keeps its raw word on the unknown lamp; it
 * never reads as succeeded.
 */

import { CircleHelp } from "lucide-react";

import type {
  MaintenanceRow,
  PolicyRow,
  ReadinessModeView,
  RunStatusView,
  RunVerdictView,
  ScheduleRow,
  TriggerPhaseView,
  TriggerView,
} from "../api/types";
import { unknownVariant } from "../util/assertNever";
import { type HealthKey, type Lamp, healthLamp, inFlightLamp } from "./health";

/** The wire fields the three kinds share. */
type RunOutcomeField = "readinessMode" | "lastRunSucceeded" | "lastRunFailure";

/**
 * What one reader needs of any of the three rows — picked out of the
 * generated types, never re-declared. The fields are optional on the wire, so
 * a hand-written shape would go on compiling after a server-side rename and
 * every row would read "no completed run yet". Each `Pick` names the fields on
 * its own row type: rename one on any of the three and this stops compiling.
 */
export type RunOutcomeRow =
  | Pick<PolicyRow, RunOutcomeField>
  | Pick<ScheduleRow, RunOutcomeField>
  | Pick<MaintenanceRow, RunOutcomeField>;

/** How the newest completed run turned out; `none` until one completes. */
export type LastRun = "succeeded" | "failed" | "none";

export function lastRun(row: RunOutcomeRow): LastRun {
  if (row.lastRunSucceeded === true) return "succeeded";
  if (row.lastRunSucceeded === false) return "failed";
  return "none";
}

/** The rows a failed run can be dated from — picked from the wire types. */
export type RunFailedRow =
  | Pick<PolicyRow, "lastRunFailedAt">
  | Pick<ScheduleRow, "lastRunFailedAt" | "failingSince">
  | Pick<MaintenanceRow, "lastRunFailedAt" | "failingSince">;

/**
 * When a failed run started failing: the `LastRunSucceeded` transition
 * (`lastRunFailedAt`), which moves in every readiness mode. `failingSince`
 * dates `Ready`/`Stalled`, which a failed run never touches under the default
 * `Reconciled`, so it is only the fallback (a server older than the field).
 */
export function runFailedAt(row: RunFailedRow): string | null | undefined {
  if (row.lastRunFailedAt !== null && row.lastRunFailedAt !== undefined) {
    return row.lastRunFailedAt;
  }
  return "failingSince" in row ? row.failingSince : undefined;
}

/** The worded absence: no run has completed, so there is no verdict to show. */
export const NO_COMPLETED_RUN = "no completed run yet";

/**
 * A run has a time and no verdict. Both are true, and they are different
 * instants: the mover stamps `status.<track>.lastRunAt` when a run **starts**,
 * and the operator folds its outcome into `LastRunSucceeded` only once the
 * run's Job has finished (`crates/controller/src/maintenance/settle.rs`). The
 * condition is also `Unknown` while runs yield kopia's maintenance lease to
 * another owner, and for a verdict this operator build cannot read. In every
 * case a run happened, so "no completed run" beside its time would be wrong.
 */
export const NO_VERDICT_YET = "no verdict yet";

/** {@link NO_VERDICT_YET}, said in full. */
export const NO_VERDICT_YET_WHY =
  "A run has started, and its outcome is not recorded: the run time is written when a run starts, the verdict when it finishes. It also stays unrecorded while runs yield the maintenance lease to another owner.";

/** What a failed run says when the operator recorded no message with it. */
export const NO_FAILURE_MESSAGE = "The last run failed; the operator did not say why.";

/** The pill for a completed run's verdict; none before any run completes. */
export function lastRunLamp(verdict: LastRun): Lamp | null {
  switch (verdict) {
    case "succeeded":
      return { ...healthLamp("healthy"), word: "Succeeded" };
    case "failed":
      return healthLamp("failed");
    case "none":
      return null;
    default:
      return verdict satisfies never;
  }
}

/**
 * The words for a run with no verdict: "no completed run yet", or — when the
 * row shows a run time (`started`) — that the verdict is what is missing
 * ({@link NO_VERDICT_YET}). The one place this is decided, for the table's
 * cell and the drawer's fact alike.
 */
export function noVerdictWord(started: boolean): string {
  return started ? NO_VERDICT_YET : NO_COMPLETED_RUN;
}

/** The verdict as a word, for a facts list. `started`: the row has a run time. */
export function lastRunWord(verdict: LastRun, started = false): string {
  return lastRunLamp(verdict)?.word ?? noVerdictWord(started);
}

/** Whether a maintenance track has a run time: a run of it has at least started. */
export function trackStarted(track: Pick<RunStatusView, "lastRunAt">): boolean {
  return track.lastRunAt !== null && track.lastRunAt !== undefined && track.lastRunAt.length > 0;
}

/**
 * Whether either track of a `Maintenance` has a run time. The mover stamps
 * `lastRunAt` when a run starts and the operator records its verdict only once
 * the Job has finished, so a row can have a run "3s ago" and no verdict —
 * which is a run under way (or one that yielded the lease), not "no run".
 */
export function maintenanceRunStarted(row: Pick<MaintenanceRow, "quick" | "full">): boolean {
  return trackStarted(row.quick) || trackStarted(row.full);
}

/** The operator's message for a failed run, or the sentence for its absence. */
export function lastRunFailure(row: RunOutcomeRow): string {
  const message = row.lastRunFailure;
  return message !== null && message !== undefined && message.length > 0
    ? message
    : NO_FAILURE_MESSAGE;
}

/**
 * The lamp a "last run" column sorts by, through the shared `healthRank`
 * (a state column sorts worst first by `HEALTH_ORDER`): failed, then no
 * completed run (the unknown lamp), then succeeded (healthy).
 */
export function lastRunSortKey(verdict: LastRun): HealthKey {
  return lastRunLamp(verdict)?.key ?? "unknown";
}

/** The short form, where a row has room for a clause. */
export const READY_GATED = "Ready gated on backup health";

/**
 * Whether `Ready` also waits on the runs succeeding
 * (`spec.readiness.mode: RunOutcome`). A mode this bundle has never seen is
 * not claimed to gate anything; `readinessText` shows its raw word.
 */
export function readinessGated(mode: ReadinessModeView): boolean {
  return mode === "runOutcome";
}

/** `spec.readiness.mode` in a sentence, for a facts list. */
export function readinessText(mode: ReadinessModeView): string {
  switch (mode) {
    case "runOutcome":
      return `${READY_GATED} — not Ready until the last run succeeded`;
    case "reconciled":
      return "Ready once reconciled — a failed run does not change it";
    default:
      return unknownVariant(mode, "ReadinessModeView");
  }
}

/**
 * One maintenance track's `lastOutcome` as a word; absent until a run
 * completes. `started`: the track has a run time ({@link trackStarted}).
 */
export function trackOutcomeWord(
  outcome: RunVerdictView | null | undefined,
  started = false,
): string {
  if (outcome === null || outcome === undefined) return noVerdictWord(started);
  if (typeof outcome === "string") {
    switch (outcome) {
      case "succeeded":
        return "Succeeded";
      case "failed":
        return "Failed";
      default:
        return unknownVariant(outcome, "RunVerdictView");
    }
  }
  return outcome.unknown.raw;
}

/** The pill for a manual trigger's recorded phase. */
export function triggerPhaseLamp(phase: TriggerPhaseView | null | undefined): Lamp {
  if (phase === null || phase === undefined) {
    return { key: "unknown", word: "Not recorded", icon: CircleHelp };
  }
  if (typeof phase === "string") {
    switch (phase) {
      case "pending":
        return healthLamp("pending");
      case "running":
        return inFlightLamp("Running");
      case "succeeded":
        return { ...healthLamp("healthy"), word: "Succeeded" };
      case "failed":
        return healthLamp("failed");
      default:
        return {
          key: "unknown",
          word: unknownVariant(phase, "TriggerPhaseView"),
          icon: CircleHelp,
        };
    }
  }
  return { key: "unknown", word: phase.unknown.raw, icon: CircleHelp };
}

/** The remedy for a failed trigger: the token is the only retry there is. */
export const TRIGGER_RETRY_FIX = "Change spec.trigger.manual to retry.";

/**
 * True when the spec still asks for the token whose run failed — the one
 * trigger state that needs someone. `inForce` is the server's comparison of
 * the requested and recorded tokens; a failed run for a token the spec no
 * longer asks for is history.
 */
export function triggerFailedInForce(trigger: TriggerView | null | undefined): boolean {
  return trigger !== null && trigger !== undefined && trigger.inForce && trigger.phase === "failed";
}

/** The token a trigger's recorded run belongs to, else the one the spec asks for. */
export function triggerToken(trigger: TriggerView): string | null {
  return trigger.observed ?? trigger.requested ?? null;
}

/** What went wrong with a failed trigger, in one sentence. */
export function triggerFailure(trigger: TriggerView): string {
  const token = triggerToken(trigger);
  const named = token !== null ? `Manual trigger ${token}` : "The manual trigger";
  const reason = trigger.reason;
  return reason !== null && reason !== undefined && reason.length > 0
    ? `${named} failed: ${reason}`
    : `${named} failed; the operator recorded no reason.`;
}

/**
 * Whether the recorded run is the live answer for what the spec asks, in
 * words. Three cases the wire tells apart: still asked for; the token was
 * removed (the run is history); the token changed and the new one is not
 * recorded yet.
 */
export function triggerStanding(trigger: TriggerView): string {
  if (trigger.inForce) return "yes — the spec still asks for this token";
  const requested = trigger.requested;
  if (requested === null || requested === undefined || requested.length === 0) {
    return "no — spec.trigger.manual was removed; this run is history";
  }
  return "no — the spec asks for a newer token the operator has not recorded yet";
}
