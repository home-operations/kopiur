/**
 * Reading a `RepositorySummary`: the narrowings, labels and one-sentence
 * verdict the list and the detail both need.
 *
 * Two rules this module exists to keep.
 *
 * **The URL segment is the server's, never ours.** Every link and every
 * action body takes `summary.kindPath`, the field the backend added precisely
 * so the SPA holds no CRD-kind-to-segment table (addenda item 16). `kind` is
 * the CRD spelling for display; the two differ in case and punctuation, and
 * the read route and the session-delete route have disagreed about it before.
 *
 * **The lamp is the server's too.** `RepositorySummary.health` is a typed
 * `Health` the backend computed from phase, suspension and gates
 * (`crates/ui/src/api/graph/health.rs::repository_health`). Nothing here recomputes
 * it; `filterByHealth` only files rows under the lamp `healthLamp` already
 * gives them, so a health string this bundle has never seen lands under
 * unknown rather than under healthy.
 */

import type {
  CatalogCoverageView,
  RepositoryAccessView,
  RepositoryPhaseView,
  RepositorySummary,
} from "../api/types";
import { unknownVariant } from "../util/assertNever";
import type { Absence } from "./StatStrip";
import { NOT_REPORTED } from "./unwired";
import { EMPTY_CELL } from "../util/format";
import { HEALTH_ORDER, type HealthKey, type Lamp, healthLamp } from "./health";

/**
 * Whether a value is one of the six lamps — the guard the repositories route
 * validates `?health=` with.
 *
 * The overview's health strip links here with a typed key, so a value that
 * fails this came from a hand-edited or stale URL. The route keeps it and
 * says so rather than filtering to nothing.
 */
export function isHealthKey(value: unknown): value is HealthKey {
  return typeof value === "string" && (HEALTH_ORDER as readonly string[]).includes(value);
}

/**
 * `status.phase` as a word.
 *
 * Narrowed in the shape `crates/ui-model/src/lib.rs` prescribes (addenda item
 * 11): `typeof === "string"` first, then the single-key object. The object arm
 * is `{ unknown: { raw } }`, so a phase a newer operator writes renders as the
 * operator's own word. An absent phase is the ledger's empty cell: the
 * repository has genuinely not been reconciled, which the health lamp already
 * reports as unknown.
 */
export function repositoryPhaseLabel(phase: RepositoryPhaseView | null | undefined): string {
  if (phase === null || phase === undefined) {
    return EMPTY_CELL;
  }
  if (typeof phase === "string") {
    switch (phase) {
      case "pending":
        return "Pending";
      case "initializing":
        return "Initializing";
      case "ready":
        return "Ready";
      case "degraded":
        return "Degraded";
      case "failed":
        return "Failed";
      default:
        return unknownVariant(phase, "RepositoryPhaseView");
    }
  }
  return phase.unknown.raw;
}

/**
 * `status.catalog.coverage` as a qualifier for the discovered-backup count
 * (#476). A `complete` or unreported scan needs none — the count is the whole
 * repository — so this returns `null` and the count stands alone. Otherwise the
 * count is only the newest window, and saying so is the point of the field.
 * What a partial listing leaves out depends on how the repository is reached.
 */
export function catalogCoverageNote(
  coverage: CatalogCoverageView | null | undefined,
  access: RepositoryAccessView,
): string | null {
  if (coverage === null || coverage === undefined) {
    return null;
  }
  if (typeof coverage === "string") {
    switch (coverage) {
      case "complete":
        return null;
      case "capped":
        return "newest window only";
      case "partial":
        return partialNote(access);
      default:
        return unknownVariant(coverage, "CatalogCoverageView");
    }
  }
  return coverage.unknown.raw;
}

/** How a repository is reached, as everything on screen reads it. */
type Access =
  | { kind: "direct" }
  | { kind: "hostsWebUi" }
  | { kind: "kopiaServer"; server: KopiaServer }
  /** Missing, or a variant this bundle does not know: never taken for direct storage. */
  | { kind: "unknown"; label: string };

/** The kopia server in front of a repository, as far as its spec is readable. */
type KopiaServer = Extract<RepositoryAccessView, { kopiaServer: unknown }>["kopiaServer"];

/**
 * The one reading of the wire value; everything below switches on its result, so
 * a new variant does not compile until each of them has an answer for it.
 *
 * The type says the field is always there. While a new version rolls out, an old
 * pod can still answer a new page without it.
 */
export function readAccess(access: RepositoryAccessView | undefined): Access {
  if (access === undefined) {
    return { kind: "unknown", label: NOT_REPORTED };
  }
  if (typeof access === "string") {
    switch (access) {
      case "direct":
      case "hostsWebUi":
        return { kind: access };
      default:
        return { kind: "unknown", label: unknownVariant(access, "RepositoryAccessView") };
    }
  }
  if ("kopiaServer" in access) {
    return { kind: "kopiaServer", server: access.kopiaServer };
  }
  return { kind: "unknown", label: unknownVariant(access, "RepositoryAccessView") };
}

/**
 * How kopiur reaches the repository — deliberately not `mode`.
 *
 * `access` and `mode` are independent (the summary's own doc says so): a
 * read-only repository can be behind a kopia server or opened directly, and a
 * UI that conflated them could not say which.
 */
export function accessLabel(view: RepositoryAccessView): string {
  const access = readAccess(view);
  switch (access.kind) {
    case "direct":
      return "Direct to backend";
    case "hostsWebUi":
      return "Direct, hosts a web UI";
    case "kopiaServer":
      return "Through a kopia server";
    case "unknown":
      return access.label;
  }
}

/** The kopia server kopiur logs in to for this repository; `null` when none is known. */
export function kopiaServer(view: RepositoryAccessView): KopiaServer | null {
  const access = readAccess(view);
  return access.kind === "kopiaServer" ? access.server : null;
}

/**
 * A number about the repository's storage, or why there is none.
 *
 * Only a kopia server sees the storage behind it. What the operator adds up
 * there is the size of the snapshots its login is shown, which would read as
 * the size of the repository.
 */
export function storageFact<T>(view: RepositoryAccessView, value: T): T | Absence {
  const access = readAccess(view);
  switch (access.kind) {
    case "direct":
    case "hostsWebUi":
      return value;
    case "kopiaServer":
      return { absent: "quiet", text: "not visible" };
    case "unknown":
      return { absent: "quiet", text: NOT_REPORTED };
  }
}

/** Whether {@link storageFact} shows the number, for whatever else would reveal it. */
export function storageVisible(view: RepositoryAccessView): boolean {
  return storageFact(view, null) === null;
}

/** How movers reach it, as a clause of the verdict. */
function accessClause(view: RepositoryAccessView): string {
  const access = readAccess(view);
  switch (access.kind) {
    case "direct":
    case "hostsWebUi":
      return "reached directly by every mover";
    case "kopiaServer":
      return "reached through a kopia server";
    case "unknown":
      return `access ${access.label}`;
  }
}

/** Why a partial listing falls short of the repository. */
function partialNote(view: RepositoryAccessView): string {
  const access = readAccess(view);
  switch (access.kind) {
    case "direct":
    case "hostsWebUi":
      return "newest window only; deleted snapshots are not expired";
    case "kopiaServer":
      // The listing can be cut short as well, and the wire does not say which it was.
      return "at most what the server shows this login, and possibly only the newest; deleted snapshots are not expired";
    case "unknown":
      return "possibly not all of them; deleted snapshots are not expired";
  }
}

/** The rows whose lamp is `health`; every row when no lamp is asked for. */
export function filterByHealth(
  rows: readonly RepositorySummary[],
  health: HealthKey | undefined,
): RepositorySummary[] {
  if (health === undefined) {
    return [...rows];
  }
  return rows.filter((row) => healthLamp(row.health).key === health);
}

/**
 * The token `SuspendBody.kind` and `ScanCatalogBody.kind` take for this row,
 * as the closed union `SuspendToggle` and `suspendable` key on.
 *
 * Keyed on `kindPath` — the server's own canonical routing token, which both
 * action handlers parse with `RepositoryKindPath::parse`
 * (`crates/ui/src/actions/targets.rs`) — rather than on the display `kind` or on
 * the absence of a namespace. One field decides the segment, the body, the
 * capability and the review namespace (via `suspendable`), so they cannot
 * disagree.
 */
export function repositorySuspendKind(
  summary: RepositorySummary,
): "repository" | "cluster-repository" {
  return summary.kindPath === "cluster-repository" ? "cluster-repository" : "repository";
}

/** A lamp and the one sentence beside it. */
export interface RepositoryVerdict {
  lamp: Lamp;
  text: string;
}

/**
 * One sentence answering "what is this repository doing?", for the detail
 * screen's verdict line.
 *
 * The lamp is the server's `health` — never re-derived — and the sentence
 * never asserts more than the row carries: with no phase it says the operator
 * has written none rather than naming one, and a `mode` string this bundle
 * does not know is printed as the server's own word rather than guessed at.
 */
export function repositoryVerdict(summary: RepositorySummary): RepositoryVerdict {
  const lamp = healthLamp(summary.health);
  const phase =
    summary.phase === null || summary.phase === undefined
      ? "the operator has written no phase yet"
      : `phase ${repositoryPhaseLabel(summary.phase)}`;
  const access = accessClause(summary.access);
  const clause = summary.suspended
    ? `it is suspended, so it is taking no new backups (${phase})`
    : `${phase}, ${modeClause(summary.mode)}, ${access}`;
  return { lamp, text: `${lamp.word}: ${clause}.` };
}

/**
 * `spec.mode` in words. The two the CRD has are spelled out; anything else is
 * the server's own string, because a mode this bundle cannot interpret must
 * not be described as either of the two it knows.
 */
function modeClause(mode: string): string {
  if (mode === "ReadWrite") {
    return "read-write";
  }
  if (mode === "ReadOnly") {
    return "read-only, so nothing may be written to it";
  }
  return `mode ${mode}`;
}
