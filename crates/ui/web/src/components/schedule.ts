/**
 * Reading a `ScheduleRow`: what it fires, and what it has been doing.
 *
 * As with policies, a schedule has no operator health: no phase, no
 * condition the server folds into a lamp. Its state is read from two facts it
 * does publish — `spec.schedule.suspend` and the run of consecutive failures —
 * in the kind's own words: Active · Suspended · N failed runs. A run of
 * failures is loud as a *count* (`loudLamp`), because the number is the fact.
 */

import type { ScheduleRow } from "../api/types";
import { type Lamp, healthLamp, loudLamp } from "./health";

/**
 * A schedule's state: suspended first (nothing else is happening while it
 * holds), then a failure run, else active. Every screen that shows or sorts
 * by it switches over `kind`, so a new state cannot slip past one of them.
 */
export interface ScheduleState {
  kind: "suspended" | "failing" | "active";
  /** The consecutive failed runs the operator counted (0 when active). */
  failures: number;
}

export function scheduleState(row: ScheduleRow): ScheduleState {
  const failures = row.consecutiveFailures;
  if (row.suspended) return { kind: "suspended", failures };
  if (failures > 0) return { kind: "failing", failures };
  return { kind: "active", failures };
}

/**
 * The pill for a schedule's state, the same in the table and on the card: the
 * suspended lamp, a loud "N failed runs", or the healthy pill reading "Active".
 */
export function scheduleStateLamp(state: ScheduleState): Lamp {
  switch (state.kind) {
    case "suspended":
      return healthLamp("suspended");
    case "failing": {
      const n = state.failures;
      return loudLamp(`${String(n)} failed run${n === 1 ? "" : "s"}`);
    }
    case "active":
      return { ...healthLamp("healthy"), word: "Active" };
    default:
      return state.kind satisfies never;
  }
}

/**
 * What this schedule fires, in the terms it was written in.
 *
 * A `policyRef` names one policy in the schedule's own namespace — the CRD
 * gives a schedule no way to reach one elsewhere. A `policySelector` is
 * shown as the selector, and the server's answer to "which policies does it
 * actually match" is **exact**: `fires_policy` evaluates it with the
 * operator's own matcher, `matchExpressions` included, which is why the
 * policy detail can list its schedules without hedging.
 *
 * A schedule that sets neither fires nothing, and says so — the shape is
 * representable and reads as a mistake worth naming rather than a blank.
 */
export function scheduleFires(row: ScheduleRow): string {
  const named = row.policy;
  if (named !== null && named !== undefined && named.length > 0) {
    return named;
  }
  const selector = row.policySelector;
  if (selector !== null && selector !== undefined && selector.length > 0) {
    return selector;
  }
  return "nothing — it names no policy and sets no selector";
}

/** Whether the schedule points at policies by label rather than by name. */
export function firesBySelector(row: ScheduleRow): boolean {
  const named = row.policy;
  if (named !== null && named !== undefined && named.length > 0) {
    return false;
  }
  const selector = row.policySelector;
  return selector !== null && selector !== undefined && selector.length > 0;
}

/**
 * The cron as written, jitter token and all.
 *
 * `H` is deterministic per schedule but resolved by the operator, so
 * rewriting it here would show a reader a time they cannot find in their own
 * manifest. The server keeps it verbatim for the same reason.
 */
export function scheduleCron(row: ScheduleRow): string {
  const zone = row.timezone;
  return zone !== null && zone !== undefined && zone.length > 0
    ? `${row.cron} (${zone})`
    : row.cron;
}

/**
 * One sentence for a schedule's state, never asserting health.
 *
 * Reads {@link scheduleState} — the one suspended > failing > active
 * precedence every screen shares — and switches over its `kind`, so a new
 * state cannot compile until this sentence says something for it. The
 * failure run is the count the operator wrote.
 */
export function scheduleSummary(row: ScheduleRow): string {
  const state = scheduleState(row);
  switch (state.kind) {
    case "suspended":
      return `Suspended — ${scheduleCron(row)} is not being evaluated.`;
    case "failing": {
      const runs = state.failures === 1 ? "run has" : "runs have";
      return `${String(state.failures)} ${runs} failed since the last success.`;
    }
    case "active":
      return `Firing on ${scheduleCron(row)}.`;
    default:
      return state.kind satisfies never;
  }
}
