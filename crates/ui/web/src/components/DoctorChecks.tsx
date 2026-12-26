import { ShieldOff } from "lucide-react";
import type { ReactNode } from "react";

import type { DoctorCheckView, DoctorObjectView, DoctorScopeView } from "../api/types";
import { unknownVariant } from "../util/assertNever";
import { EMPTY_CELL } from "../util/format";
import { ColumnLedger } from "./ColumnLedger";
import { Finding } from "./Finding";
import { HealthBadge } from "./HealthBadge";
import { doctorOrder, doctorOutcomeLamp } from "./doctor";
import { Message } from "./Message";
import { ObjectRef } from "./ObjectRef";
import { RelativeTime } from "./RelativeTime";
import { splitFix } from "./splitFix";
import type { SortValue } from "./tableColumns";
import { DOCTOR_COLUMNS, type DoctorColumn } from "./listColumns";
import { healthRank } from "./health";

/**
 * The doctor report as a ledger: one row per check, the outcome as a lamp,
 * what the namespace scope does to that check, and the finding.
 *
 * Only a failure carries what / why / fix; a warning is one sentence and is
 * rendered as one. A request the cluster refused the signed-in user arrives
 * as data (`denied`), each entry with the server's own sentence and fix, and
 * is shown on its own plate — nothing here reads a check's words to find out
 * whether it was a permission problem (#798).
 *
 * Unsorted, the rows are failures, then warnings, then what could not run,
 * then the passes (`doctorOrder`). A check about particular objects lists
 * every one under its sentence: the sentence is capped ("… (+3 more)"), and
 * the objects are how the reader gets from "3 stuck" to the three.
 */
export interface DoctorChecksProps {
  checks: readonly DoctorCheckView[];
  /** The `?namespace=` the report was scoped to; undefined is the whole installation. */
  namespace: string | undefined;
  /** The clock an object's "went wrong" age is measured against. */
  now?: Date | undefined;
}

/**
 * How much of the cluster a check read, in the operator's words.
 *
 * The value is the server's (`DoctorCheckView.scope`), exhaustive over the
 * generated `DoctorScopeView`. It replaced a two-way table kept here beside
 * a prose contract, and that table had already gone wrong: `list_repos` lists
 * `Repository` inside `?namespace=` but `ClusterRepository` cluster-wide, so
 * the repository checks were filed as namespace-scoped and the row said
 * "scoped to media" over answers that covered every other namespace too.
 * `mixed` is the server saying that out loud.
 *
 * `DoctorScopeView` is unit-only with NO fallback variant (ui-model doc), so
 * the `default` arm is unreachable at compile time and still renders the raw
 * word at run time — a newer server's scope must read as unread, not as a
 * guess in either direction.
 */
function scopeCell(scope: DoctorScopeView, namespace: string | undefined) {
  switch (scope) {
    case "namespace":
      return namespace !== undefined ? (
        <>
          scoped to <span className="mono">{namespace}</span>
        </>
      ) : (
        "every namespace"
      );
    case "mixed":
      return namespace !== undefined ? (
        <>
          scoped to <span className="mono">{namespace}</span>{" "}
          <span className="doctor-checks__note">(plus cluster-scoped objects)</span>
        </>
      ) : (
        <>
          every namespace <span className="doctor-checks__note">(and cluster-scoped objects)</span>
        </>
      );
    case "installation":
      return namespace !== undefined ? (
        <>
          installation-wide <span className="doctor-checks__note">(namespace does not apply)</span>
        </>
      ) : (
        "installation-wide"
      );
    default:
      return (
        <span className="doctor-checks__note">
          scope not known to this bundle:{" "}
          <span className="mono">{unknownVariant(scope, "DoctorScopeView")}</span>
        </span>
      );
  }
}

export function DoctorChecks({ checks, namespace, now = new Date() }: DoctorChecksProps) {
  return (
    <ColumnLedger
      id="doctor"
      label="Doctor checks"
      className="doctor-checks"
      columns={DOCTOR_COLUMNS}
      rows={doctorOrder(checks)}
      rowKey={(check) => check.check}
      rowProps={(check) => ({
        "data-not-permitted": check.outcome === "NotPermitted" ? "true" : undefined,
      })}
      cell={(check, id) => doctorCell(check, id, namespace, now)}
      sortValue={doctorSortValue}
    />
  );
}

function doctorSortValue(check: DoctorCheckView, id: DoctorColumn): SortValue {
  switch (id) {
    case "outcome":
      return healthRank(doctorOutcomeLamp(check.outcome).key);
    case "check":
      return check.title;
    case "scope":
      // Grouped by what the check covers: the cluster, a namespace, or both.
      return check.scope;
    case "finding":
      return null;
    default:
      return id satisfies never;
  }
}

function doctorCell(
  check: DoctorCheckView,
  id: DoctorColumn,
  namespace: string | undefined,
  now: Date,
): ReactNode {
  switch (id) {
    case "outcome": {
      const lamp = doctorOutcomeLamp(check.outcome);
      return <HealthBadge health={lamp.key} label={lamp.word} />;
    }
    case "check":
      // One line, id first, the way the check reads in `?checks=` and the
      // CLI's `-o json`: `recent-failures: no recent failed snapshots/restores`.
      // Stacked on two lines the id read as a second, unexplained finding
      // (#695).
      return (
        <p className="doctor-checks__check">
          <span className="mono doctor-checks__id">{check.check}</span>
          <span className="doctor-checks__sep" aria-hidden="true">
            :{" "}
          </span>
          <span className="doctor-checks__title">{check.title}</span>
        </p>
      );
    case "scope":
      return scopeCell(check.scope, namespace);
    case "finding":
      return <FindingCell check={check} namespace={namespace} now={now} />;
    default:
      return id satisfies never;
  }
}

/**
 * What a check has to say: its finding, the requests it was refused, and its
 * note.
 *
 * A pass never renders a finding, whatever text rode along — an ok check
 * must not read as a problem. A pass that carries a denial says so in its
 * `note` (the server's sentence: the read was refused, and how the check got
 * its answer anyway), so the denial marks that note rather than adding a
 * "Fix" to a row with nothing to fix.
 */
function FindingCell({
  check,
  namespace,
  now,
}: {
  check: DoctorCheckView;
  namespace: string | undefined;
  now: Date;
}) {
  const passed = check.outcome === "Pass";
  const what = passed ? "" : (check.what ?? "");
  const denied = passed ? [] : check.denied;
  const objects = passed ? [] : check.objects;
  const note = check.note ?? "";
  if (what.length === 0 && denied.length === 0 && note.length === 0 && objects.length === 0) {
    return <div className="doctor-checks__finding">{EMPTY_CELL}</div>;
  }
  return (
    <div className="doctor-checks__finding">
      {what.length > 0 ? <Finding what={what} why={check.why} fix={check.fix} /> : null}
      {objects.length > 0 ? (
        <ul className="doctor-checks__objects" aria-label={`Objects ${check.check} found`}>
          {objects.map((object) => (
            <FoundObject
              key={`${object.kind}/${object.namespace ?? ""}/${object.name}`}
              object={object}
              namespace={namespace}
              now={now}
            />
          ))}
        </ul>
      ) : null}
      {denied.map((denial) => (
        <div
          className="doctor-checks__denied"
          key={`${denial.verb} ${denial.resource} ${denial.namespace ?? ""}`}
        >
          <ShieldOff size={14} strokeWidth={2} aria-hidden="true" />
          <Finding what={denial.sentence} fix={denial.fix} />
        </div>
      ))}
      {note.length > 0 ? (
        <p className="doctor-checks__denied">
          {check.denied.length > 0 ? (
            <ShieldOff size={14} strokeWidth={2} aria-hidden="true" />
          ) : null}
          <span>{note}</span>
        </p>
      ) : null}
    </div>
  );
}

/**
 * One object a check found something wrong with: a link that opens it, when
 * it went wrong, what is wrong in the check's words and the fix when there is
 * one. An object that is reported but is not why the check is red (a
 * deliberate configuration, a failure older than the window) says so.
 */
function FoundObject({
  object,
  namespace,
  now,
}: {
  object: DoctorObjectView;
  namespace: string | undefined;
  now: Date;
}) {
  const problem = splitFix(object.message);
  const fix = problem.fix ?? object.fix ?? undefined;
  return (
    <li className="doctor-checks__object" data-failing={object.failing ? "true" : "false"}>
      <span className="doctor-checks__object-id">
        <ObjectRef
          kind={object.kind}
          name={object.name}
          namespace={object.namespace ?? undefined}
          contextNamespace={namespace}
          showKind
        />
        {object.at !== undefined && object.at !== null ? (
          <RelativeTime className="doctor-checks__note" at={object.at} now={now} absent={null} />
        ) : null}
        {object.failing ? null : (
          <span className="doctor-checks__note">not counted as failing</span>
        )}
      </span>
      <p className="doctor-checks__object-what">
        <Message text={problem.what} />
      </p>
      {fix !== undefined && fix.length > 0 ? (
        <p className="fix-plate">
          <span className="fix-plate__label">Fix</span>
          <span>
            <Message text={fix} />
          </span>
        </p>
      ) : null}
    </li>
  );
}
