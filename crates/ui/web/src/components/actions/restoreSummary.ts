/**
 * What a restore will do, as the facts its last sentence states: the source
 * in full (`namespace/name`), the destination in full (`namespace/claim`),
 * and whether files there may be overwritten.
 *
 * The form's fields each show one answer; this is the whole of them read
 * together, which is the only place a mismatch shows — a snapshot from one
 * namespace about to be written over a claim in another. Pure, so the
 * sentence is tested apart from its markup (`RestoreSummary.tsx`).
 */

import type { RestoreAnswers } from "./restoreAnswers";
import { type OverwriteChoice, splitPaths } from "./restoreBody";

export interface RestoreSummaryFacts {
  /** `namespace/name` (or `user@host[:path]`); undefined while not chosen. */
  source: string | undefined;
  sourceKind: "snapshot" | "policy" | "identity";
  /** `namespace/claim`; undefined while either half is missing. */
  destination: string | undefined;
  /** The claim is one the operator is asked to create. */
  newClaim: boolean;
  overwrite: OverwriteChoice;
  /** Set when the source lives in another namespace than the destination. */
  crossNamespace: { source: string; destination: string } | undefined;
  /** How many paths are selected; 0 is the whole snapshot. */
  paths: number;
}

/**
 * `namespace` is the destination: the restore's own namespace, which is also
 * its claim's. A source named without a namespace is read in that one — the
 * server does the same — so it is spelled out rather than left bare.
 */
export function restoreSummary(answers: RestoreAnswers, namespace: string): RestoreSummaryFacts {
  const { source, target } = answers;
  const dest = namespace.trim();
  const qualified = (name: string, ns: string): string | undefined => {
    const n = name.trim();
    if (n.length === 0) return undefined;
    const where = ns.trim().length > 0 ? ns.trim() : dest;
    return where.length > 0 ? `${where}/${n}` : n;
  };
  const differs = (ns: string) =>
    ns.trim().length > 0 && dest.length > 0 && ns.trim() !== dest
      ? { source: ns.trim(), destination: dest }
      : undefined;

  let named: Pick<RestoreSummaryFacts, "source" | "sourceKind" | "crossNamespace">;
  switch (answers.sourceKind) {
    case "snapshotRef":
      named = {
        sourceKind: "snapshot",
        source: qualified(source.snapshotName, source.snapshotNamespace),
        crossNamespace:
          source.snapshotName.trim().length > 0 ? differs(source.snapshotNamespace) : undefined,
      };
      break;
    case "fromPolicy":
      named = {
        sourceKind: "policy",
        source: qualified(source.policyName, source.policyNamespace),
        crossNamespace:
          source.policyName.trim().length > 0 ? differs(source.policyNamespace) : undefined,
      };
      break;
    case "identity": {
      const user = source.username.trim();
      const host = source.hostname.trim();
      const path = source.identityPath.trim();
      named = {
        sourceKind: "identity",
        source:
          user.length > 0 && host.length > 0
            ? `${user}@${host}${path.length > 0 ? `:${path}` : ""}`
            : undefined,
        crossNamespace: undefined,
      };
      break;
    }
    default:
      return answers.sourceKind satisfies never;
  }

  const newClaim = answers.targetKind === "pvc";
  const claim = (newClaim ? target.newClaimName : target.claimName).trim();
  return {
    ...named,
    destination: claim.length > 0 && dest.length > 0 ? `${dest}/${claim}` : undefined,
    newClaim,
    overwrite: answers.overwrite,
    paths: splitPaths(answers.pathLines).length,
  };
}
