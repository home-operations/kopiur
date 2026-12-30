import type { ReactNode } from "react";

import type { MaintenanceRow, RunStatusView } from "../api/types";
import { EMPTY_CELL, humanBytes } from "../util/format";
import { ColumnLedger } from "./ColumnLedger";
import { ObjectCell } from "./ObjectCell";
import { healthLamp, healthRank, loudLamp } from "./health";
import { LampBadge } from "./HealthBadge";
import { NotReported } from "./NotReported";
import { WireRef } from "./ObjectRef";
import { RelativeTime } from "./RelativeTime";
import { LastRunCell } from "./LastRun";
import { lastRun, lastRunSortKey } from "./runOutcome";
import { type SortValue, nameValue, timeValue } from "./tableColumns";
import {
  MAINTENANCE_COLUMNS,
  MAINTENANCE_COLUMNS_WITH_ACTION,
  type MaintenanceColumn,
} from "./listColumns";

/**
 * Every `Maintenance` in scope as a ledger: one row per object, its two run
 * tracks across the columns, any manual run, and the control that asks for
 * another.
 *
 * # Managed and hand-authored look identical, and the difference matters
 *
 * kopiur projects a `Maintenance` from a repository's `spec.maintenance`, and
 * honors a hand-authored one it finds instead. Their specs are
 * indistinguishable — the difference is a controller `ownerReference` — so
 * `managedByRepository` is the field that tells a reader whether editing this
 * object will stick or be reconciled away. It is one word after every name
 * ("managed" / "user-authored"), with the consequence in its title and in the
 * drawer (the repository that projected it is the Repository column).
 *
 * # The next run is a column nobody fills yet
 *
 * `Maintenance.status.{quick,full}.nextScheduledAt` is declared on the CRD and
 * written by no controller (`components/unwired.ts`), so both next-run
 * columns would read "not reported" on every row. They are there, off by
 * default, and say so in words when turned on; the value is read first, so
 * the day a controller writes it the number simply appears.
 *
 * # A run time with no verdict is a run, not "no run"
 *
 * See `runStarted`: `lastRunAt` is stamped when a run starts, the verdict when
 * its Job finishes.
 *
 * Presentation only: the run control is built by the route, which owns the
 * hooks.
 */
export interface MaintenanceTableProps {
  rows: readonly MaintenanceRow[];
  /** The "run now" control for one row, built by the route. */
  renderAction?: ((row: MaintenanceRow) => ReactNode) | undefined;
  now?: Date | undefined;
  /** Where the Columns menu is drawn instead of above the table (`ColumnLedger`). */
  toolsSlot?: HTMLElement | null | undefined;
}

export function MaintenanceTable({
  rows,
  renderAction,
  now = new Date(),
  toolsSlot,
}: MaintenanceTableProps) {
  return (
    <ColumnLedger
      id="maintenance"
      rowLinks
      label="Maintenance"
      className="maintenance-table"
      columns={renderAction === undefined ? MAINTENANCE_COLUMNS : MAINTENANCE_COLUMNS_WITH_ACTION}
      rows={rows}
      rowKey={(row) => `${row.namespace}/${row.name}`}
      rowProps={() => ({ "data-kind": "maintenance" })}
      cell={(row, id) => maintenanceCell(row, id, now, renderAction)}
      sortValue={maintenanceSortValue}
      toolsSlot={toolsSlot}
    />
  );
}

function maintenanceSortValue(row: MaintenanceRow, id: MaintenanceColumn): SortValue {
  switch (id) {
    case "maintenance":
      return nameValue(row.name, row.namespace);
    case "repository":
      return row.repository;
    case "lastRun":
      return healthRank(lastRunSortKey(lastRun(row)));
    case "quickLast":
      return timeValue(row.quick.lastRunAt);
    case "quickNext":
      return timeValue(row.quick.nextScheduledAt);
    case "quickFailures":
      return row.quick.consecutiveFailures;
    case "fullLast":
      return timeValue(row.full.lastRunAt);
    case "fullNext":
      return timeValue(row.full.nextScheduledAt);
    case "fullFailures":
      return row.full.consecutiveFailures;
    case "reclaimed":
      // The same figure the cell shows: the full track's, else the quick one's.
      return row.full.lastContentReclaimedBytes ?? row.quick.lastContentReclaimedBytes ?? null;
    case "manual":
    case "action":
      return null;
    default:
      return id satisfies never;
  }
}

function maintenanceCell(
  row: MaintenanceRow,
  id: MaintenanceColumn,
  now: Date,
  renderAction: MaintenanceTableProps["renderAction"],
): ReactNode {
  switch (id) {
    case "maintenance":
      return (
        <ObjectCell kind="maintenance" name={row.name} namespace={row.namespace}>
          <span
            className="table__note"
            title={
              row.managedByRepository
                ? "Projected from the repository's spec.maintenance: edits here are reconciled away."
                : "Written by hand: the operator honors it and never rewrites it."
            }
          >
            {row.managedByRepository ? "managed" : "user-authored"}
          </span>
        </ObjectCell>
      );
    case "repository":
      return <WireRef value={row.repository} contextNamespace={row.namespace} />;
    case "lastRun":
      return <LastRunCell row={row} started={runStarted(row)} />;
    case "quickLast":
      return <LastRun track={row.quick} now={now} />;
    case "quickNext":
      return <NextRun track={row.quick} now={now} field="maintenanceQuickNextRun" />;
    case "quickFailures":
      return <Failures track={row.quick} />;
    case "fullLast":
      return <LastRun track={row.full} now={now} />;
    case "fullNext":
      return <NextRun track={row.full} now={now} field="maintenanceFullNextRun" />;
    case "fullFailures":
      return <Failures track={row.full} />;
    case "reclaimed": {
      // Full maintenance is what drops unreachable content; a quick run's
      // figure, when one is written, is shown if the full track has none.
      const bytes = row.full.lastContentReclaimedBytes ?? row.quick.lastContentReclaimedBytes;
      return bytes !== null && bytes !== undefined ? humanBytes(bytes) : EMPTY_CELL;
    }
    case "manual":
      return <ManualRun row={row} now={now} />;
    case "action":
      return renderAction?.(row) ?? null;
    default:
      return id satisfies never;
  }
}

/**
 * Whether either track has a run time. The mover stamps `lastRunAt` when a
 * run starts and the operator records its verdict only once the Job has
 * finished, so a row can have a run "3s ago" and no verdict — which is a run
 * under way (or one that yielded the lease), not "no run".
 */
function runStarted(row: MaintenanceRow): boolean {
  const ran = (track: RunStatusView) => track.lastRunAt !== null && track.lastRunAt !== undefined;
  return ran(row.quick) || ran(row.full);
}

/**
 * When a track last ran and, beside it, how many runs in a row have failed —
 * only when some have: a `0` on every healthy row is a column of nothing.
 */
function LastRun({ track, now }: { track: RunStatusView; now: Date }) {
  return (
    <span className="maintenance-table__last">
      <RelativeTime
        at={track.lastRunAt}
        now={now}
        absent={<LampBadge lamp={loudLamp("never run")} />}
      />
      {track.consecutiveFailures > 0 ? (
        <LampBadge
          lamp={healthLamp("failed")}
          label={`${String(track.consecutiveFailures)} failed`}
        />
      ) : null}
    </span>
  );
}

function NextRun({
  track,
  now,
  field,
}: {
  track: RunStatusView;
  now: Date;
  field: "maintenanceQuickNextRun" | "maintenanceFullNextRun";
}) {
  return (
    <RelativeTime at={track.nextScheduledAt} now={now} absent={<NotReported field={field} />} />
  );
}

/**
 * Failures since the last success. The one place a bare number carried the
 * alarm: a red "2" beside a plain "0" differed by hue and nothing else, and
 * with the icon `aria-hidden` a screen reader heard only the digit. The count
 * stays the visible word, and the lamp's own word is spoken after it.
 */
function Failures({ track }: { track: RunStatusView }) {
  return track.consecutiveFailures > 0 ? (
    <LampBadge lamp={healthLamp("failed")} label={String(track.consecutiveFailures)} />
  ) : (
    "0"
  );
}

/**
 * The manual run, when there is one.
 *
 * `requestedAt` is the token the operator echoes back on the run it produced,
 * which is how a previous run's outcome is told apart from the one just asked
 * for — so it is shown rather than collapsed into "a run was requested".
 */
function ManualRun({ row, now }: { row: MaintenanceRow; now: Date }) {
  const manual = row.manualRun;
  if (manual === null || manual === undefined) {
    return EMPTY_CELL;
  }
  // One instant, the later one: when it finished, else when it was asked
  // for. The drawer shows both.
  const done = manual.completedAt !== null && manual.completedAt !== undefined;
  const at = done ? manual.completedAt : manual.requestedAt;
  return (
    <span title={done ? "When the manual run finished" : "When the manual run was asked for"}>
      <span className="mono">{manual.mode ?? "run"}</span> {manual.phase ?? "requested"}
      {at !== null && at !== undefined ? (
        <>
          {" "}
          <span className="visually-hidden">{done ? "finished" : "asked for"} </span>
          <RelativeTime at={at} now={now} absent={null} />
        </>
      ) : null}
    </span>
  );
}
