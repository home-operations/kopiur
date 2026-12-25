import type { OverviewView, RepositorySummary } from "../api/types";
import type { AddRow, AttentionSources } from "./attention";
import type { InspectTarget } from "./inspect";
import { policyState, policyStateNote } from "./policy";
import { replicationHealth } from "./replication";
import { repositoryPhaseLabel } from "./repository";
import {
  TRIGGER_RETRY_FIX,
  lastRun,
  lastRunFailure,
  runFailedAt,
  triggerFailedInForce,
  triggerFailure,
} from "./runOutcome";
import { splitFix } from "./splitFix";

/**
 * What each kind's own list can say needs someone — the least specific
 * account of an object, used when neither the doctor nor the status report
 * named it (`attention.ts`). One reader per kind, each reading the same state
 * its table and drawer show, so the overview never calls an object failed
 * that its own page calls fine, or the other way round.
 */
export function listRows(add: AddRow, sources: AttentionSources): void {
  repositoryRows(add, sources);
  scheduleRows(add, sources);
  maintenanceRows(add, sources);
  replicationRows(add, sources);
  policyRows(add, sources);
  snapshotRows(add, sources);
  restoreRows(add, sources);
}

function plural(n: number, word: string): string {
  return `${String(n)} ${word}${n === 1 ? "" : "s"}`;
}

function repositoryTarget(r: RepositorySummary): InspectTarget {
  return r.kind === "ClusterRepository"
    ? { kind: "clusterRepository", name: r.name }
    : { kind: "repository", name: r.name, namespace: r.namespace ?? undefined };
}

function repositoryRows(add: AddRow, sources: AttentionSources): void {
  for (const r of sources.repositories ?? []) {
    if (r.health !== "failed" && r.health !== "degraded" && r.health !== "unknown") continue;
    const state =
      r.health === "failed" ? "Failed" : r.health === "degraded" ? "Degraded" : "Unknown";
    const what =
      r.phase !== undefined && r.phase !== null
        ? `The repository reports phase ${repositoryPhaseLabel(r.phase)}.`
        : "The repository has not reported a status yet.";
    add(repositoryTarget(r), r.health, state, { what }, { at: r.failingSince });
  }
}

/**
 * A gate that stops a schedule firing is failed, in the gate's own words; a
 * failed last run is the operator's verdict (`LastRunSucceeded` is False) and
 * leads with its message. A run that has not completed — null — is nothing to
 * fix and never makes a row.
 */
function scheduleRows(add: AddRow, sources: AttentionSources): void {
  for (const s of sources.schedules ?? []) {
    if (s.suspended) continue;
    const target: InspectTarget = {
      kind: "snapshotSchedule",
      namespace: s.namespace,
      name: s.name,
    };
    for (const gate of s.gates) {
      add(target, "failed", "Blocked", splitFix(gate.message), { at: s.failingSince });
    }
    if (lastRun(s) === "failed") {
      add(target, "failed", "Run failed", splitFix(lastRunFailure(s)), { at: runFailedAt(s) });
    }
    if (s.consecutiveFailures > 0) {
      add(
        target,
        "failed",
        "Failing",
        { what: `${plural(s.consecutiveFailures, "run")} in a row failed.` },
        { at: s.failingSince },
      );
    }
  }
}

function maintenanceRows(add: AddRow, sources: AttentionSources): void {
  for (const m of sources.maintenance ?? []) {
    const target: InspectTarget = { kind: "maintenance", namespace: m.namespace, name: m.name };
    if (lastRun(m) === "failed") {
      add(target, "failed", "Run failed", splitFix(lastRunFailure(m)), { at: runFailedAt(m) });
    }
    const quick = m.quick.consecutiveFailures;
    const full = m.full.consecutiveFailures;
    if (quick + full <= 0) continue;
    const what =
      quick > 0 && full > 0
        ? `${String(quick)} quick and ${String(full)} full maintenance runs in a row failed.`
        : quick > 0
          ? `${plural(quick, "quick maintenance run")} in a row failed.`
          : `${plural(full, "full maintenance run")} in a row failed.`;
    add(target, "failed", "Failing", { what }, { at: m.failingSince });
  }
}

function replicationRows(add: AddRow, sources: AttentionSources): void {
  for (const r of sources.replications?.repository ?? []) {
    if (replicationHealth(r.phase, r.suspended) !== "failed") continue;
    const to = r.destinationBackend ?? "its destination";
    add(
      { kind: "repositoryReplication", namespace: r.namespace, name: r.name },
      "failed",
      "Failed",
      { what: `The last copy from ${r.source} to ${to} failed.` },
      // Dated by when it failed, never by `lastReplicated`: that is the last
      // copy that succeeded, which a later failure leaves unchanged, so it
      // would make a new failure look old.
      { at: r.failingSince },
    );
  }
  for (const r of sources.replications?.snapshot ?? []) {
    if (replicationHealth(r.phase, r.suspended) !== "failed") continue;
    add(
      { kind: "snapshotReplication", namespace: r.namespace, name: r.name },
      "failed",
      "Failed",
      { what: `The last copy from ${r.source} to ${r.destination} failed.` },
      { at: r.failingSince },
    );
  }
}

/** What to do about a repository that is not there. */
const MISSING_REPOSITORY_FIX = "Create it, or point spec.repositories at a repository that exists.";

/**
 * A policy's row is its state (`policyState`), so the overview, the table and
 * the drawer say the same thing: the repository that does not exist, by name;
 * the failed run, with the operator's message; held, when the server says
 * failed and the row carries no reason. One reason per policy — a policy
 * whose only repository is missing has also "never succeeded", and saying
 * both would list one fault twice.
 *
 * A repository the caller may not see makes no row: nothing is known to be
 * wrong, and there is nothing for this reader to do about it.
 */
function policyRows(add: AddRow, sources: AttentionSources): void {
  for (const p of sources.policies ?? []) {
    const target: InspectTarget = { kind: "snapshotPolicy", namespace: p.namespace, name: p.name };
    const state = policyState(p);
    const note = policyStateNote(state);
    switch (state.kind) {
      case "suspended":
        continue;
      case "missing":
        add(target, state.health, "Repository missing", {
          what: note ?? "",
          fix: MISSING_REPOSITORY_FIX,
        });
        break;
      case "runFailed":
        add(target, "failed", "Run failed", splitFix(state.message), { at: runFailedAt(p) });
        break;
      case "blocked":
        add(target, "failed", "Blocked", { what: note ?? "" });
        break;
      case "reported":
        if (state.health === "degraded") {
          add(target, "degraded", "Degraded", {
            what: "The operator reports this policy degraded; open it for its conditions.",
          });
        }
        break;
      case "neverSucceeded":
        add(target, "degraded", "Never succeeded", {
          what: "No snapshot of this policy has succeeded yet.",
        });
        break;
      case "notVisible":
      case "active":
        break;
      default:
        state satisfies never;
    }
    // Only a failed trigger the spec still asks for: once the token is removed
    // or changed, the recorded failure is history, not something to act on.
    const trigger = p.trigger;
    if (trigger !== null && trigger !== undefined && triggerFailedInForce(trigger)) {
      add(
        target,
        "failed",
        "Trigger failed",
        { what: triggerFailure(trigger), fix: TRIGGER_RETRY_FIX },
        { at: trigger.completedAt },
      );
    }
  }
}

/** How many of `kind` the overview counts as failed; `null` when it did not say. */
function countedFailed(overview: OverviewView | undefined, kind: "snapshot" | "restore") {
  // `kinds` is guarded as the sidebar guards it: an older server's overview
  // has none, and that is "it did not say", not a crash.
  const kinds = Array.isArray(overview?.kinds) ? overview.kinds : [];
  const tally = kinds.find((k) => k.kind === kind);
  if (tally === undefined || tally.refused) return null;
  return tally.byHealth.filter((h) => h.health === "failed").reduce((sum, h) => sum + h.count, 0);
}

/**
 * Whether an instant falls in the overview's window. An object nothing dates
 * is kept: the server counts an unstarted snapshot by when it was created,
 * which the row does not carry, so leaving it out could leave a red verdict
 * with no row.
 */
function inWindow(at: string | null | undefined, sources: AttentionSources): boolean {
  if (at === null || at === undefined) return true;
  const then = Date.parse(at);
  if (Number.isNaN(then)) return true;
  const hours = sources.overview?.snapshotWindowHours ?? 24;
  const now = (sources.now ?? new Date()).getTime();
  return then >= now - hours * 3_600_000;
}

/**
 * Failed snapshots the overview counts: its tally turns the verdict red, so
 * each needs a row. The list arrives newest first; no more are taken than the
 * overview counted, so an old failure it has let go of is not brought back.
 */
function snapshotRows(add: AddRow, sources: AttentionSources): void {
  const limit = countedFailed(sources.overview, "snapshot");
  let taken = 0;
  for (const s of sources.snapshots ?? []) {
    if (limit !== null && taken >= limit) break;
    if (s.phase !== "failed" || !inWindow(s.startTime ?? s.endTime, sources)) continue;
    taken += 1;
    add(
      { kind: "snapshot", namespace: s.namespace, name: s.name },
      "failed",
      "Failed",
      { what: "This snapshot failed. Open it for what the run reported." },
      { at: s.endTime ?? s.startTime },
    );
  }
}

/** Failed restores the overview counts: those that ended inside its window. */
function restoreRows(add: AddRow, sources: AttentionSources): void {
  const limit = countedFailed(sources.overview, "restore");
  let taken = 0;
  for (const r of sources.restores ?? []) {
    if (limit !== null && taken >= limit) break;
    if (r.phase !== "failed" || !inWindow(r.endTime, sources)) continue;
    taken += 1;
    add(
      { kind: "restore", namespace: r.namespace, name: r.name },
      "failed",
      "Failed",
      { what: "This restore failed. Open it for what the run reported." },
      { at: r.endTime },
    );
  }
}
