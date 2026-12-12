import type {
  DoctorCheckView,
  DoctorObjectView,
  Health,
  MaintenanceRow,
  PolicyRow,
  ReplicationsView,
  RepositorySummary,
  ScheduleRow,
} from "../api/types";
import type { StalledRowView } from "../api/statusReport";
import type { InspectTarget } from "./inspect";
import { kindOfLabel } from "./kind";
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

/**
 * What the overview's "Needs attention" lists: one row per object that needs
 * someone, whichever read noticed it, and one line per failing doctor check
 * that is not about any object in particular. Most recent first, as the
 * activity beside it reads; rows no source could date follow, worst first.
 *
 * Three reads can say the same object is in trouble: the doctor names it, the
 * status report lists it as stalled, and its kind's list shows it unhealthy.
 * Shown side by side they told the same story three times in three styles, so
 * each object gets one row and the most specific account of it wins — the
 * doctor's (the operator's diagnosis plus the check's fix), then the status
 * report's condition message, then what the list row alone can say.
 */

/** One thing wrong with an object, and what to do about it when someone said. */
export interface AttentionProblem {
  what: string;
  fix?: string;
}

export interface AttentionItem {
  target: InspectTarget;
  health: Health;
  /** The pill's word: what is wrong, not the object's own phase. */
  state: string;
  problems: AttentionProblem[];
  /** RFC3339 instant it went wrong, when a source dated it. */
  at?: string;
}

/** A failing doctor check about the installation rather than an object. */
export interface AttentionCheck {
  check: string;
  title: string;
  what: string;
  fix?: string;
}

export interface Attention {
  /** Every object that needs someone, most recent first, undated worst first — none held back. */
  items: AttentionItem[];
  checks: AttentionCheck[];
}

export interface AttentionSources {
  repositories?: readonly RepositorySummary[] | undefined;
  policies?: readonly PolicyRow[] | undefined;
  schedules?: readonly ScheduleRow[] | undefined;
  maintenance?: readonly MaintenanceRow[] | undefined;
  /** Both replication kinds: a failed copy turns the verdict red, so it needs a row. */
  replications?: ReplicationsView | undefined;
  stalled?: readonly StalledRowView[] | undefined;
  checks?: readonly DoctorCheckView[] | undefined;
}

/**
 * The operator writes its remedy into the condition message after `Fix:`; the
 * row gives it the fix plate instead of leaving it mid-sentence. A message
 * without one is all "what".
 */
export function splitFix(message: string): AttentionProblem {
  const match = /(^|[\s.;])Fix: /.exec(message);
  if (match === null) return { what: message };
  const at = match.index + (match[1] ?? "").length;
  const what = message.slice(0, at).trim();
  const fix = message.slice(at + "Fix: ".length).trim();
  return what.length > 0 && fix.length > 0 ? { what, fix } : { what: message };
}

/** Which account of an object wins: lower is more specific. */
const Source = { Doctor: 0, Stalled: 1, List: 2 } as const;
type Source = (typeof Source)[keyof typeof Source];

/** Sort order: failures, then warnings, then what is merely not yet known. */
function rankOf(health: Health): number {
  switch (health) {
    case "failed":
      return 0;
    case "degraded":
      return 1;
    case "unknown":
    case "pending":
      return 3;
    case "healthy":
    case "suspended":
      return 4;
  }
}

/** A policy that was never verified is worth knowing, after everything else. */
const NEVER_VERIFIED_RANK = 2;

/** The pill's word for an object a doctor check named. */
function doctorState(check: string): string {
  switch (check) {
    case "no-stuck-work":
      return "Stuck";
    case "recent-failures":
      return "Failed";
    case "run-outcomes":
      return "Run failed";
    case "repositories-ready":
      return "Not ready";
    default:
      return "Failing";
  }
}

interface Entry {
  item: AttentionItem;
  source: Source;
  rank: number;
  order: number;
}

/** Newer before older, and anything dated before anything that is not. */
function byRecency(a: Entry, b: Entry): number {
  const at = (e: Entry) => (e.item.at === undefined ? Number.NaN : Date.parse(e.item.at));
  const x = at(a);
  const y = at(b);
  if (Number.isNaN(x) || Number.isNaN(y))
    return Number.isNaN(x) === Number.isNaN(y) ? 0 : Number.isNaN(x) ? 1 : -1;
  return y - x;
}

function key(target: InspectTarget): string {
  return `${target.kind}/${target.namespace ?? ""}/${target.name}`;
}

function plural(n: number, word: string): string {
  return `${String(n)} ${word}${n === 1 ? "" : "s"}`;
}

/** `namespace/name` → a target of `kind`; a namespaced kind must have both. */
function stalledTarget(row: StalledRowView): InspectTarget | null {
  const kind = kindOfLabel(row.kind);
  if (kind === null) return null;
  const slash = row.object.indexOf("/");
  if (kind === "clusterRepository") {
    return slash < 0 ? { kind, name: row.object } : null;
  }
  if (slash <= 0 || slash === row.object.length - 1) return null;
  return { kind, namespace: row.object.slice(0, slash), name: row.object.slice(slash + 1) };
}

function doctorTarget(object: DoctorObjectView): InspectTarget {
  return object.kind === "clusterRepository"
    ? { kind: object.kind, name: object.name }
    : { kind: object.kind, name: object.name, namespace: object.namespace ?? undefined };
}

function repositoryTarget(r: RepositorySummary): InspectTarget {
  return r.kind === "ClusterRepository"
    ? { kind: "clusterRepository", name: r.name }
    : { kind: "repository", name: r.name, namespace: r.namespace ?? undefined };
}

export function attention(sources: AttentionSources): Attention {
  const entries = new Map<string, Entry>();
  const add = (
    source: Source,
    target: InspectTarget,
    health: Health,
    state: string,
    problem: AttentionProblem,
    extra: { rank?: number; at?: string | null | undefined } = {},
  ) => {
    const k = key(target);
    const existing = entries.get(k);
    const rank = extra.rank ?? rankOf(health);
    const at = extra.at ?? existing?.item.at;
    if (existing !== undefined && existing.source < source) {
      // The earlier source's account stands, but a date only this one knows
      // still dates the row: an undated row would sort below every dated one.
      if (existing.item.at === undefined && at !== undefined) existing.item.at = at;
      return;
    }
    if (existing?.source === source) {
      if (existing.item.at === undefined && at !== undefined) existing.item.at = at;
      if (!existing.item.problems.some((p) => p.what === problem.what)) {
        existing.item.problems.push(problem);
      }
      if (rank < existing.rank) {
        existing.rank = rank;
        existing.item.health = health;
        existing.item.state = state;
      }
      return;
    }
    const item: AttentionItem = { target, health, state, problems: [problem] };
    if (at !== undefined) item.at = at;
    entries.set(k, { item, source, rank, order: existing?.order ?? entries.size });
  };

  const checks: AttentionCheck[] = [];
  for (const check of sources.checks ?? []) {
    if (check.outcome !== "Fail") continue;
    const failing = check.objects.filter((o) => o.failing);
    if (failing.length === 0) {
      const line: AttentionCheck = {
        check: check.check,
        title: check.title,
        what: check.what ?? "The check failed without saying what it found.",
      };
      if (check.fix !== undefined && check.fix !== null) line.fix = check.fix;
      checks.push(line);
      continue;
    }
    for (const object of failing) {
      const problem = splitFix(object.message);
      if (problem.fix === undefined && object.fix !== undefined && object.fix !== null) {
        problem.fix = object.fix;
      }
      add(Source.Doctor, doctorTarget(object), "failed", doctorState(check.check), problem, {
        at: object.at,
      });
    }
  }

  for (const row of sources.stalled ?? []) {
    const target = stalledTarget(row);
    if (target === null) continue;
    const problem =
      row.message !== null && row.message.length > 0
        ? splitFix(row.message)
        : { what: "Stalled; the operator did not say why." };
    add(Source.Stalled, target, "failed", "Stalled", problem, { at: row.since });
  }

  for (const r of sources.repositories ?? []) {
    if (r.health !== "failed" && r.health !== "degraded" && r.health !== "unknown") continue;
    const state =
      r.health === "failed" ? "Failed" : r.health === "degraded" ? "Degraded" : "Unknown";
    const what =
      r.phase !== undefined && r.phase !== null
        ? `The repository reports phase ${repositoryPhaseLabel(r.phase)}.`
        : "The repository has not reported a status yet.";
    add(Source.List, repositoryTarget(r), r.health, state, { what }, { at: r.failingSince });
  }
  // A failed last run is the operator's own verdict (`LastRunSucceeded` is
  // False) and leads with its message; a run that has not completed — null —
  // is nothing to fix and never makes a row.
  for (const s of sources.schedules ?? []) {
    if (s.suspended) continue;
    const target: InspectTarget = {
      kind: "snapshotSchedule",
      namespace: s.namespace,
      name: s.name,
    };
    if (lastRun(s) === "failed") {
      add(Source.List, target, "failed", "Run failed", splitFix(lastRunFailure(s)), {
        at: runFailedAt(s),
      });
    }
    if (s.consecutiveFailures > 0) {
      add(
        Source.List,
        target,
        "failed",
        "Failing",
        { what: `${plural(s.consecutiveFailures, "run")} in a row failed.` },
        { at: s.failingSince },
      );
    }
  }
  for (const m of sources.maintenance ?? []) {
    if (lastRun(m) === "failed") {
      add(
        Source.List,
        { kind: "maintenance", namespace: m.namespace, name: m.name },
        "failed",
        "Run failed",
        splitFix(lastRunFailure(m)),
        { at: runFailedAt(m) },
      );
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
    add(
      Source.List,
      { kind: "maintenance", namespace: m.namespace, name: m.name },
      "failed",
      "Failing",
      { what },
      { at: m.failingSince },
    );
  }
  for (const r of sources.replications?.repository ?? []) {
    if (replicationHealth(r.phase, r.suspended) !== "failed") continue;
    const to = r.destinationBackend ?? "its destination";
    add(
      Source.List,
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
      Source.List,
      { kind: "snapshotReplication", namespace: r.namespace, name: r.name },
      "failed",
      "Failed",
      { what: `The last copy from ${r.source} to ${r.destination} failed.` },
      { at: r.failingSince },
    );
  }
  for (const p of sources.policies ?? []) {
    if (p.suspended) continue;
    const target: InspectTarget = { kind: "snapshotPolicy", namespace: p.namespace, name: p.name };
    if (lastRun(p) === "failed") {
      add(Source.List, target, "failed", "Run failed", splitFix(lastRunFailure(p)), {
        at: runFailedAt(p),
      });
    }
    // Only a failed trigger the spec still asks for: once the token is removed
    // or changed, the recorded failure is history, not something to act on.
    const trigger = p.trigger;
    if (trigger !== null && trigger !== undefined && triggerFailedInForce(trigger)) {
      add(
        Source.List,
        target,
        "failed",
        "Trigger failed",
        { what: triggerFailure(trigger), fix: TRIGGER_RETRY_FIX },
        { at: trigger.completedAt },
      );
    }
    if (!p.lastSuccessfulSnapshot) {
      add(Source.List, target, "degraded", "Never succeeded", {
        what: "No snapshot of this policy has succeeded yet.",
      });
    } else if (!p.lastVerified) {
      add(
        Source.List,
        target,
        "degraded",
        "Never verified",
        { what: "None of this policy's snapshots has been verified yet." },
        { rank: NEVER_VERIFIED_RANK },
      );
    }
  }

  // Most recent first, as the activity beside it reads; what no source could
  // date follows, worst first.
  const sorted = [...entries.values()]
    .sort((a, b) => byRecency(a, b) || a.rank - b.rank || a.order - b.order)
    .map((e) => e.item);
  return {
    items: sorted,
    checks,
  };
}
