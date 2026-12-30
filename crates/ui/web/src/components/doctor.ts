import { CircleCheck, CircleHelp, OctagonX, ShieldOff, TriangleAlert } from "lucide-react";

import type { DoctorCheckView, DoctorOtherObjectView, DoctorOutcomeView } from "../api/types";
import { unknownVariant } from "../util/assertNever";
import type { Lamp } from "./health";

/**
 * Pure helpers behind the doctor route.
 *
 * `DoctorCheckView.outcome` is the generated `DoctorOutcomeView`, so the
 * switch is exhaustive at compile time. The enum has NO fallback variant
 * (ui-model doc), and a newer server can still send a word this bundle has
 * never seen: the `default` arm renders it as the unknown lamp carrying the
 * raw word — an outcome this bundle cannot read must never render as a pass.
 *
 * `NotPermitted` is the unknown lamp too, with its own word and icon: the
 * signed-in user may not run the check, so the console does not know, and
 * that is not a warning about the cluster.
 */
export function doctorOutcomeLamp(outcome: DoctorOutcomeView): Lamp {
  switch (outcome) {
    case "Pass":
      return { key: "healthy", word: "Pass", icon: CircleCheck };
    case "Warn":
      return { key: "degraded", word: "Warn", icon: TriangleAlert };
    case "Fail":
      return { key: "failed", word: "Fail", icon: OctagonX };
    case "NotPermitted":
      return { key: "unknown", word: "Not permitted", icon: ShieldOff };
    default: {
      const raw = unknownVariant(outcome, "DoctorOutcomeView");
      return { key: "unknown", word: raw.length > 0 ? raw : "Unknown", icon: CircleHelp };
    }
  }
}

/** How a report reads at a glance: counts per outcome. */
/**
 * The order the report is read in: what failed, then what warned, then what
 * could not run or this bundle cannot read, and the passes last — the server's
 * own order kept within each. A report that opens on eight green rows makes
 * the reader hunt for the two that matter.
 */
/**
 * A check's findings on kinds the server does not know. Read defensively: the
 * field is newer than the report, and a backend that predates it (a rolling
 * upgrade puts this bundle in front of one for a moment) sends none — which
 * must read as "none", not take the page to its error boundary.
 */
export function otherObjects(check: DoctorCheckView): readonly DoctorOtherObjectView[] {
  const sent: unknown = check.otherObjects;
  return Array.isArray(sent) ? (sent as DoctorOtherObjectView[]) : [];
}

export function doctorOrder(checks: readonly DoctorCheckView[]): DoctorCheckView[] {
  const rank = (check: DoctorCheckView): number => {
    switch (doctorOutcomeLamp(check.outcome).key) {
      case "failed":
        return 0;
      case "degraded":
        return 1;
      case "healthy":
        return 3;
      case "unknown":
      case "pending":
      case "suspended":
        return 2;
    }
  };
  return checks
    .map((check, index) => ({ check, index }))
    .sort((a, b) => rank(a.check) - rank(b.check) || a.index - b.index)
    .map(({ check }) => check);
}

export interface DoctorSummary {
  pass: number;
  /**
   * Warnings **about the cluster**. Excludes
   * [`DoctorSummary.notPermitted`]: those two are different facts and a
   * screen that adds them up says something untrue about whichever one it
   * names.
   */
  warn: number;
  /**
   * Checks the signed-in user may not run (`outcome: "NotPermitted"`). Not a
   * verdict on the cluster — a gap in what this viewer could have verified.
   */
  notPermitted: number;
  fail: number;
  /** Outcomes this bundle could not read. */
  other: number;
  total: number;
}

/**
 * Counted from each check's `outcome` rather than read from `exitCode`,
 * which is a two-state flag (`0` unless something failed) and so cannot tell
 * "all clear" from "passed, but two checks could not run".
 *
 * The outcome is the whole rule: nothing here reads a check's words. A check
 * the viewer may not run is the server's `NotPermitted`, counted apart from
 * `warn` so a read-only operator on a healthy cluster is not told it is
 * degraded.
 */
export function summarizeDoctor(checks: readonly DoctorCheckView[]): DoctorSummary {
  const summary: DoctorSummary = {
    pass: 0,
    warn: 0,
    notPermitted: 0,
    fail: 0,
    other: 0,
    total: checks.length,
  };
  for (const check of checks) {
    switch (check.outcome) {
      case "Pass":
        summary.pass += 1;
        break;
      case "Warn":
        summary.warn += 1;
        break;
      case "NotPermitted":
        summary.notPermitted += 1;
        break;
      case "Fail":
        summary.fail += 1;
        break;
      default:
        summary.other += 1;
    }
  }
  return summary;
}

/**
 * The server's defaults (`crates/ui/src/api/doctor.rs`), as the CLI spells
 * them: an empty control means exactly this.
 */
export const DOCTOR_DEFAULTS = { stuckThreshold: "1h", failureLookback: "24h" } as const;

/**
 * The checks the overview asks `/doctor` to run — `?checks=`, not the whole
 * suite.
 *
 * The landing page is the screen an operator opens most, and it re-fetches
 * whenever the tab regains focus. Running the whole suite there meant, per visit: a
 * `dryRun` create through the admission chain (a write verb, kopiur's own
 * webhook, an audit entry), a Secret `get` per credential reference across
 * the fleet, and a cluster-wide Events list. `run_all` skips the work behind
 * a check nobody asked for, so naming a subset removes those three reads
 * outright rather than merely hiding their rows.
 *
 * What is asked for is what this screen renders: it lists *failing* checks
 * with their fix text, so it wants the checks that can fail and are cheap to
 * run. `recent-warnings` can only ever warn and is never rendered here.
 * `webhook-admits` and `credentials-present` can fail, and are dropped
 * anyway — they are the two expensive reads, `webhook-running` covers the
 * common way the webhook is broken, and an unreadable credential usually
 * shows up as a repository that is not Ready. The full report is one click
 * away and says so. `run-outcomes` is cheap (the work listings the other
 * checks already read, plus one Maintenance list) and can fail, so it is in.
 *
 * Ids are `check_id` over `DoctorCheck::ALL`
 * (`crates/ui/src/api/doctor.rs`); an id the server does not know is a 400,
 * not a narrower report.
 */
export const OVERVIEW_DOCTOR_CHECKS: readonly string[] = [
  "crds-installed",
  "controller-running",
  "webhook-running",
  "repositories-ready",
  "snapshot-replications",
  "no-stuck-work",
  "recent-failures",
  "run-outcomes",
];
