import type { DoctorObjectView } from "../api/types";

/**
 * Whether a check's sentence is only its objects' sentences run together.
 *
 * The CLI prints one line per check, so a check about objects folds each
 * object's message into its `what` ("1 blocked or stuck: snapshot
 * billing/ledger-manual: <the object's message>"). The console lists the
 * objects themselves, each with that same message — so the check's sentence
 * said everything twice, and with one object it was the whole finding, twice.
 * When every listed object's message is in the sentence verbatim, the objects
 * say it once and the sentence is not drawn.
 *
 * # This compares two of the server's sentences; it does not read either
 *
 * `doctor.test.ts` forbids a substring test in the doctor components, because
 * one was once used to *classify* a check ("does `what` say RBAC?") — a job
 * the server now does with typed data. Nothing here decides what a check
 * means: the outcome, the denials and the objects are all the server's. The
 * one question asked is whether text A contains text B, to avoid drawing B
 * twice. It lives in its own file so that ratchet keeps guarding the
 * components, and so this is the only place such a comparison can be.
 *
 * A sentence that is capped ("… (+3 more)") or says something of its own (a
 * count by namespace, why the objects are kept) does not contain every
 * message, so it is drawn, and so are the objects.
 */
export function rollsUpObjects(what: string, objects: readonly DoctorObjectView[]): boolean {
  return (
    objects.length > 0 &&
    objects.every(
      (object) =>
        what.includes(object.message) ||
        // An event's message leads with its reason ("MissingDependency: …");
        // the sentence puts the object's name between the two.
        what.includes(object.message.replace(/^[A-Za-z]+: /, "")),
    )
  );
}
