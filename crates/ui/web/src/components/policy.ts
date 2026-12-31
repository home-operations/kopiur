/**
 * Reading a `PolicyRow` / `PolicyDetail`: the labels, the retention rules and
 * the one sentence the detail screen leads with.
 *
 * # The state is the server's `health`, worded by the fact behind it
 *
 * `PolicyRow.health` is the coarse verdict the overview counts and the graph
 * draws: failed while a gate wedges the policy, its last run failed or none of
 * its repositories exist; degraded while only some exist; unknown while the
 * caller may not see one of them. Every screen reads it through
 * {@link policyState}, so the table, the drawer, a card and a reference can
 * never disagree — and each says *which* fact it is (the missing repository
 * by name, the run's own message), never a bare "Failed".
 *
 * "Not visible to you" is about the caller's rights, not the policy: it is
 * drawn neutrally, never as failed and never as healthy.
 */

import type { Health, PolicyRow, RetentionView } from "../api/types";
import { type Lamp, NOT_VISIBLE_LAMP, healthLamp } from "./health";
import { lastRun, lastRunFailure } from "./runOutcome";

/**
 * What one policy is doing, in the order the facts outrank each other. Every
 * screen switches over `kind`, so a new state cannot slip past one of them.
 */
export type PolicyState =
  | { kind: "suspended" }
  /** Some (degraded) or all (failed) of the repositories it names do not exist. */
  | { kind: "missing"; health: "failed" | "degraded"; missing: readonly string[] }
  /** The operator's verdict on the newest completed run, with its message. */
  | { kind: "runFailed"; message: string }
  /** The server says failed and the row carries no fact for it: a gate holds it. */
  | { kind: "blocked" }
  /** A repository the caller may not list: nothing is known, and nothing is claimed. */
  | { kind: "notVisible"; notVisible: readonly string[] }
  /** A health the row has no fact to explain, shown as the server's own word. */
  | { kind: "reported"; health: Health }
  | { kind: "neverSucceeded" }
  | { kind: "active" };

export function policyState(row: PolicyRow): PolicyState {
  if (row.suspended) return { kind: "suspended" };
  if (row.missingRepositories.length > 0) {
    return {
      kind: "missing",
      health: row.health === "failed" ? "failed" : "degraded",
      missing: row.missingRepositories,
    };
  }
  if (lastRun(row) === "failed") return { kind: "runFailed", message: lastRunFailure(row) };
  if (row.health === "failed") return { kind: "blocked" };
  if (row.notVisibleRepositories.length > 0) {
    return { kind: "notVisible", notVisible: row.notVisibleRepositories };
  }
  if (row.health !== "healthy") return { kind: "reported", health: row.health };
  if (row.lastSuccessfulSnapshot === null || row.lastSuccessfulSnapshot === undefined) {
    return { kind: "neverSucceeded" };
  }
  return { kind: "active" };
}

/** The one pill a policy wears, the same in the table, the drawer, a card and a reference. */
export function policyStateLamp(state: PolicyState): Lamp {
  switch (state.kind) {
    case "suspended":
      return healthLamp("suspended");
    case "missing":
      return { ...healthLamp(state.health), word: "Repository missing" };
    case "runFailed":
      return { ...healthLamp("failed"), word: "Run failed" };
    case "blocked":
      return { ...healthLamp("failed"), word: "Blocked" };
    case "notVisible":
      return NOT_VISIBLE_LAMP;
    case "reported":
      return healthLamp(state.health);
    case "neverSucceeded":
      return { ...healthLamp("degraded"), word: "Never succeeded" };
    case "active":
      return { ...healthLamp("healthy"), word: "Active" };
    default:
      return state satisfies never;
  }
}

function andList(parts: readonly string[]): string {
  if (parts.length <= 1) return parts.join("");
  return `${parts.slice(0, -1).join(", ")} and ${parts[parts.length - 1] ?? ""}`;
}

/**
 * Why the pill says what it says, in one sentence — the missing repository by
 * name, the run's own message — or `null` where the pill needs no reason.
 */
export function policyStateNote(state: PolicyState): string | null {
  switch (state.kind) {
    case "missing": {
      const one = state.missing.length === 1;
      return `${andList(state.missing)} ${one ? "does" : "do"} not exist, so this policy cannot back up into ${one ? "it" : "them"}.`;
    }
    case "runFailed":
      return state.message;
    case "blocked":
      return "A gate is holding this policy: nothing runs until someone acts.";
    case "notVisible":
      return `You may not list ${andList(state.notVisible)}, so whether ${state.notVisible.length === 1 ? "it exists" : "they exist"} is not known.`;
    case "suspended":
    case "reported":
    case "neverSucceeded":
    case "active":
      return null;
    default:
      return state satisfies never;
  }
}

/**
 * The bare `metadata.name` inside a repository key.
 *
 * `PolicyRow.repositories` holds the server's own `repo_key`
 * (`kopiur_api::common::repo_key`): `Repository/<namespace>/<name>` or
 * `ClusterRepository/<name>`. `SnapshotNowBody.repository` takes the bare
 * name — it is matched against `repository_refs(&policy.spec)` by name in
 * `kopiur_ops::actions::snapshot` — so the last segment is what the fan-out
 * restriction has to send. A Kubernetes name cannot contain `/`, so the last
 * segment is unambiguous.
 */
export function repositoryName(key: string): string {
  const segments = key.split("/");
  return segments[segments.length - 1] ?? key;
}

/** One GFS rule the policy actually sets. */
export interface RetentionRule {
  /** The wire field, e.g. `keepDaily` — the name the manifest uses. */
  field: string;
  /** What it keeps, in words. */
  term: string;
  count: number;
}

/**
 * The GFS rules a policy sets, in slot order, skipping the ones it leaves
 * unset.
 *
 * An unset rule is not a zero. `keepDaily: 0` would mean "keep no daily
 * slots"; an absent `keepDaily` means the policy never mentioned dailies, and
 * the operator's own default applies. The two must not render alike, so only
 * the ones that are present are returned and the caller says "none set" for
 * an empty list.
 */
export function retentionRules(retention: RetentionView | null | undefined): RetentionRule[] {
  if (retention === null || retention === undefined) {
    return [];
  }
  const slots: readonly (readonly [string, string, number | null | undefined])[] = [
    ["keepLatest", "most recent, whatever their age", retention.keepLatest],
    ["keepHourly", "hourly slots", retention.keepHourly],
    ["keepDaily", "daily slots", retention.keepDaily],
    ["keepWeekly", "weekly slots", retention.keepWeekly],
    ["keepMonthly", "monthly slots", retention.keepMonthly],
    ["keepAnnual", "annual slots", retention.keepAnnual],
  ];
  const rules: RetentionRule[] = [];
  for (const [field, term, count] of slots) {
    if (count !== null && count !== undefined) {
      rules.push({ field, term, count });
    }
  }
  return rules;
}

/** The verdict line: what this policy is and what it last did. */
export interface PolicyVerdict {
  /** True when the suspended lamp leads the line. */
  suspended: boolean;
  text: string;
}

/**
 * One sentence answering "what does this recipe do, and is it doing it?".
 *
 * It never asserts health. Suspension is stated because it is a spec field;
 * everything else is the last *observed* fact, and an absent one is said to
 * be absent rather than filled in — a policy that has never produced a
 * snapshot reads as never having produced one, not as fine.
 */
export function policyVerdict(row: PolicyRow): PolicyVerdict {
  const targets =
    row.repositories.length === 0
      ? "names no repository, so it has nowhere to write"
      : row.repositories.length === 1
        ? `writes into ${row.repositories.join("")}`
        : `fans out into ${row.repositories.length.toString()} repositories`;
  // The operator's verdict on the newest run outranks the timestamp: a policy
  // whose last run failed still has a `lastSuccessfulSnapshot` from before.
  const last =
    row.lastSuccessfulSnapshot === null || row.lastSuccessfulSnapshot === undefined
      ? "it has never recorded a successful snapshot"
      : row.lastRunSucceeded === false
        ? "its last run failed"
        : "its last snapshot succeeded";
  if (row.suspended) {
    return {
      suspended: true,
      text: `Suspended: it ${targets}, and no schedule will fire it until it is resumed — ${last}.`,
    };
  }
  // A repository that is not there (or not the caller's to see) leads: it is
  // why nothing after it in the sentence can be trusted to happen.
  const state = policyState(row);
  const lead =
    state.kind === "missing" || state.kind === "notVisible"
      ? `${policyStateNote(state) ?? ""} `
      : "";
  return { suspended: false, text: `${lead}This policy ${targets}; ${last}.` };
}
