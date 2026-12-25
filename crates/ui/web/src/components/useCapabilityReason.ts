/**
 * The reason a control is disabled, asked **for the namespace being acted
 * on** — not for the page's own scope.
 *
 * `/me`'s flags are namespace-scoped (addenda item 17): the backend runs its
 * access reviews for the `?namespace=` it was given, and with none it reviews
 * cluster-scoped, so a user holding a single namespaced RoleBinding sees every
 * control disabled with a reason that is not true. The namespace that decides
 * an action is the one the *object* lives in, which on a cluster-wide list is
 * per row — so this is a hook a row-level control calls with its own
 * namespace, and TanStack's cache collapses the repeats into one request per
 * distinct namespace.
 *
 * `undefined` means allowed. Everything else is a sentence for
 * `ActionButton.disabledReason`, which keeps the control visible, focusable
 * and explained rather than hiding it.
 */

import { useMe } from "../api/hooks";
import type { Capabilities } from "../api/types";
import { capabilityReason } from "./capabilities";
import { readState } from "./readState";

export function useCapabilityReason(
  namespace: string | undefined,
  capability: keyof Capabilities | readonly (keyof Capabilities)[],
): string | undefined {
  const me = readState(useMe(namespace));
  if (me.state === "failed") {
    // A refused or failed `/me` is not "you may not" — it is "nobody can say".
    // Blocking the control is still right (the write would be a guess), but
    // the reason must not claim an RBAC verdict the console never received.
    //
    // Only when there is no answer to go on: a refresh that fails over one the
    // console already holds keeps it (`readState.ts`), or one dropped request
    // would lock every control on the page, mid-form.
    return `Your permissions could not be read: ${me.problem.what} ${me.problem.fix}`;
  }
  return capabilityReason(me.state === "ready" ? me.data : undefined, capability, namespace);
}
