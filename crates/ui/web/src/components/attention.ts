import type {
  DoctorCheckView,
  DoctorObjectView,
  Health,
  MaintenanceRow,
  ObjectKind,
  OverviewView,
  PolicyRow,
  ReplicationsView,
  RepositorySummary,
  RestoreRow,
  ScheduleRow,
  SnapshotRow,
} from "../api/types";
import type { StalledRowView } from "../api/statusReport";
import { listRows } from "./attentionRows";
import type { InspectTarget } from "./inspect";
import { kindOfLabel } from "./kind";
import { splitFix } from "./splitFix";

export { splitFix };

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
 * report's condition message, then what the list row alone can say
 * (`attentionRows.ts`).
 *
 * The verdict above the list is never red without a line here that says why:
 * every failed object the overview counts gets a row, and where no read on
 * this page can name one, `unlisted` says how many of which kind are left.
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

/** Failed objects the overview counts that no read on this page could name. */
export interface AttentionUnlisted {
  kind: ObjectKind;
  count: number;
}

/** A stalled object of a kind this bundle cannot open: said as the report said it. */
export interface AttentionUnplaced {
  kind: string;
  object: string;
  what: string;
  fix?: string;
}

export interface Attention {
  /** Every object that needs someone, most recent first, undated worst first — none held back. */
  items: AttentionItem[];
  checks: AttentionCheck[];
  /** What the verdict counts as failed and no row above names, by kind. */
  unlisted: AttentionUnlisted[];
  /** Stalled objects with nothing to open. */
  unplaced: AttentionUnplaced[];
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
  /** Failed snapshots; only those the overview's window counts get a row. */
  snapshots?: readonly SnapshotRow[] | undefined;
  /** Every restore in scope; only the failed ones the overview counts get a row. */
  restores?: readonly RestoreRow[] | undefined;
  /** The fleet tallies the verdict reads: what it calls failed must be explained here. */
  overview?: OverviewView | undefined;
  /** The clock the overview's window is measured against. */
  now?: Date | undefined;
}

/** One list reader's way of adding a row; later accounts of the same object merge. */
export type AddRow = (
  target: InspectTarget,
  health: Health,
  state: string,
  problem: AttentionProblem,
  extra?: { rank?: number; at?: string | null | undefined },
) => void;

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

  const unplaced: AttentionUnplaced[] = [];
  for (const row of sources.stalled ?? []) {
    const target = stalledTarget(row);
    const problem =
      row.message !== null && row.message.length > 0
        ? splitFix(row.message)
        : { what: "Stalled; the operator did not say why." };
    if (target === null) {
      // The verdict counts it, so it is said — as text, with nothing to open.
      unplaced.push({ kind: row.kind, object: row.object, ...problem });
      continue;
    }
    add(Source.Stalled, target, "failed", "Stalled", problem, { at: row.since });
  }

  listRows((...row) => {
    add(Source.List, ...row);
  }, sources);

  // Most recent first, as the activity beside it reads; what no source could
  // date follows, worst first.
  const sorted = [...entries.values()]
    .sort((a, b) => byRecency(a, b) || a.rank - b.rank || a.order - b.order)
    .map((e) => e.item);
  return {
    items: sorted,
    checks,
    unlisted: unlisted(sources.overview, sorted),
    unplaced,
  };
}

/**
 * What the verdict counts as failed and no row names, by kind. The two
 * repository kinds are left out: the verdict reads them from the repository
 * list, which is the same read their rows come from.
 */
function unlisted(
  overview: OverviewView | undefined,
  items: readonly AttentionItem[],
): AttentionUnlisted[] {
  const out: AttentionUnlisted[] = [];
  for (const tally of Array.isArray(overview?.kinds) ? overview.kinds : []) {
    if (tally.refused || tally.kind === "repository" || tally.kind === "clusterRepository") {
      continue;
    }
    const failed = tally.byHealth
      .filter((h) => h.health === "failed")
      .reduce((sum, h) => sum + h.count, 0);
    const named = items.filter((i) => i.target.kind === tally.kind && i.health === "failed").length;
    if (failed > named) out.push({ kind: tally.kind, count: failed - named });
  }
  return out;
}
