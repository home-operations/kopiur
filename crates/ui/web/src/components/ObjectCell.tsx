import type { ReactNode } from "react";

import type { ObjectKind } from "../api/types";
import { InspectLink } from "./InspectLink";
import { KindChip, KindName } from "./KindMark";

/**
 * A ledger's identity cell: the kind's chip, then the object's name as the
 * row's link, its namespace under it, and whatever the table adds (a
 * repository's admits line, a snapshot's pin, who authored a maintenance).
 *
 * One home for it, so every table names objects the same way: the name is
 * monospace (it is copied into `kubectl`) and **wraps** at `/` and `-`, never
 * ellipsised — a truncated name cannot be matched against the cluster's
 * output, which is what the reader does next. The namespace is shown only
 * when there is one, so a cluster-scoped object never shows an empty line.
 *
 * The link is the row's `row-link`, which the table's row click follows
 * (`rowLink.ts`); a table using this cell still opts in with `rowLinks`.
 */
export interface ObjectCellProps {
  kind: ObjectKind;
  name: string;
  namespace?: string | null | undefined;
  /** Show the kind's name above the object's — for a table of mixed kinds. */
  showKindName?: boolean | undefined;
  /** An extra class on the name block, for the table's own column floor. */
  className?: string | undefined;
  /** Further lines under the namespace. */
  children?: ReactNode;
}

export function ObjectCell({
  kind,
  name,
  namespace,
  showKindName = false,
  className,
  children,
}: ObjectCellProps) {
  const scope =
    namespace !== null && namespace !== undefined && namespace.length > 0 ? namespace : undefined;
  return (
    <div className="table__object">
      <KindChip kind={kind} size="sm" />
      <div className={className === undefined ? "table__identity" : `table__identity ${className}`}>
        {showKindName ? <KindName kind={kind} /> : null}
        <InspectLink className="row-link mono" target={{ kind, namespace: scope, name }}>
          {name}
        </InspectLink>
        {scope !== undefined ? <span className="table__namespace mono">{scope}</span> : null}
        {children}
      </div>
    </div>
  );
}
