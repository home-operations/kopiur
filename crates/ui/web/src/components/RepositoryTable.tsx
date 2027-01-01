import type { ReactNode } from "react";

import type { RepositorySummary } from "../api/types";
import { EMPTY_CELL, humanBytes, humanCount } from "../util/format";
import { ColumnLedger } from "./ColumnLedger";
import { ObjectCell } from "./ObjectCell";
import { HealthBadge } from "./HealthBadge";
import {
  accessLabel,
  kopiaServer,
  repositoryPhaseLabel,
  storageFact,
  storageVisible,
} from "./repository";
import { NotReported } from "./NotReported";
import { ValueOrAbsence } from "./StatStrip";
import { RelativeTime } from "./RelativeTime";
import { admitsShort, admitsText } from "./admits";
import { KIND_META } from "./kind";
import { type SortValue, nameValue, timeValue } from "./tableColumns";
import { REPOSITORY_COLUMNS, type RepositoryColumn } from "./listColumns";
import { healthLamp, healthRank } from "./health";

/**
 * The fleet as a ledger: one row per `Repository` and `ClusterRepository`,
 * whichever CRD it came from.
 *
 * Two kinds, one table, because "my repositories" is one question — the same
 * reason `GET /api/v1/repositories` returns one array. The kind survives as
 * the glyph and word in the name cell, so the row still says which CRD to
 * `kubectl edit`.
 *
 * Every link is built from `summary.kindPath` (addenda item 16). The display
 * kind and the URL segment differ in case and punctuation, and the field
 * exists precisely so this bundle holds no mapping table for them.
 *
 * Gates are deliberately absent: `RepositorySummary` carries none. A gated
 * repository shows Degraded or Failed here — the backend folds gates into the
 * health it ships — and the gate itself is named on the detail screen.
 */
/** The table's mixed rows, each as its own kind. */
function repoKind(repository: RepositorySummary): "repository" | "clusterRepository" {
  return repository.kind === "ClusterRepository" ? "clusterRepository" : "repository";
}

export interface RepositoryTableProps {
  repositories: readonly RepositorySummary[];
  /** The table's accessible name, when the caption should say the filter. */
  caption?: string | undefined;
  /** The one clock every time cell in this render reads. */
  now?: Date | undefined;
  /** Where the Columns menu is drawn instead of above the table (`ColumnLedger`). */
  toolsSlot?: HTMLElement | null | undefined;
}

export function RepositoryTable({
  repositories,
  caption = "Repositories",
  now = new Date(),
  toolsSlot,
}: RepositoryTableProps) {
  return (
    <ColumnLedger
      id="repositories"
      rowLinks
      label={caption}
      className="repo-table"
      columns={REPOSITORY_COLUMNS}
      rows={repositories}
      rowKey={(r) => `${r.kindPath}/${r.namespace ?? ""}/${r.name}`}
      rowProps={(r) => ({ "data-kind": KIND_META[repoKind(r)].slug })}
      cell={(repository, id) => repositoryCell(repository, id, now)}
      sortValue={repositorySortValue}
      toolsSlot={toolsSlot}
    />
  );
}

function repositorySortValue(repository: RepositorySummary, id: RepositoryColumn): SortValue {
  switch (id) {
    case "repository":
      return nameValue(repository.name, repository.namespace);
    case "health":
      return healthRank(healthLamp(repository.health).key);
    case "phase":
      return repository.phase === null || repository.phase === undefined
        ? null
        : repositoryPhaseLabel(repository.phase);
    case "backend":
      return repository.backend ?? null;
    case "snapshots":
      return repository.snapshotCount ?? null;
    case "size":
      return storageVisible(repository.access) ? (repository.totalSizeBytes ?? null) : null;
    case "indexBlobs":
      return storageVisible(repository.access) ? (repository.indexBlobCount ?? null) : null;
    case "lastObserved":
      return timeValue(repository.lastObservedAt);
    case "access":
    case "admits":
      return null;
    default:
      return id satisfies never;
  }
}

function repositoryCell(repository: RepositorySummary, id: RepositoryColumn, now: Date): ReactNode {
  switch (id) {
    case "repository":
      return (
        <ObjectCell
          kind={repoKind(repository)}
          name={repository.name}
          namespace={repository.namespace}
          showKindName
          className="repo-table__object"
        />
      );
    case "admits":
      // Only a ClusterRepository publishes who it admits; a Repository is
      // written from its own namespace, so the question does not apply.
      return repository.admits !== null && repository.admits !== undefined ? (
        <span title={admitsText(repository.admits)}>{admitsShort(repository.admits)}</span>
      ) : (
        EMPTY_CELL
      );
    case "health": {
      // A phase this console cannot read lamps as Unknown, and the Phase
      // column that would say what the operator called it is off by default:
      // the operator's own word rides beside the lamp, so "unknown" is never
      // all the row says.
      const unread =
        typeof repository.phase === "object" && repository.phase !== null
          ? repository.phase.unknown.raw
          : undefined;
      return (
        <>
          <HealthBadge health={repository.health} />
          {unread !== undefined ? (
            <>
              {" "}
              <span className="table__note">{unread}</span>
            </>
          ) : null}
        </>
      );
    }
    case "phase":
      return repositoryPhaseLabel(repository.phase);
    case "access": {
      // The kopia server's address is too long for this column: it is in the drawer.
      const server = kopiaServer(repository.access)?.url ?? undefined;
      const webUi = repository.serverEndpoint;
      return (
        <div className="repo-table__access">
          <span>{repository.mode}</span>
          {/* Direct to the backend is how nearly every repository is reached:
              only another way is worth a word on the row. */}
          {repository.access !== "direct" ? (
            <span
              className="table__note"
              title={server !== undefined ? `Through the kopia server at ${server}` : undefined}
            >
              {accessLabel(repository.access)}
            </span>
          ) : null}
          {webUi !== null && webUi !== undefined && webUi.length > 0 ? (
            <span className="table__note mono">{webUi}</span>
          ) : null}
        </div>
      );
    }
    case "backend":
      return repository.backend ?? EMPTY_CELL;
    case "snapshots":
      return humanCount(repository.snapshotCount);
    case "size":
      return (
        <ValueOrAbsence
          value={storageFact(repository.access, humanBytes(repository.totalSizeBytes))}
        />
      );
    case "indexBlobs":
      return (
        <ValueOrAbsence
          value={storageFact(repository.access, humanCount(repository.indexBlobCount))}
        />
      );
    case "lastObserved":
      // No controller writes this today (see `unwired.tsx`), so in practice
      // it is always the "not reported" cell. It is still read first: the day
      // a controller starts writing it the wiring ratchet fails on the stale
      // entry and this column shows the value with no change here.
      return <LastObserved at={repository.lastObservedAt} now={now} />;
    default:
      return id satisfies never;
  }
}

/**
 * When the storage statistics were last observed — shared by this table and
 * the detail screen so the two cannot word the same absence differently.
 * Reads the caller's `now`, never its own clock, so it agrees with every
 * sibling cell in the same render.
 */
export function LastObserved({ at, now }: { at?: string | null | undefined; now: Date }) {
  return <RelativeTime at={at} now={now} absent={<NotReported field="repositoryLastObserved" />} />;
}
