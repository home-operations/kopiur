import type { ReactNode } from "react";

import { type Stat, StatStrip } from "../StatStrip";

export interface DrawerVerdict {
  /** Names the verdict for assistive technology: "Snapshot verdict". */
  label: string;
  /** One sentence: what state it is in and why that matters. */
  text: ReactNode;
}

export interface DrawerHeadProps {
  verdict?: DrawerVerdict | undefined;
  /** What this kind is, in one clause, for a reader who has not read the CRD reference. */
  meaning?: string | undefined;
  /** What it relates to — a {@link Chain}. */
  chain?: ReactNode;
  stats?: readonly Stat[] | undefined;
  statsLabel?: string | undefined;
  /** What is holding it back or why it failed; loud, and only when there is any. */
  findings?: ReactNode;
}

/**
 * The top of the resource drawer: its main information, above the tabs. One
 * sentence saying what state it is in and why that matters (and, quieter
 * under it, what the kind is), then its few headline facts, then what it
 * relates to, then anything that needs fixing.
 *
 * The state itself is not repeated here: the panel's title carries it once,
 * as an icon and a word beside the resource's name, and this sentence
 * explains it. No heading either: the panel's title is the resource's name.
 */
export function DrawerHead({
  verdict,
  meaning,
  chain,
  stats,
  statsLabel,
  findings,
}: DrawerHeadProps) {
  return (
    <div className="drawer__head">
      {verdict !== undefined || meaning !== undefined ? (
        <div className="drawer__lede">
          {verdict !== undefined ? (
            <p className="drawer__verdict" role="status" aria-label={verdict.label}>
              {verdict.text}
            </p>
          ) : null}
          {meaning !== undefined ? <p className="drawer__meaning">{meaning}</p> : null}
        </div>
      ) : null}
      {stats !== undefined && stats.length > 0 ? (
        // Four facts read as one row (the page strip); three fit a card's.
        <StatStrip
          label={statsLabel ?? "At a glance"}
          variant={stats.length > 3 ? "page" : "card"}
          stats={stats}
        />
      ) : null}
      {chain}
      {findings !== undefined && findings !== null && findings !== false ? (
        <div className="drawer__findings">{findings}</div>
      ) : null}
    </div>
  );
}
