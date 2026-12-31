import type { KindTally, ObjectKind } from "../api/types";
import type { DoctorSummary } from "./doctor";
import type { HealthKey } from "./health";

/**
 * The one sentence at the top of the overview: is the data safe?
 *
 * Pure, so the rule can be read and tested in one place. The order of the
 * lamps is the order of concern: a failed repository, a stalled object or a
 * failing doctor check is `failed`; a degraded or unknown repository or a
 * doctor warning is `degraded`; a source that did not load makes the whole
 * verdict `unknown` unless what did load is already worse — a green verdict
 * over a report that never arrived is exactly the lie this screen exists to
 * prevent. An empty scope is `unknown` too: nothing is not healthy.
 *
 * A check the viewer may not run (`doctor.notPermitted`) is
 * that same missing data at a finer grain, and it is treated the same way: it
 * never lights the cluster's lamp, it is named in its own words rather than
 * counted as a warning, and on its own it makes the verdict `unknown` — the
 * console genuinely did not verify those checks, and saying "healthy" would
 * claim knowledge it does not have.
 */
export interface VerdictInputs {
  repositories: Record<HealthKey, number>;
  stalled: number;
  doctor: DoctorSummary;
  /** Sources that failed to load, named as the sentence should name them. */
  unavailable: readonly string[];
  /**
   * The fleet-by-kind tallies from `/overview`. Every kind but the two
   * repository kinds lights the verdict — repositories are already counted
   * from their own list above, and counting them twice would double them.
   */
  tallies?: readonly KindTally[] | undefined;
  /**
   * `OverviewView.snapshotWindowHours`: the trailing hours the restore tally
   * covers (it also counts every unfinished one), so the sentence can say
   * which restores it means. Absent while the overview has not loaded.
   */
  windowHours?: number | undefined;
}

/** What a tally line calls one of a kind, and many; `null` for a kind counted elsewhere. */
function tallyNoun(kind: ObjectKind): readonly [string, string] | null {
  switch (kind) {
    case "repository":
    case "clusterRepository":
      return null;
    case "maintenance":
      return ["maintenance", "maintenance"];
    case "snapshotPolicy":
      return ["policy", "policies"];
    case "snapshotSchedule":
      return ["schedule", "schedules"];
    case "snapshot":
      return ["snapshot", "snapshots"];
    case "restore":
      return ["restore", "restores"];
    case "repositoryReplication":
    case "snapshotReplication":
      return ["replication", "replications"];
  }
}

/**
 * Failed, then degraded, then unknown counts across the non-repository
 * tallies, as phrases. `notVisible` is in none of them: it is about the
 * caller's rights, not the objects, so it never makes the fleet "unknown" or
 * "mostly healthy" — {@link notVisibleNote} says it, quietly.
 */
export function tallyPhrases(
  tallies: readonly KindTally[],
  windowHours?: number,
): {
  failed: string[];
  worrying: string[];
} {
  // A failed restore is counted only while it is recent: say so, or "1 restore
  // failed" beside a restores page listing three old failures reads as a bug.
  const recent = (kind: ObjectKind) =>
    kind === "restore" && windowHours !== undefined ? ` in the last ${String(windowHours)}h` : "";
  const failed: string[] = [];
  const worrying: string[] = [];
  for (const tally of tallies) {
    const noun = tallyNoun(tally.kind);
    if (noun === null) continue;
    const count = (health: HealthKey) =>
      tally.byHealth.filter((h) => h.health === health).reduce((sum, h) => sum + h.count, 0);
    const name = (n: number) => `${n} ${n === 1 ? noun[0] : noun[1]}`;
    const bad = count("failed");
    if (bad > 0) failed.push(`${name(bad)} failed${recent(tally.kind)}`);
    const degraded = count("degraded");
    if (degraded > 0) worrying.push(`${name(degraded)} degraded`);
    const unknown = count("unknown");
    if (unknown > 0) worrying.push(`${name(unknown)} unknown`);
  }
  return { failed, worrying };
}

/** The kinds the caller may not list in scope, as the sentence names them, once each. */
export function refusedNouns(tallies: readonly KindTally[]): string[] {
  const nouns: string[] = [];
  for (const tally of tallies) {
    const noun = tallyNoun(tally.kind);
    if (!tally.refused || noun === null || nouns.includes(noun[1])) continue;
    nouns.push(noun[1]);
  }
  return nouns;
}

/**
 * The one quiet sentence about objects whose state depends on something the
 * caller may not see, or `undefined` when there are none.
 */
export function notVisibleNote(tallies: readonly KindTally[]): string | undefined {
  const parts: string[] = [];
  for (const tally of tallies) {
    if (tally.refused || tally.notVisible <= 0) continue;
    const noun = tallyNoun(tally.kind) ?? ["repository", "repositories"];
    parts.push(`${String(tally.notVisible)} ${tally.notVisible === 1 ? noun[0] : noun[1]}`);
  }
  if (parts.length === 0) return undefined;
  return `${joinList(parts)} cannot be checked with your permissions.`;
}

function orList(parts: readonly string[]): string {
  if (parts.length <= 1) return parts.join("");
  return `${parts.slice(0, -1).join(", ")} or ${parts[parts.length - 1] ?? ""}`;
}

export interface Verdict {
  health: HealthKey;
  /** The whole verdict as one sentence, for a reader that takes it in one go. */
  text: string;
  /** The short answer: "Needs attention", "All 3 repositories healthy". */
  headline: string;
  /** What the headline counts, one short fact each: "1 policy failed". */
  facts: string[];
  /** Whole sentences about what could not be read or run. */
  asides: string[];
  /** A quiet sentence about what the caller's rights hide; never part of the verdict. */
  note?: string;
}

function plural(count: number, one: string, many = `${one}s`): string {
  return `${count} ${count === 1 ? one : many}`;
}

function joinList(parts: readonly string[]): string {
  if (parts.length <= 1) {
    return parts.join("");
  }
  return `${parts.slice(0, -1).join(", ")} and ${parts[parts.length - 1] ?? ""}`;
}

function capitalize(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1);
}

export function overviewVerdict({
  repositories,
  stalled,
  doctor,
  unavailable,
  tallies = [],
  windowHours,
}: VerdictInputs): Verdict {
  const fleet = tallyPhrases(tallies, windowHours);
  const note = notVisibleNote(tallies);
  const done = (
    health: HealthKey,
    headline: string,
    facts: readonly string[],
    asides: readonly string[],
    join: ": " | ", " = ": ",
  ): Verdict => {
    const sentence = facts.length > 0 ? `${headline}${join}${facts.join(", ")}.` : `${headline}.`;
    return {
      health,
      text: [sentence, ...asides].join(" "),
      headline,
      facts: [...facts],
      asides: [...asides],
      ...(note !== undefined ? { note } : {}),
    };
  };
  const lit: string[] = [];
  if (repositories.failed > 0) {
    lit.push(`${plural(repositories.failed, "repository", "repositories")} failed`);
  }
  if (repositories.degraded > 0) {
    lit.push(
      lit.length > 0
        ? `${repositories.degraded} degraded`
        : `${plural(repositories.degraded, "repository", "repositories")} degraded`,
    );
  }
  if (repositories.unknown > 0) {
    lit.push(
      lit.length > 0
        ? `${repositories.unknown} unknown`
        : `${plural(repositories.unknown, "repository", "repositories")} unknown`,
    );
  }
  lit.push(...fleet.failed);
  if (stalled > 0) {
    lit.push(`${plural(stalled, "object")} stalled`);
  }
  if (doctor.fail > 0) {
    lit.push(`${plural(doctor.fail, "doctor check")} failing`);
  }
  if (doctor.warn > 0) {
    lit.push(
      doctor.fail > 0 ? `${doctor.warn} warning` : `${plural(doctor.warn, "doctor check")} warning`,
    );
  }
  lit.push(...fleet.worrying);

  const missing =
    unavailable.length > 0 ? [`${capitalize(joinList(unavailable))} did not load.`] : [];
  // Named, never counted: these checks say nothing about the cluster, and
  // the overview keeps warning detail off the screen — so a count with no
  // words beside it would leave the operator no way to learn what it meant.
  const blockedSentence = `${plural(doctor.notPermitted, "doctor check")} could not run with your permissions.`;
  // A kind the caller may not list was not counted: its zero says nothing, so
  // the verdict cannot be green over it, and names it like a blocked check.
  const refused = refusedNouns(tallies);
  const refusedSentence = `You may not list ${orList(refused)} here.`;
  const blocked = [
    ...(doctor.notPermitted > 0 ? [blockedSentence] : []),
    ...(refused.length > 0 ? [refusedSentence] : []),
  ];

  const failed =
    repositories.failed > 0 || stalled > 0 || doctor.fail > 0 || fleet.failed.length > 0;
  if (failed) {
    return done("failed", "Needs attention", lit, [...missing, ...blocked]);
  }
  if (unavailable.length > 0) {
    return done("unknown", "Cannot tell", [`${joinList(unavailable)} did not load`], blocked);
  }
  if (lit.length > 0) {
    return done("degraded", "Mostly healthy", lit, blocked);
  }
  if (doctor.notPermitted > 0) {
    return done(
      "unknown",
      "Cannot fully check",
      [blockedSentence.slice(0, -1)],
      refused.length > 0 ? [refusedSentence] : [],
    );
  }
  if (refused.length > 0) {
    return done("unknown", "Cannot fully check", [`you may not list ${orList(refused)} here`], []);
  }

  const total = Object.values(repositories).reduce((sum, count) => sum + count, 0);
  // "no failing checks", not "doctor passes": the caller may have asked
  // `/doctor` for a subset, and this sentence must be true of whatever ran.
  const tail = ["nothing stalled", "no failing checks"];
  if (total === 0) {
    return done("unknown", "No repositories in scope", tail, [], ", ");
  }
  if (repositories.healthy === total) {
    return done(
      "healthy",
      `All ${plural(total, "repository", "repositories")} healthy`,
      tail,
      [],
      ", ",
    );
  }
  const rest: string[] = [];
  if (repositories.pending > 0) {
    rest.push(`${repositories.pending} pending`);
  }
  if (repositories.suspended > 0) {
    rest.push(`${repositories.suspended} suspended`);
  }
  return done(
    "healthy",
    `${repositories.healthy} of ${plural(total, "repository", "repositories")} healthy (${rest.join(", ")})`,
    tail,
    [],
    ", ",
  );
}
