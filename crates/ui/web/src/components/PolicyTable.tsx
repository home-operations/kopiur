import type { ReactNode } from "react";

import type { PolicyRow } from "../api/types";
import { humanCount } from "../util/format";
import { ColumnLedger } from "./ColumnLedger";
import { ObjectCell } from "./ObjectCell";
import { LampBadge } from "./HealthBadge";
import { healthLamp, healthRank, loudLamp } from "./health";
import { WireRef } from "./ObjectRef";
import { RelativeTime } from "./RelativeTime";
import { LastRunCell } from "./LastRun";
import { lastRun, lastRunSortKey } from "./runOutcome";
import { type SortValue, nameValue, timeValue } from "./tableColumns";
import { POLICY_COLUMNS, type PolicyColumn } from "./listColumns";

/**
 * Every `SnapshotPolicy` in scope: what it writes into, whether it is
 * running, and when it last worked.
 *
 * There is no health column, because a policy has none — see `policy.ts`.
 * What the ledger reports instead is the pair of facts an operator actually
 * asks a recipe about: is it suspended, and when did it last succeed. A
 * policy that has never produced a snapshot says so in words rather than
 * leaving the cell blank, because "never" is the single most important thing
 * a backup recipe can tell you about itself.
 *
 * Last run is the operator's own verdict on the newest completed run (the
 * `LastRunSucceeded` condition), with its failure message — a different fact
 * from "last snapshot", which only ever names the last one that worked.
 */
export interface PolicyTableProps {
  policies: readonly PolicyRow[];
  /** The clock ages are measured against. */
  now?: Date | undefined;
}

export function PolicyTable({ policies, now = new Date() }: PolicyTableProps) {
  return (
    <ColumnLedger
      id="policies"
      rowLinks
      label="Policies"
      className="policy-table"
      columns={POLICY_COLUMNS}
      rows={policies}
      rowKey={(p) => `${p.namespace}/${p.name}`}
      rowProps={() => ({ "data-kind": "snapshot-policy" })}
      cell={(policy, id) => policyCell(policy, id, now)}
      sortValue={policySortValue}
    />
  );
}

function policySortValue(policy: PolicyRow, id: PolicyColumn): SortValue {
  switch (id) {
    case "policy":
      return nameValue(policy.name, policy.namespace);
    case "state":
      return healthRank(policy.suspended ? "suspended" : "healthy");
    case "lastRun":
      return healthRank(lastRunSortKey(lastRun(policy)));
    case "lastSnapshot":
      return timeValue(policy.lastSuccessfulSnapshot);
    case "lastVerified":
      return timeValue(policy.lastVerified);
    case "snapshots":
      return policy.activeSnapshotCount ?? null;
    case "writesInto":
      return null;
    default:
      return id satisfies never;
  }
}

function policyCell(policy: PolicyRow, id: PolicyColumn, now: Date): ReactNode {
  switch (id) {
    case "policy":
      return (
        <ObjectCell
          kind="snapshotPolicy"
          name={policy.name}
          namespace={policy.namespace}
          className="policy-table__object"
        />
      );
    case "writesInto":
      return <Repositories policy={policy} />;
    case "state":
      return policy.suspended ? (
        <LampBadge lamp={healthLamp("suspended")} />
      ) : (
        <span className="policy-table__active">Active</span>
      );
    case "lastRun":
      return <LastRunCell row={policy} />;
    case "lastSnapshot":
      return <Instant at={policy.lastSuccessfulSnapshot} now={now} never="never succeeded" />;
    case "lastVerified":
      return <Instant at={policy.lastVerified} now={now} never="never verified" />;
    case "snapshots":
      return humanCount(policy.activeSnapshotCount);
    default:
      return id satisfies never;
  }
}

/** The repositories a policy writes into, and whether that is a fan-out. */
function Repositories({ policy }: { policy: PolicyRow }) {
  if (policy.repositories.length === 0) {
    return <span className="table__never">names no repository</span>;
  }
  return (
    <div className="policy-table__repos">
      <ul className="ref-list" aria-label={`Repositories for ${policy.name}`}>
        {policy.repositories.map((repository) => (
          <li key={repository}>
            <WireRef value={repository} contextNamespace={policy.namespace} />
          </li>
        ))}
      </ul>
      {policy.multiRepo ? (
        <span className="table__note">fans out — one Snapshot per repository, per run</span>
      ) : null}
    </div>
  );
}

/**
 * An instant with a direction, or the loud word for a thing that has never
 * happened. A dash here would read as "not applicable"; for "has this backup
 * ever worked" it never is.
 *
 * The absence is a lamp, not coloured prose. This column is the only alarm a
 * policy row has — there is no health column, because a policy has no health
 * — so drawing it in the failed ink alone left a colour-blind reader with
 * "never verified" set exactly like "3 days ago". `loudLamp` keeps the
 * wording and adds the icon; nothing here claims a `Health`.
 */
function Instant({ at, now, never }: { at: string | null | undefined; now: Date; never: string }) {
  return <RelativeTime at={at} now={now} absent={<LampBadge lamp={loudLamp(never)} />} />;
}

/**
 * The same cell, for the detail screen — so the list and the detail cannot
 * word the same absence differently.
 */
export function LastSuccess({
  at,
  now = new Date(),
  never = "never succeeded",
}: {
  at: string | null | undefined;
  now?: Date;
  never?: string;
}) {
  return <Instant at={at} now={now} never={never} />;
}
