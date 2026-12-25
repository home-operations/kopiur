import { healthLamp } from "./health";
import type { Verdict } from "./verdict";

/**
 * The overview's answer to "is my data safe?": the state and a short headline
 * on one line, then what the headline counts as a row of short facts — a
 * number and what it counts — so it is read at a glance rather than as one
 * long sentence that wraps.
 *
 * A named live region, not a heading: the page's answer belongs under the
 * shell's `h1`, and `role="status"` is what announces it when it changes. It
 * is *spoken* as the one sentence (`Verdict.text`); the laid-out pieces are
 * that sentence drawn, and are hidden from assistive technology so it is not
 * read twice.
 *
 * `verdict` is `null` while a source is still on its way: never green, and
 * never a guess.
 */
export function VerdictLine({
  verdict,
  asOf,
}: {
  verdict: Verdict | null;
  /** How long ago the status report was read: "now", "2m ago". */
  asOf?: string | undefined;
}) {
  if (verdict === null) {
    const lamp = healthLamp("pending");
    const Icon = lamp.icon;
    return (
      <div className="verdict verdict--overview" role="status" aria-label="Vault verdict">
        <div className="verdict__line">
          <span className="verdict__lamp" data-health="pending">
            <Icon size={18} strokeWidth={2} aria-hidden="true" />
            <span>Checking</span>
          </span>
          <span className="verdict__text">Checking the vault…</span>
        </div>
      </div>
    );
  }
  const lamp = healthLamp(verdict.health);
  const Icon = lamp.icon;
  return (
    <div className="verdict verdict--overview" role="status" aria-label="Vault verdict">
      <p className="visually-hidden">
        {lamp.word}. {verdict.text}
        {verdict.note !== undefined ? ` ${verdict.note}` : ""}
      </p>
      <div className="verdict__line" aria-hidden="true">
        <span className="verdict__lamp" data-health={lamp.key}>
          <Icon size={18} strokeWidth={2} />
          <span>{lamp.word}</span>
        </span>
        <span className="verdict__text">{verdict.headline}</span>
        {asOf !== undefined ? <span className="verdict__meta">as of {asOf}</span> : null}
      </div>
      {verdict.facts.length > 0 ? (
        <ul className="verdict__facts" aria-hidden="true">
          {verdict.facts.map((fact) => (
            <Fact key={fact} text={fact} />
          ))}
        </ul>
      ) : null}
      {verdict.asides.length > 0 || verdict.note !== undefined ? (
        <p className="verdict__aside" aria-hidden="true">
          {[...verdict.asides, ...(verdict.note !== undefined ? [verdict.note] : [])].join(" ")}
        </p>
      ) : null}
    </div>
  );
}

/** One fact: its leading count set apart, so a row of them scans as numbers. */
function Fact({ text }: { text: string }) {
  const match = /^(\d+)\s+(.*)$/.exec(text);
  return (
    <li>
      {match !== null ? (
        <>
          <span className="verdict__count">{match[1]}</span> {match[2]}
        </>
      ) : (
        text
      )}
    </li>
  );
}
