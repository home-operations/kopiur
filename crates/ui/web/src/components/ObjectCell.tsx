import type { ReactNode } from "react";

import type { ObjectKind } from "../api/types";
import { InspectLink } from "./InspectLink";
import { KindGlyph, KindName } from "./KindMark";

/**
 * A ledger's identity cell: the object's name as the row's link with its
 * namespace beside it, and after them whatever the table adds (a snapshot's
 * pin, who authored a maintenance) — one run of text, so a row is one line
 * while it fits and the notes move whole to the next line when it does not.
 *
 * One home for it, so every table names objects the same way: the name is
 * monospace (it is copied into `kubectl`) and **wraps** at `/` and `-`, never
 * ellipsised — a truncated name cannot be matched against the cluster's
 * output, which is what the reader does next. The namespace is shown only
 * when there is one, so a cluster-scoped object never shows an empty slot.
 *
 * A table of one kind says the kind once, in its column header, so its rows
 * carry no mark. A table of mixed kinds (`showKindName`) leads each row with
 * the kind's glyph and puts its word after the name and namespace.
 *
 * The link is the row's `row-link`, which the table's row click follows
 * (`rowLink.ts`); a table using this cell still opts in with `rowLinks`.
 */
export interface ObjectCellProps {
  kind: ObjectKind;
  name: string;
  namespace?: string | null | undefined;
  /** Mark the row's kind — glyph and word — for a table of mixed kinds. */
  showKindName?: boolean | undefined;
  /** An extra class on the name block, for the table's own column floor. */
  className?: string | undefined;
  /** Further notes under the name. */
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
  const notes = children !== undefined && children !== null && children !== false;
  return (
    <div className="table__object">
      {showKindName ? <KindGlyph kind={kind} /> : null}
      <div className={className === undefined ? "table__identity" : `table__identity ${className}`}>
        <InspectLink className="row-link mono" target={{ kind, namespace: scope, name }}>
          {name}
        </InspectLink>
        {scope !== undefined ? (
          <>
            {" "}
            <span className="table__namespace mono">{scope}</span>
          </>
        ) : null}
        {showKindName || notes ? (
          <>
            {" "}
            <span className="table__meta">
              {showKindName ? <KindName kind={kind} /> : null}
              {children}
            </span>
          </>
        ) : null}
      </div>
    </div>
  );
}
