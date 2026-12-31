import type { AdmittedNamespacesView } from "../api/types";
import { unknownVariant } from "../util/assertNever";

/**
 * Which namespaces a `ClusterRepository` admits, in words.
 *
 * Read from the server's `admits`, which names the spec's admission. The
 * controller's own `allowedNamespaceCount` uses `-1` for "all" and `0` for a
 * selector it never resolves; neither is a count, so it is never shown.
 */
/**
 * The same, for a column headed "Admits": what follows the verb. A selector
 * is the selector itself — it is what gets matched against a namespace's
 * labels, and what a reader copies.
 */
export function admitsShort(admits: AdmittedNamespacesView): string {
  if (typeof admits === "object" && "selector" in admits) {
    const { selector } = admits.selector;
    return selector.length > 0 ? selector : "any labels";
  }
  return admitsText(admits).replace(/^admits /, "");
}

export function admitsText(admits: AdmittedNamespacesView): string {
  if (typeof admits === "string") {
    switch (admits) {
      case "all":
        return "admits all namespaces";
      case "none":
        return "admits no namespaces";
      default:
        return `admits ${unknownVariant(admits, "AdmittedNamespacesView")}`;
    }
  }
  if ("listed" in admits) {
    const { count } = admits.listed;
    return `admits ${String(count)} namespace${count === 1 ? "" : "s"}`;
  }
  if ("selector" in admits) {
    const { selector } = admits.selector;
    return `admits namespaces matching ${selector.length > 0 ? selector : "any labels"}`;
  }
  // A shape a newer server invented: named as itself, never a crash.
  return `admits ${unknownVariant(admits, "AdmittedNamespacesView")}`;
}
