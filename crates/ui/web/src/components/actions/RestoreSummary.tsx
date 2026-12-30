import { Fragment } from "react";

import type { Sentence } from "./restoreDraft";

/**
 * The sentences the restore form ends on, beside its confirm: exactly what
 * will be written where (`restoreSentences`). They are built from the same
 * draft the request body is, so they cannot describe another restore than
 * the one the button sends.
 *
 * Always there, whatever is still unanswered. Identifiers are set in
 * monospace; the two sentences that must not be skimmed — files are
 * overwritten, the source is in another namespace — are set strong.
 */
export function RestoreSummary({ sentences }: { sentences: readonly Sentence[] }) {
  return (
    <p className="restore-summary" role="status" aria-label="What this restore does">
      {sentences.map((sentence, index) => {
        const words = sentence.parts.map((part, at) =>
          typeof part === "string" ? (
            <Fragment key={at}>{part}</Fragment>
          ) : (
            <span key={at} className="mono">
              {part.code}
            </span>
          ),
        );
        return (
          <Fragment key={index}>
            {index > 0 ? " " : null}
            {sentence.strong === true ? <strong>{words}</strong> : words}
          </Fragment>
        );
      })}
    </p>
  );
}
