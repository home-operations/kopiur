import type { ReactNode } from "react";

import type { ScheduleRow } from "../api/types";
import { ColumnLedger } from "./ColumnLedger";
import { ObjectCell } from "./ObjectCell";
import { LampBadge } from "./HealthBadge";
import { healthRank } from "./health";
import {
  firesBySelector,
  scheduleCron,
  scheduleFires,
  scheduleState,
  scheduleStateLamp,
} from "./schedule";
import { ObjectRef } from "./ObjectRef";
import { RelativeTime } from "./RelativeTime";
import { LastRunCell } from "./LastRun";
import { lastRun, readinessGated } from "./runOutcome";
import { Message } from "./Message";
import { type SortValue, nameValue, timeValue } from "./tableColumns";
import { SCHEDULE_COLUMNS, SCHEDULE_COLUMNS_WITH_ACTION, type ScheduleColumn } from "./listColumns";

/**
 * Every `SnapshotSchedule` in scope: the cron, what it fires, when it last
 * fired and when it fires next.
 *
 * As on the policies ledger there is no health column, because a schedule
 * publishes none. Its State column is the same pill as its card
 * (`scheduleStateLamp`): Suspended, Blocked with the gate's own message, a
 * loud "N failed runs", or Active — with the last run's verdict beneath it
 * (`LastRunCell`).
 *
 * Presentation only: the suspend control is built by the route, which owns
 * the hooks, so this table renders with no query client.
 */
export interface ScheduleTableProps {
  schedules: readonly ScheduleRow[];
  /** The suspend/resume control for one row, built by the route. */
  renderAction?: ((schedule: ScheduleRow) => ReactNode) | undefined;
  now?: Date | undefined;
  /** Where the Columns menu is drawn instead of above the table (`ColumnLedger`). */
  toolsSlot?: HTMLElement | null | undefined;
}

export function ScheduleTable({
  schedules,
  renderAction,
  now = new Date(),
  toolsSlot,
}: ScheduleTableProps) {
  return (
    <ColumnLedger
      id="schedules"
      rowLinks
      label="Schedules"
      className="schedule-table"
      columns={renderAction === undefined ? SCHEDULE_COLUMNS : SCHEDULE_COLUMNS_WITH_ACTION}
      rows={schedules}
      rowKey={(s) => `${s.namespace}/${s.name}`}
      rowProps={() => ({ "data-kind": "snapshot-schedule" })}
      cell={(schedule, id) => scheduleCell(schedule, id, now, renderAction)}
      sortValue={scheduleSortValue}
      toolsSlot={toolsSlot}
    />
  );
}

function scheduleSortValue(schedule: ScheduleRow, id: ScheduleColumn): SortValue {
  switch (id) {
    case "schedule":
      return nameValue(schedule.name, schedule.namespace);
    case "state":
      return stateSortValue(schedule);
    case "lastFire":
      return timeValue(schedule.lastFire);
    case "nextFire":
      return timeValue(schedule.nextFire);
    case "cron":
    case "fires":
    case "action":
      return null;
    default:
      return id satisfies never;
  }
}

/** The State cell's own reading, ranked the way its pill is lit. */
function stateSortValue(schedule: ScheduleRow): SortValue {
  const { kind } = scheduleState(schedule);
  switch (kind) {
    case "suspended":
      return healthRank("suspended");
    case "gated":
    case "failing":
      return healthRank("failed");
    case "active":
      return healthRank("healthy");
    default:
      return kind satisfies never;
  }
}

function scheduleCell(
  schedule: ScheduleRow,
  id: ScheduleColumn,
  now: Date,
  renderAction: ScheduleTableProps["renderAction"],
): ReactNode {
  switch (id) {
    case "schedule":
      return (
        <ObjectCell
          kind="snapshotSchedule"
          name={schedule.name}
          namespace={schedule.namespace}
          className="schedule-table__object"
        />
      );
    case "cron":
      return scheduleCron(schedule);
    case "fires":
      return <Fires schedule={schedule} />;
    case "state":
      return <State schedule={schedule} />;
    case "lastFire":
      return <Fire at={schedule.lastFire} now={now} never="never fired" />;
    case "nextFire":
      return <Fire at={schedule.nextFire} now={now} never="none computed" />;
    case "action":
      return renderAction?.(schedule) ?? null;
    default:
      return id satisfies never;
  }
}

/**
 * The state pill, and under it — only when there is something to say — what
 * the newest completed run did: the failure in the operator's words, and
 * whether `Ready` waits on it. A failure streak
 * is already the pill ("N failed runs"), so the verdict is not lit twice.
 */
function State({ schedule }: { schedule: ScheduleRow }) {
  const state = scheduleState(schedule);
  return (
    <div className="run-outcome">
      <LampBadge lamp={scheduleStateLamp(state)} />
      {state.kind === "gated" ? (
        <span className="table__note run-outcome__why" title={state.gate.message}>
          <Message text={state.gate.message} />
        </span>
      ) : null}
      {/* Only what the row does not already say: a schedule that fired and
          succeeded is "Active", and one that never fired says so under Last
          fire. A failure's message and a readiness gate are the news. */}
      {lastRun(schedule) === "failed" || readinessGated(schedule.readinessMode) ? (
        <LastRunCell row={schedule} verdict="note" failureShown={state.kind === "failing"} />
      ) : null}
    </div>
  );
}

/**
 * What the schedule fires, and how it picked it.
 *
 * A selector is marked as one, because the two are answered differently: a
 * name is a name, while a selector's membership changes whenever a policy's
 * labels do — and a policy that drops the label stops being backed up with no
 * change to the schedule at all.
 */
function Fires({ schedule }: { schedule: ScheduleRow }) {
  const bySelector = firesBySelector(schedule);
  const named = schedule.policy;
  const fires = scheduleFires(schedule);
  if (named === null || named === undefined || named.length === 0) {
    if (!bySelector) {
      return <span className="table__never">{fires}</span>;
    }
    return (
      <div className="schedule-table__fires">
        <span className="mono">{fires}</span>
        <span
          className="table__note"
          title="Every policy carrying these labels is fired; membership follows the policies' labels."
        >
          selector
        </span>
      </div>
    );
  }
  return (
    <div className="schedule-table__fires">
      <ObjectRef
        kind="snapshotPolicy"
        name={named}
        namespace={schedule.namespace}
        contextNamespace={schedule.namespace}
      />
    </div>
  );
}

/**
 * A fire time, or the word for its absence.
 *
 * "Never fired" and "no next fire computed" are different absences and are
 * worded differently: the first is a schedule that has never done its job,
 * the second usually a suspended one the operator has stopped computing slots
 * for.
 */
function Fire({ at, now, never }: { at: string | null | undefined; now: Date; never: string }) {
  return (
    <RelativeTime
      at={at}
      now={now}
      absent={<span className="schedule-table__absent">{never}</span>}
    />
  );
}
