/**
 * The list tables' columns, one declaration per table: what each shows, how
 * wide, and which sort. Here rather than beside each table so the sorting
 * test can read them, and a component file exports only components.
 */
import type { ColumnSpec } from "./tableColumns";

export type RepositoryColumn =
  | "repository"
  | "health"
  | "phase"
  | "access"
  | "admits"
  | "backend"
  | "snapshots"
  | "size"
  | "indexBlobs"
  | "lastObserved";

export const REPOSITORY_COLUMNS: readonly ColumnSpec<RepositoryColumn>[] = [
  // Wide enough for the name, its namespace and the kind's word on one line.
  {
    id: "repository",
    label: "Repository",
    width: 360,
    min: 260,
    locked: true,
    sort: "text",
  },
  { id: "health", label: "Health", width: 120, min: 120, sort: "state", primary: true },
  // Ready on every repository that is Healthy: Health already says it.
  { id: "phase", label: "Phase", width: 120, min: 80, sort: "text", defaultHidden: true },
  { id: "access", label: "Access", width: 130, min: 110 },
  // Who may write into a ClusterRepository; a Repository admits its own namespace.
  { id: "admits", label: "Admits", width: 190, min: 130 },
  { id: "backend", label: "Backend", width: 100, min: 90, sort: "text" },
  { id: "snapshots", label: "Snapshots", width: 100, min: 96, numeric: true, sort: "number" },
  { id: "size", label: "Size", width: 90, min: 84, numeric: true, sort: "number" },
  {
    id: "indexBlobs",
    label: "Index blobs",
    width: 110,
    min: 104,
    numeric: true,
    sort: "number",
  },
  // No controller writes it yet (`unwired.ts`): "not reported" on every row.
  {
    id: "lastObserved",
    label: "Last observed",
    width: 150,
    min: 130,
    sort: "time",
    defaultHidden: true,
  },
];

export type PolicyColumn =
  | "policy"
  | "writesInto"
  | "state"
  | "lastRun"
  | "lastSnapshot"
  | "lastVerified"
  | "snapshots";

export const POLICY_COLUMNS: readonly ColumnSpec<PolicyColumn>[] = [
  // Floors that add up to less than a desktop card (1150px) with the Last run
  // column in. State holds the policy's pill — "Repository missing" is its
  // longest word — so it keeps 170; the two time columns hold a relative time
  // or a quiet "never verified", not a pill, and give that room up.
  { id: "policy", label: "Policy", width: 280, min: 200, locked: true, sort: "text" },
  { id: "writesInto", label: "Writes into", width: 240, min: 180 },
  { id: "state", label: "State", width: 180, min: 170, sort: "state", primary: true },
  // A failure message wraps under the pill, three lines of it.
  { id: "lastRun", label: "Last run", width: 190, min: 150, sort: "state" },
  { id: "lastSnapshot", label: "Last snapshot", width: 140, min: 130, sort: "time" },
  { id: "lastVerified", label: "Last verified", width: 140, min: 130, sort: "time" },
  { id: "snapshots", label: "Snapshots", width: 110, min: 110, numeric: true, sort: "number" },
];

export type ScheduleColumn =
  | "schedule"
  | "cron"
  | "fires"
  | "state"
  | "lastFire"
  | "nextFire"
  | "action";

export const SCHEDULE_COLUMNS: readonly ColumnSpec<ScheduleColumn>[] = [
  {
    id: "schedule",
    label: "Schedule",
    width: 300,
    min: 220,
    locked: true,
    sort: "text",
  },
  { id: "cron", label: "Cron", width: 200, min: 200, className: "mono schedule-table__cron" },
  { id: "fires", label: "Fires", width: 180, min: 160 },
  // State also carries a failed last run's message and the readiness clause
  // (`LastRunCell`): a column of its own would push the floors past the card.
  { id: "state", label: "State", width: 170, min: 140, sort: "state", primary: true },
  // Floors sized to their longest words ("never fired", "none computed"), not
  // to their declared widths: with the action column the floors must sum to
  // less than a desktop card (1440px viewport, a 1150px card), or the table
  // scrolls and clips the row's Suspend button at the card's edge.
  { id: "lastFire", label: "Last fire", width: 110, min: 110, numeric: true, sort: "time" },
  { id: "nextFire", label: "Next fire", width: 120, min: 120, numeric: true, sort: "time" },
];

/** With the route's suspend control: a column of buttons, kept last. */
export const SCHEDULE_COLUMNS_WITH_ACTION: readonly ColumnSpec<ScheduleColumn>[] = [
  ...SCHEDULE_COLUMNS,
  {
    id: "action",
    label: "Action",
    width: 130,
    min: 130,
    locked: true,
    resizable: false,
    className: "schedule-table__action",
  },
];

export type RestoreColumn = "restore" | "phase" | "route" | "repository" | "restored" | "started";

export const RESTORE_COLUMNS: readonly ColumnSpec<RestoreColumn>[] = [
  {
    id: "restore",
    label: "Restore",
    width: 300,
    min: 220,
    locked: true,
    sort: "text",
  },
  { id: "phase", label: "Phase", width: 140, min: 130, sort: "state", primary: true },
  { id: "route", label: "Reads → writes", width: 220, min: 140 },
  { id: "repository", label: "Repository", width: 240, min: 220, sort: "text" },
  { id: "restored", label: "Restored", width: 140, min: 100, numeric: true, sort: "number" },
  { id: "started", label: "Started", width: 120, min: 110, numeric: true, sort: "time" },
];

export type MaintenanceColumn =
  | "maintenance"
  | "repository"
  | "lastRun"
  | "quickLast"
  | "quickNext"
  | "quickFailures"
  | "fullLast"
  | "fullNext"
  | "fullFailures"
  | "reclaimed"
  | "manual"
  | "action";

/**
 * Two run tracks, each with a last run, a next run and a failure count. Shown
 * by default: when each track last ran — with its failure count beside the
 * time when there is one — so the table fits a desktop card
 * (`listColumns.test.ts`). The next-run columns are off because no controller
 * writes them yet; the failure counts are off because they are `0` on every
 * healthy row and said in the last-run cell on the others. All four are in
 * the Columns menu.
 */
export const MAINTENANCE_COLUMNS: readonly ColumnSpec<MaintenanceColumn>[] = [
  {
    id: "maintenance",
    label: "Maintenance",
    width: 290,
    min: 240,
    locked: true,
    sort: "text",
  },
  { id: "repository", label: "Repository", width: 180, min: 170, sort: "text" },
  { id: "lastRun", label: "Last run", width: 140, min: 130, sort: "state", primary: true },
  { id: "quickLast", label: "Quick last run", width: 130, min: 120, sort: "time" },
  {
    id: "quickNext",
    label: "Quick next run",
    width: 140,
    min: 140,
    defaultHidden: true,
    sort: "time",
  },
  {
    id: "quickFailures",
    label: "Quick failures",
    width: 130,
    min: 130,
    sort: "number",
    defaultHidden: true,
  },
  { id: "fullLast", label: "Full last run", width: 130, min: 120, sort: "time" },
  {
    id: "fullNext",
    label: "Full next run",
    width: 140,
    min: 130,
    defaultHidden: true,
    sort: "time",
  },
  {
    id: "fullFailures",
    label: "Full failures",
    width: 120,
    min: 120,
    sort: "number",
    defaultHidden: true,
  },
  { id: "reclaimed", label: "Reclaimed", width: 96, min: 96, numeric: true, sort: "number" },
  { id: "manual", label: "Manual run", width: 180, min: 110 },
];

/** With the route's run control: a column of buttons, kept last. */
export const MAINTENANCE_COLUMNS_WITH_ACTION: readonly ColumnSpec<MaintenanceColumn>[] = [
  ...MAINTENANCE_COLUMNS,
  { id: "action", label: "Run", width: 96, min: 96, locked: true, resizable: false },
];

export type ReplicationColumn =
  | "replication"
  | "state"
  | "copies"
  | "schedule"
  | "lastReplicated"
  | "lastRun"
  | "run";

export const REPLICATION_COLUMNS: readonly ColumnSpec<ReplicationColumn>[] = [
  {
    id: "replication",
    label: "Replication",
    width: 380,
    min: 260,
    locked: true,
    sort: "text",
  },
  { id: "state", label: "State", width: 140, min: 130, sort: "state", primary: true },
  { id: "copies", label: "Copies", width: 240, min: 160 },
  { id: "schedule", label: "Schedule", width: 130, min: 110 },
  { id: "lastReplicated", label: "Last replicated", width: 150, min: 150, sort: "time" },
  { id: "lastRun", label: "Last run", width: 220, min: 130 },
  { id: "run", label: "Run", width: 130, min: 120, locked: true, resizable: false },
];

export type DoctorColumn = "outcome" | "check" | "scope" | "finding";

/**
 * The outcome and the check name the row, so neither can be hidden or moved;
 * the finding is the prose column and takes the room that is left.
 */
export const DOCTOR_COLUMNS: readonly ColumnSpec<DoctorColumn>[] = [
  {
    id: "outcome",
    label: "Outcome",
    width: 130,
    min: 130,
    locked: true,
    sort: "state",
    primary: true,
  },
  { id: "check", label: "Check", width: 240, min: 140, locked: true, sort: "text" },
  {
    id: "scope",
    label: "Scope",
    width: 200,
    min: 160,
    className: "doctor-checks__scope",
    sort: "text",
  },
  { id: "finding", label: "Finding", width: 400, min: 260 },
];

export type GateColumn = "severity" | "condition" | "blockedWhen" | "reason" | "appliesTo";

/** Severity and condition name the gate, so they stay; the reason takes what is left. */
export const GATE_COLUMNS: readonly ColumnSpec<GateColumn>[] = [
  {
    id: "severity",
    label: "Severity",
    width: 130,
    min: 130,
    locked: true,
    sort: "state",
    primary: true,
  },
  {
    id: "condition",
    label: "Condition",
    width: 240,
    min: 120,
    locked: true,
    className: "mono",
    sort: "text",
  },
  {
    id: "blockedWhen",
    label: "Blocked when",
    width: 160,
    min: 130,
    className: "mono gate-list__status",
  },
  { id: "reason", label: "Reason", width: 300, min: 180, className: "mono", sort: "text" },
  { id: "appliesTo", label: "Applies to", width: 260, min: 150 },
];

export type SnapshotColumn =
  | "snapshot"
  | "phase"
  | "origin"
  | "policy"
  | "repository"
  | "size"
  | "files"
  | "started"
  | "took";

export const SNAPSHOT_COLUMNS: readonly ColumnSpec<SnapshotColumn>[] = [
  // The name gets the room: a snapshot's name carries its policy, a timestamp
  // and often a repository, and a row is one line tall only while it fits.
  // Every other column is declared near its floor, so the slack of a wide
  // window goes to the name rather than to the last column.
  {
    id: "snapshot",
    label: "Snapshot",
    width: 520,
    min: 220,
    locked: true,
    sort: "text",
  },
  { id: "phase", label: "Phase", width: 116, min: 116, sort: "state", primary: true },
  { id: "origin", label: "Origin", width: 100, min: 96, sort: "text" },
  // Wide enough for a 15-character name beside its glyph on one line.
  { id: "policy", label: "Policy", width: 170, min: 164, sort: "text" },
  {
    id: "repository",
    label: "Repository",
    width: 170,
    min: 164,
    className: "snapshot-table__repository",
    sort: "text",
  },
  { id: "size", label: "Size", width: 84, min: 84, numeric: true, sort: "number" },
  { id: "files", label: "Files", width: 64, min: 60, numeric: true, sort: "number" },
  { id: "started", label: "Started", width: 80, min: 76, numeric: true, sort: "time" },
  { id: "took", label: "Took", width: 64, min: 60, numeric: true, sort: "number" },
];
