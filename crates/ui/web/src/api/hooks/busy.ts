/**
 * Whether an answer shows work in flight — the one question the poller asks
 * of each read (`polling.ts`): while something is running the read is
 * repeated every few seconds, otherwise at the idle pace.
 *
 * "Running" is deliberately narrow: a phase that ends on its own, soon. A
 * state an object can sit in for good — a repository `Pending` on a missing
 * Secret, a replication `Pending` until its cron fires, a phase this bundle
 * has never seen — is not work in flight, and treating it as such would poll
 * a healthy fleet at the fast pace for ever.
 *
 * A snapshot or a restore can be parked too — `Pending` behind a gate, a
 * missing credential, a claim that does not exist — and a list row cannot
 * tell that from one about to start. Where the answer says so (a detail's
 * `gates`) it is not busy; everywhere else the poller's own rule covers it:
 * work that has not changed for a while stops earning the busy pace
 * (`polling.ts`, `POLL.settle`). The two reads whose answer differs every
 * time (they carry a timestamp) return a signature of the work instead of
 * `true`, so that rule has something stable to compare.
 */

import { narrowStatusReport } from "../statusReport";
import type {
  MaintenanceRow,
  OverviewView,
  Page,
  PolicyDetail,
  PolicyRow,
  ReplicationsView,
  RepositoryDetail,
  RepositorySummary,
  RestoreDetail,
  RestoreRow,
  SnapshotDetail,
  SnapshotRow,
  StatusOverview,
} from "../types";

export function snapshotBusy(row: SnapshotRow): boolean {
  return row.phase === "pending" || row.phase === "running" || row.phase === "deleting";
}

export function snapshotsBusy(page: Page<SnapshotRow>): boolean {
  return page.items.some(snapshotBusy);
}

/** Not while a gate holds it: nothing moves until someone acts on the gate. */
export function snapshotDetailBusy(detail: SnapshotDetail): boolean {
  return snapshotBusy(detail.row) && !(detail.row.phase === "pending" && detail.gates.length > 0);
}

export function restoreBusy(row: RestoreRow): boolean {
  return row.phase === "pending" || row.phase === "resolving" || row.phase === "restoring";
}

export function restoresBusy(rows: readonly RestoreRow[]): boolean {
  return rows.some(restoreBusy);
}

export function restoreDetailBusy(detail: RestoreDetail): boolean {
  return restoreBusy(detail.row);
}

/** A manual run that was asked for and has not finished. */
export function maintenanceBusy(row: MaintenanceRow): boolean {
  const run = row.manualRun;
  return (
    run !== null &&
    run !== undefined &&
    typeof run.requestedAt === "string" &&
    run.requestedAt.length > 0 &&
    (run.completedAt === null || run.completedAt === undefined || run.completedAt.length === 0)
  );
}

export function maintenancesBusy(rows: readonly MaintenanceRow[]): boolean {
  return rows.some(maintenanceBusy);
}

export function replicationsBusy(view: ReplicationsView): boolean {
  return (
    view.repository.some((row) => row.phase === "replicating") ||
    view.snapshot.some((row) => row.phase === "replicating")
  );
}

/** A trigger the policy was handed and has not finished answering. */
export function policyBusy(row: PolicyRow): boolean {
  const phase = row.trigger?.phase;
  return phase === "pending" || phase === "running";
}

export function policiesBusy(rows: readonly PolicyRow[]): boolean {
  return rows.some(policyBusy);
}

export function policyDetailBusy(detail: PolicyDetail): boolean {
  return policyBusy(detail.row) || detail.recentSnapshots.some(snapshotBusy);
}

export function repositoryBusy(row: RepositorySummary): boolean {
  return row.phase === "initializing";
}

export function repositoriesBusy(rows: readonly RepositorySummary[]): boolean {
  return rows.some(repositoryBusy);
}

export function repositoryDetailBusy(detail: RepositoryDetail): boolean {
  return (
    repositoryBusy(detail.summary) ||
    (detail.maintenance !== null &&
      detail.maintenance !== undefined &&
      maintenanceBusy(detail.maintenance))
  );
}

/**
 * The CLI's report counts non-terminal snapshots and restores. The counts are
 * the signature: the report's `now` differs on every read, the counts only
 * when something started or finished.
 */
export function statusBusy(status: StatusOverview): string | false {
  const { inFlight } = narrowStatusReport(status.report);
  const snapshots = inFlight.snapshots ?? 0;
  const restores = inFlight.restores ?? 0;
  return snapshots > 0 || restores > 0 ? `${String(snapshots)}/${String(restores)}` : false;
}

/** Snapshots and restores the operator has not finished with, as their counts. */
export function overviewBusy(view: OverviewView): string | false {
  const pending = view.kinds
    .filter((tally) => tally.kind === "snapshot" || tally.kind === "restore")
    .map((tally) =>
      tally.byHealth
        .filter((entry) => entry.health === "pending")
        .reduce((sum, entry) => sum + entry.count, 0),
    );
  return pending.some((count) => count > 0) ? pending.join("/") : false;
}
