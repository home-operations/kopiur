import { ShieldOff } from "lucide-react";

import type {
  DoctorCheckView,
  DoctorObjectView,
  DoctorOtherObjectView,
  DoctorScopeView,
} from "../api/types";
import { unknownVariant } from "../util/assertNever";
import { Finding } from "./Finding";
import { HealthBadge } from "./HealthBadge";
import { doctorOrder, doctorOutcomeLamp, otherObjects } from "./doctor";
import { rollsUpObjects } from "./doctorRollup";
import { Message } from "./Message";
import { ObjectRef } from "./ObjectRef";
import { RelativeTime } from "./RelativeTime";
import { splitFix } from "./splitFix";

/**
 * The doctor report, problems first: every check that did not pass, with what
 * it found, and under them the checks that passed as a compact list.
 *
 * A problem is a row — its outcome, the check's title, its id and what it
 * read — with the finding under the title at a reading measure. It is not a
 * table: a finding is prose with a fix and a list of objects, and a column of
 * it left every other column a tall strip of white space (and on a phone, an
 * empty page). The passing checks need no finding, so each is one line.
 *
 * Only a failure carries what / why / fix; a warning is one sentence and is
 * rendered as one. A request the cluster refused the signed-in user arrives
 * as data (`denied`), each entry with the server's own sentence and fix, and
 * is shown on its own plate — nothing here reads a check's words to find out
 * whether it was a permission problem (#798).
 *
 * The order is failures, then warnings, then what could not run
 * (`doctorOrder`). A check about particular objects lists every one: where
 * its own sentence only repeats them, the objects say it once
 * (`rollsUpObjects`); where the sentence is capped ("… (+3 more)") or says
 * something of its own, both are drawn.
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
  const ordered = doctorOrder(checks);
  const problems = ordered.filter((check) => check.outcome !== "Pass");
  const passing = ordered.filter((check) => check.outcome === "Pass");
  return (
    <div className="doctor-checks">
      {problems.length > 0 ? (
        <section className="page__section" aria-label="Checks that need attention">
          <div className="page__section-head">
            <h2>
              <span>Needs attention</span>
              <span className="page__section-count" aria-hidden="true">
                {problems.length}
              </span>
            </h2>
          </div>
          <ul className="doctor-checks__list">
            {problems.map((check) => (
              <ProblemCheck key={check.check} check={check} namespace={namespace} now={now} />
            ))}
          </ul>
        </section>
      ) : null}
      {passing.length > 0 ? (
        <section className="page__section" aria-label="Passing checks">
          <div className="page__section-head">
            <h2>
              <span>Passing</span>
              <span className="page__section-count" aria-hidden="true">
                {passing.length}
              </span>
            </h2>
          </div>
          <ul className="doctor-checks__list doctor-checks__list--passing">
            {passing.map((check) => (
              <PassingCheck key={check.check} check={check} namespace={namespace} />
            ))}
          </ul>
        </section>
      ) : null}
    </div>
  );
}

/**
 * What names a check: its title, then its id — the token `?checks=` and the
 * CLI's `-o json` use — and how much of the cluster it read.
 */
function CheckName({
  check,
  namespace,
}: {
  check: DoctorCheckView;
  namespace: string | undefined;
}) {
  return (
    <>
      <p className="doctor-checks__check">
        <span className="doctor-checks__title">{check.title}</span>
      </p>
      <p className="doctor-checks__meta">
        <span className="mono doctor-checks__id">{check.check}</span>
        <span className="doctor-checks__scope">{scopeCell(check.scope, namespace)}</span>
      </p>
    </>
  );
}

/**
 * A check that needs someone: its outcome, what it is, and under them what it
 * found, at a reading measure.
 */
function ProblemCheck({
  check,
  namespace,
  now,
}: {
  check: DoctorCheckView;
  namespace: string | undefined;
  now: Date;
}) {
  const lamp = doctorOutcomeLamp(check.outcome);
  return (
    <li
      className="doctor-check"
      data-check={check.check}
      data-not-permitted={check.outcome === "NotPermitted" ? "true" : undefined}
    >
      <span className="doctor-check__outcome">
        <HealthBadge health={lamp.key} label={lamp.word} />
      </span>
      <CheckName check={check} namespace={namespace} />
      <FindingCell check={check} namespace={namespace} now={now} />
    </li>
  );
}

/**
 * A check that passed: one line. It carries no finding, whatever text rode
 * along; a note (a read that was refused, and how the check got its answer
 * anyway) is the one thing it may add.
 */
function PassingCheck({
  check,
  namespace,
}: {
  check: DoctorCheckView;
  namespace: string | undefined;
}) {
  const lamp = doctorOutcomeLamp(check.outcome);
  const note = check.note ?? "";
  return (
    <li className="doctor-check doctor-check--pass" data-check={check.check}>
      <span className="doctor-check__outcome">
        <HealthBadge health={lamp.key} label={lamp.word} />
      </span>
      <CheckName check={check} namespace={namespace} />
      {note.length > 0 ? (
        <p className="doctor-checks__finding doctor-checks__denied">
          {check.denied.length > 0 ? (
            <ShieldOff size={14} strokeWidth={2} aria-hidden="true" />
          ) : null}
          <span>{note}</span>
        </p>
      ) : null}
    </li>
  );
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
  // Everything the check found, in one list: the objects the console can
  // open, then those of a kind this build does not know, which it can only
  // name. A finding left out of this list would be said nowhere once the
  // check's sentence is hidden.
  const objects: readonly Found[] = passed
    ? []
    : [
        ...check.objects.map((object): Found => ({ known: true, object })),
        ...otherObjects(check).map((object): Found => ({ known: false, object })),
      ];
  const note = check.note ?? "";
  if (what.length === 0 && denied.length === 0 && note.length === 0 && objects.length === 0) {
    return null;
  }
  const rolledUp = rollsUpObjects(
    what,
    objects.map((found) => found.object),
  );
  // The check's own fix points back at its objects' ("run the command in the
  // message above"): it is drawn only for an object that has none of its own.
  const everyObjectHasFix = objects.every((object) => (foundFix(object) ?? "").length > 0);
  const why = check.why ?? "";
  return (
    <div className="doctor-checks__finding">
      {what.length > 0 && !rolledUp ? (
        <Finding what={what} why={check.why} fix={check.fix} />
      ) : null}
      {objects.length > 0 ? (
        <ul className="doctor-checks__objects" aria-label={`Objects ${check.check} found`}>
          {objects.map((found, index) => (
            <FoundObject
              // One object can be found twice (two warnings on it), so its
              // name alone is not a key; the list is the server's, in order.
              key={`${String(index)}/${found.object.kind}/${found.object.namespace ?? ""}/${found.object.name}`}
              found={found}
              namespace={namespace}
              now={now}
            />
          ))}
        </ul>
      ) : null}
      {rolledUp && why.length > 0 ? (
        <p className="doctor-checks__why">
          <Message text={why} />
        </p>
      ) : null}
      {rolledUp && !everyObjectHasFix && (check.fix ?? "").length > 0 ? (
        <p className="fix-plate">
          <span className="fix-plate__label">Fix</span>
          <span>
            <Message text={check.fix ?? ""} />
          </span>
        </p>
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
 * A finding on an object: one whose kind the server knows (it can be opened,
 * and may carry a fix of its own), or one of a kind it has never heard of.
 */
type Found =
  | { known: true; object: DoctorObjectView }
  | { known: false; object: DoctorOtherObjectView };

/** The fix a finding carries: its message's own "Fix:", else the check's for that object. */
function foundFix(found: Found): string | undefined {
  return (
    splitFix(found.object.message).fix ??
    (found.known ? (found.object.fix ?? undefined) : undefined)
  );
}

/**
 * One object a check found something wrong with: a link that opens it, when
 * it went wrong, what is wrong in the check's words and the fix when there is
 * one. An object that is reported but is not why the check is red (a
 * deliberate configuration, a failure older than the window) says so.
 */
function FoundObject({
  found,
  namespace,
  now,
}: {
  found: Found;
  namespace: string | undefined;
  now: Date;
}) {
  const { object } = found;
  const problem = splitFix(object.message);
  const fix = foundFix(found);
  return (
    <li className="doctor-checks__object" data-failing={object.failing ? "true" : "false"}>
      <span className="doctor-checks__object-id">
        {found.known ? (
          <ObjectRef
            kind={found.object.kind}
            name={object.name}
            namespace={object.namespace ?? undefined}
            contextNamespace={namespace}
            showKind
          />
        ) : (
          // A kind a newer operator has and this console does not: named as
          // the cluster names it, and not a link — there is no drawer for it.
          <span className="doctor-checks__unknown">
            <span className="kind-name">{object.kind}</span>{" "}
            <code className="ref__name">
              {object.namespace !== null && object.namespace !== undefined
                ? `${object.namespace}/${object.name}`
                : object.name}
            </code>
          </span>
        )}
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
