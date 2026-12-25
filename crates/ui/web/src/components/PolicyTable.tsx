import type { ReactNode } from "react";

import type { PolicyRow } from "../api/types";
import { humanCount } from "../util/format";
import { ColumnLedger } from "./ColumnLedger";
import { ObjectCell } from "./ObjectCell";
import { LampBadge } from "./HealthBadge";
import { NOT_VISIBLE_LAMP, healthLamp, healthRank } from "./health";
import { WireRef } from "./ObjectRef";
import { policyState, policyStateLamp, policyStateNote } from "./policy";
import { RelativeTime } from "./RelativeTime";
import { LastRunCell } from "./LastRun";
import { lastRun, lastRunSortKey } from "./runOutcome";
import { type SortValue, nameValue, timeValue } from "./tableColumns";
import { POLICY_COLUMNS, type PolicyColumn } from "./listColumns";

/**
 * Every `SnapshotPolicy` in scope: what it writes into, whether it is
 * running, and when it last worked.
 *
 * State is the one pill every screen gives a policy (`policyState` in
 * `policy.ts`): the server's `health`, worded by the fact behind it — the
 * repository that does not exist, the run that failed, "Never succeeded" —
 * so this table can never show as fine a policy the overview calls failed.
 * The pill is where a problem is said; the cells beside it are facts, and an
 * absence there is worded quietly ("never") rather than lit a second time.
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
      return healthRank(policyStateLamp(policyState(policy)).key);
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
      return <State policy={policy} />;
    case "lastRun":
      // A failed run is already the State pill ("Run failed"): the message
      // stays here, the verdict is not lit twice in one row.
      return <LastRunCell row={policy} failureShown={policyState(policy).kind === "runFailed"} />;
    case "lastSnapshot":
      return <Instant at={policy.lastSuccessfulSnapshot} now={now} never="never" />;
    case "lastVerified":
      return <Instant at={policy.lastVerified} now={now} never="never verified" />;
    case "snapshots":
      return humanCount(policy.activeSnapshotCount);
    default:
      return id satisfies never;
  }
}

/**
 * The state pill, and under it the reason where the row does not already say
 * it: a held policy. A missing repository is named in "Writes into", and a
 * failed run's message is the "Last run" cell, so neither is repeated here.
 */
function State({ policy }: { policy: PolicyRow }) {
  const state = policyState(policy);
  const note = state.kind === "blocked" ? policyStateNote(state) : null;
  // Running and fine is a word, not a lamp: the "Last run" pill beside it is
  // the row's one check mark, and a second would be two lamps for one fact.
  if (state.kind === "active") {
    return <span className="policy-table__active">{policyStateLamp(state).word}</span>;
  }
  return (
    <div className="run-outcome">
      <LampBadge lamp={policyStateLamp(state)} />
      {note !== null ? <span className="table__note">{note}</span> : null}
    </div>
  );
}

/**
 * The repositories a policy writes into, and whether that is a fan-out. One
 * that does not exist says so beside its name; one the caller may not see is
 * named without a link — there is nothing they could open — and says that.
 */
function Repositories({ policy }: { policy: PolicyRow }) {
  if (policy.repositories.length === 0) {
    return <span className="table__never">names no repository</span>;
  }
  return (
    <div className="policy-table__repos">
      <ul className="ref-list" aria-label={`Repositories for ${policy.name}`}>
        {policy.repositories.map((repository) => (
          <li key={repository}>
            {policy.notVisibleRepositories.includes(repository) ? (
              <span className="policy-table__repo">
                <code className="ref__name">{repository}</code>
                <LampBadge lamp={NOT_VISIBLE_LAMP} />
              </span>
            ) : (
              // The mark sits under the name, not beside it: in a narrow
              // column a pill beside a long name squeezed it to a letter a line.
              <span className="policy-table__repo">
                <WireRef value={repository} contextNamespace={policy.namespace} />
                {policy.missingRepositories.includes(repository) ? (
                  <LampBadge lamp={{ ...healthLamp("failed"), word: "does not exist" }} />
                ) : null}
              </span>
            )}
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
 * An instant with a direction, or the word for a thing that has never
 * happened. A dash here would read as "not applicable"; for "has this backup
 * ever worked" it never is.
 *
 * The word is quiet. A policy that has never succeeded already wears the
 * "Never succeeded" pill in its State cell, and lighting the same fact again
 * two columns along made every new policy two alarms. "never verified" is
 * quiet for a different reason: `PolicyRow` carries `lastVerified` and nothing
 * that says verification was ever asked for, so the console cannot tell an
 * unverified policy from one that is not meant to be — and a red cell on
 * every row of the table trained the eye to skip it. The Verification tab is
 * loud where the wire can prove it (`VerificationTab`).
 */
function Instant({ at, now, never }: { at: string | null | undefined; now: Date; never: string }) {
  return <RelativeTime at={at} now={now} absent={<span className="absent">{never}</span>} />;
}

/**
 * The same cell, for the detail screen — so the list and the detail cannot
 * word the same absence differently.
 */
export function LastSuccess({
  at,
  now = new Date(),
  never = "never",
}: {
  at: string | null | undefined;
  now?: Date;
  never?: string;
}) {
  return <Instant at={at} now={now} never={never} />;
}
