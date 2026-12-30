import type { DoctorObjectView, DoctorOtherObjectView } from "../api/types";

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
 * # It is hidden only when nothing would be lost
 *
 * Hiding the sentence is safe only if everything it says is under it. So,
 * all of these must hold, and any doubt draws the sentence:
 *
 * - every listed finding's message is in it — one it capped away ("… (+3
 *   more)") is not, so a capped sentence is drawn;
 * - findings on kinds this build does not know are listed too
 *   (`otherObjects`); they used to be left off the wire, and a sentence that
 *   named one was the only place it was said;
 * - a count the sentence opens with ("4 warning(s) …") is the number listed —
 *   more than that, and something it counts is not below it;
 * - with the messages taken out, what is left is a lead-in and the objects'
 *   names, not prose of its own (why the objects are kept, a count by
 *   namespace).
 */
export function rollsUpObjects(
  what: string,
  objects: readonly Pick<DoctorObjectView | DoctorOtherObjectView, "message">[],
): boolean {
  if (objects.length === 0) return false;
  const counted = /^\s*(\d+)\b/.exec(what)?.[1];
  if (counted !== undefined && Number(counted) !== objects.length) return false;
  let rest = what;
  for (const { message } of objects) {
    // An event's message leads with its reason ("MissingDependency: …");
    // the sentence puts the object's name between the two.
    const said = [message, message.replace(/^[A-Za-z]+: /, "")].find(
      (text) => text.length > 0 && rest.includes(text),
    );
    if (said === undefined) return false;
    rest = rest.replace(said, "");
  }
  return rest.length <= LEAD_IN + PER_OBJECT * objects.length;
}

/** The longest a sentence's own opening runs ("4 warning(s) on kopiur objects in the last hour:"). */
const LEAD_IN = 64;
/** What a sentence spends naming one object and its reason, between two messages. */
const PER_OBJECT = 96;
