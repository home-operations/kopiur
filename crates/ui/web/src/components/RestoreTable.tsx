import type { ReactNode } from "react";

import type { RestoreRow } from "../api/types";
import { ColumnLedger } from "./ColumnLedger";
import { ObjectCell } from "./ObjectCell";
import { LampBadge } from "./HealthBadge";
import { restorePhaseLamp, restoreProgress, restoreStart } from "./restore";
import { WireRef } from "./ObjectRef";
import { RelativeTime } from "./RelativeTime";
import { type SortValue, nameValue, timeValue } from "./tableColumns";
import { RESTORE_COLUMNS, type RestoreColumn } from "./listColumns";
import { healthRank } from "./health";

/**
 * Every `Restore` in scope: where it reads, where it writes, how far it got.
 *
 * The lamp is the phase wearing a colour — see `restore.ts`; the operator
 * publishes no health for a restore, and the mapping is one-to-one with the
 * phases the CRD defines, so nothing is inferred.
 *
 * There is no percentage column and there must not be: `status.progress`
 * carries bytes and files with no total to divide by, so a percentage would
 * have to be invented, and a restore showing a fabricated one is worse than a
 * restore showing bytes.
 *
 * Unsorted, the rows are in the server's order — newest first by creation,
 * which every restore has. Sorting by Started is a person's choice, and one
 * whose start was not recorded then sits last, as any row without a value.
 */
export interface RestoreTableProps {
  restores: readonly RestoreRow[];
  now?: Date | undefined;
  /** Where the Columns menu is drawn instead of above the table (`ColumnLedger`). */
  toolsSlot?: HTMLElement | null | undefined;
}

export function RestoreTable({ restores, now = new Date(), toolsSlot }: RestoreTableProps) {
  return (
    <ColumnLedger
      id="restores"
      rowLinks
      label="Restores"
      className="restore-table"
      columns={RESTORE_COLUMNS}
      rows={restores}
      rowKey={(r) => `${r.namespace}/${r.name}`}
      rowProps={() => ({ "data-kind": "restore" })}
      cell={(restore, id) => restoreCell(restore, id, now)}
      sortValue={restoreSortValue}
      toolsSlot={toolsSlot}
    />
  );
}

function restoreSortValue(restore: RestoreRow, id: RestoreColumn): SortValue {
  switch (id) {
    case "restore":
      return nameValue(restore.name, restore.namespace);
    case "phase":
      return healthRank(restorePhaseLamp(restore.phase).key);
    case "repository":
      return restore.repository ?? null;
    case "restored":
      // Bytes, the cell's first figure; a restore that reports only files
      // has nothing comparable to sort by.
      return restore.bytesRestored ?? null;
    case "started":
      return timeValue(restore.startTime);
    case "route":
      return null;
    default:
      return id satisfies never;
  }
}

function restoreCell(restore: RestoreRow, id: RestoreColumn, now: Date): ReactNode {
  switch (id) {
    case "restore":
      return (
        <ObjectCell
          kind="restore"
          name={restore.name}
          namespace={restore.namespace}
          className="restore-table__object"
        />
      );
    case "phase":
      return <LampBadge lamp={restorePhaseLamp(restore.phase)} />;
    case "route":
      return (
        <div className="restore-table__route">
          <span className="mono">{restore.sourceKind ?? "source not pinned"}</span>
          <span className="table__arrow" aria-hidden="true">
            →
          </span>
          <span className="visually-hidden">into</span>
          <span className="mono">{restore.targetKind}</span>
          {restore.claims.length > 0 ? (
            <span className="table__note">
              {restore.claims.length} {restore.claims.length === 1 ? "claim" : "claims"}
            </span>
          ) : null}
        </div>
      );
    case "repository":
      return <WireRef value={restore.repository} contextNamespace={restore.namespace} />;
    case "restored":
      return restoreProgress(restore);
    case "started": {
      // "not started" only of a restore still waiting; one that ran without
      // its start being written says exactly that (`restoreStart`).
      const start = restoreStart(restore);
      return "at" in start ? (
        <RelativeTime at={start.at} now={now} absent={null} />
      ) : (
        <span className="restore-table__absent">{start.absent}</span>
      );
    }
    default:
      return id satisfies never;
  }
}
