import { PlayCircle } from "lucide-react";
import type { ReactNode } from "react";

import { useReplicationRun } from "../api/hooks";
import { lagSeries, lagShare } from "../charts/lag";
import { ActionButton } from "./ActionButton";
import { ColumnLedger } from "./ColumnLedger";
import { ObjectCell } from "./ObjectCell";
import { HealthBadge } from "./HealthBadge";
import {
  type ReplicationRow,
  lastRunBrief,
  lastRunSummary,
  replicationHealth,
  replicationStateLabel,
} from "./replication";
import { NotReported } from "./NotReported";
import { WireRef } from "./ObjectRef";
import { RelativeTime } from "./RelativeTime";
import { KIND_META } from "./kind";
import { useCapabilityReason } from "./useCapabilityReason";
import { type SortValue, nameValue, timeValue } from "./tableColumns";
import { REPLICATION_COLUMNS, type ReplicationColumn } from "./listColumns";
import { healthLamp, healthRank } from "./health";

/**
 * Both replication kinds in one ledger, worst question first: how far behind
 * is each copy?
 *
 * Lag is the column this table exists for. A replication that has never
 * succeeded reads "never" rather than an empty cell, because that is the most
 * alarming fact the table can carry and a dash would bury it.
 *
 * There is no "next run": `RepositoryReplication.status.nextScheduledAt` is
 * declared and written by nothing (the wiring ratchet's never-written set),
 * and `SnapshotReplication` has no such field on the CRD at all. The cron
 * expression is what says when the next run is due, and the drawer says the
 * rest.
 */
export interface ReplicationTableProps {
  rows: readonly ReplicationRow[];
  /** The clock lag is measured against. */
  now?: Date | undefined;
  /** Where the Columns menu is drawn instead of above the table (`ColumnLedger`). */
  toolsSlot?: HTMLElement | null | undefined;
}

/** A merged row as its own replication kind. */
function replicationKind(row: ReplicationRow): "repositoryReplication" | "snapshotReplication" {
  return row.kind === "RepositoryReplication" ? "repositoryReplication" : "snapshotReplication";
}

export function ReplicationTable({ rows, now = new Date(), toolsSlot }: ReplicationTableProps) {
  // One axis for every row's lag bar, scaled to the stalest copy.
  const lag = lagSeries(rows, now);
  return (
    <ColumnLedger
      id="replications"
      rowLinks
      label="Replications"
      className="replication-table"
      columns={REPLICATION_COLUMNS}
      rows={rows}
      rowKey={(row) => row.id}
      rowProps={(row) => ({ "data-kind": KIND_META[replicationKind(row)].slug })}
      cell={(row, id) => replicationCell(row, id, now, lag.max)}
      sortValue={replicationSortValue}
      toolsSlot={toolsSlot}
    />
  );
}

function replicationSortValue(row: ReplicationRow, id: ReplicationColumn): SortValue {
  switch (id) {
    case "replication":
      return nameValue(row.name, row.namespace);
    case "state":
      return healthRank(healthLamp(replicationHealth(row.phase, row.suspended)).key);
    case "lastReplicated":
      return timeValue(row.lastReplicated);
    case "copies":
    case "schedule":
    case "lastRun":
    case "run":
      return null;
    default:
      return id satisfies never;
  }
}

function replicationCell(
  row: ReplicationRow,
  id: ReplicationColumn,
  now: Date,
  lagMax: number,
): ReactNode {
  switch (id) {
    case "replication":
      return (
        <ObjectCell
          kind={replicationKind(row)}
          name={row.name}
          namespace={row.namespace}
          showKindName
          className="replication-table__object"
        />
      );
    case "state":
      return (
        <HealthBadge
          health={replicationHealth(row.phase, row.suspended)}
          label={replicationStateLabel(row.phase, row.suspended)}
        />
      );
    case "copies":
      return (
        // What is copied is the row's kind, said in its name cell: a
        // RepositoryReplication syncs blobs, a SnapshotReplication snapshots.
        <span className="replication-table__hops">
          <WireRef value={row.source} contextNamespace={row.namespace} />
          <span className="table__arrow" aria-hidden="true">
            →
          </span>
          <span className="visually-hidden">into</span>
          <WireRef value={row.destination} contextNamespace={row.namespace} />
        </span>
      );
    case "schedule":
      // The cron is what says when the next copy is due: neither kind
      // publishes a next-run time, so the table does not spend a line of every
      // row saying so.
      return <span className="mono replication-table__cron">{row.cron}</span>;
    case "lastReplicated":
      return <Lag at={row.lastReplicated} now={now} max={lagMax} />;
    case "lastRun":
      return <LastRun row={row} />;
    case "run":
      return <RunAction row={row} />;
    default:
      return id satisfies never;
  }
}

/**
 * How far behind this copy is: the age in words, and under it a bar on the
 * same axis as every other row's (`charts/lag.ts`), so the stalest copy
 * stands out down the column. "Never" is louder than a dash, and truer, and
 * has no bar — there is no age to draw.
 */
function Lag({ at, now, max }: { at: string | null | undefined; now: Date; max: number }) {
  const time = (
    <RelativeTime at={at} now={now} absent={<span className="table__never">never</span>} />
  );
  if (at === null || at === undefined || at.length === 0) {
    return time;
  }
  const ms = new Date(at).getTime();
  return (
    <div className="lag">
      {time}
      {Number.isNaN(ms) ? null : (
        <span className="lag-bar" aria-hidden="true">
          <span
            className="lag-bar__fill"
            style={{
              width: `${String(Math.round(lagShare(Math.max(0, now.getTime() - ms), max) * 1000) / 10)}%`,
            }}
          />
        </span>
      )}
    </div>
  );
}

function LastRun({ row }: { row: ReplicationRow }) {
  const summary = lastRunSummary(row);
  if (summary === null) {
    // A blob sync's only two counters are both in the never-written set, so
    // there is nothing this cell could truthfully summarise.
    return <NotReported field="repositoryReplicationBytes" />;
  }
  // The counts that are news; every counter is in the title and the drawer.
  return <span title={summary}>{lastRunBrief(row) ?? summary}</span>;
}

/**
 * Run this replication now.
 *
 * The capability is asked for the row's **own** namespace, not the page's
 * scope: on a cluster-wide list the rows span namespaces, and a single
 * cluster-scoped review would disable every button for exactly the user whose
 * RoleBinding grants the write (addenda item 17). One hook per row, so
 * TanStack collapses the repeats into one request per distinct namespace.
 */
function RunAction({ row }: { row: ReplicationRow }) {
  const run = useReplicationRun();
  const reason = useCapabilityReason(
    row.namespace,
    row.kindToken === "replication" ? "patchRepositoryReplications" : "patchSnapshotReplications",
  );
  // Both halves of the refusal, kept apart on purpose: the short word goes in
  // the cell, the sentence goes to assistive technology and to the native
  // title. A ledger clips a floating tooltip, so the reason has to be legible
  // without one — and a word that is always there beats a word behind a hover
  // for someone scanning the list for what they may act on.
  const [word, sentence] = row.suspended
    ? ["suspended", `${row.name} is suspended; resume it before asking for a run.`]
    : run.isPending
      ? ["in flight", "The request is in flight."]
      : reason !== undefined
        ? ["not permitted", reason]
        : [undefined, undefined];
  return (
    <div className="replication-table__run">
      <ActionButton
        disabledReason={sentence}
        reasonShown={false}
        title={sentence}
        onClick={() => {
          run.mutate({ namespace: row.namespace, name: row.name, kind: row.kindToken });
        }}
        aria-label={`Run ${row.name} now`}
      >
        <PlayCircle size={14} strokeWidth={2} aria-hidden="true" />
        Run now
      </ActionButton>
      {word !== undefined ? <span className="table__note">{word}</span> : null}
    </div>
  );
}
