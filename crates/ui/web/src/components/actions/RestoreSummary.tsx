import type { RestoreSummaryFacts } from "./restoreSummary";

const SOURCE_WORD: Readonly<Record<RestoreSummaryFacts["sourceKind"], string>> = {
  snapshot: "snapshot",
  policy: "the latest snapshot of policy",
  identity: "the newest snapshot of",
};

/**
 * The sentence the restore form ends on, beside its confirm: exactly what
 * will be written where — the source as `namespace/name`, the destination as
 * `namespace/claim`, and whether files there may be overwritten.
 *
 * Always there, whatever is still unanswered: a part not yet known is said
 * to be not chosen, never left out and never guessed. When the source is in
 * another namespace than the destination it says so in its own sentence —
 * that is legitimate, and it is also exactly what a mistake looks like.
 */
export function RestoreSummary({
  facts,
  namespace,
}: {
  facts: RestoreSummaryFacts;
  /** The destination namespace; empty while unchosen. */
  namespace: string;
}) {
  const { source, destination, crossNamespace, overwrite, paths } = facts;
  return (
    <p className="restore-summary" role="status" aria-label="What this restore does">
      Restores{" "}
      {source !== undefined ? (
        <>
          {SOURCE_WORD[facts.sourceKind]} <span className="mono">{source}</span>
        </>
      ) : (
        "a source not chosen yet"
      )}{" "}
      into{" "}
      {destination !== undefined ? (
        <span className="mono">{destination}</span>
      ) : namespace.length > 0 ? (
        <>
          a claim in <span className="mono">{namespace}</span> not named yet
        </>
      ) : (
        "a claim not named yet, in a namespace not chosen yet"
      )}
      {facts.newClaim && destination !== undefined
        ? ", a claim the operator creates if none of that name exists"
        : ""}
      .{" "}
      {paths > 0
        ? `Only ${String(paths)} selected ${paths === 1 ? "path is" : "paths are"} restored. `
        : ""}
      {overwrite === "yes" ? (
        <strong>Existing files are overwritten.</strong>
      ) : overwrite === "no" ? (
        "Existing files are left alone."
      ) : (
        "Whether existing files are overwritten is not answered yet."
      )}
      {crossNamespace !== undefined ? (
        <>
          {" "}
          <strong>
            The source is in <span className="mono">{crossNamespace.source}</span> and the restore
            writes into <span className="mono">{crossNamespace.destination}</span>: a different
            namespace.
          </strong>
        </>
      ) : null}
    </p>
  );
}
