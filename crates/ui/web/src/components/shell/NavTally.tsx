import { healthLamp } from "../health";
import type { NavTally } from "../navTally";

/**
 * A section's count, drawn: the total in the muted ink, the window it covers
 * where it is not every object ("12 in 24h" — the snapshot count is the
 * overview's window, not every snapshot ever taken; "3 recent" — restores are
 * the window plus every unfinished one), and before them a failed
 * count with the failed icon only when something failed. All of it is
 * decoration over the link's description, which says the same in words — so
 * none of it is spoken.
 */
export function NavTallyMarks({ tally }: { tally: NavTally }) {
  const failed = healthLamp("failed");
  const Icon = failed.icon;
  return (
    <span className="nav-item__tally" aria-hidden="true">
      {tally.failing > 0 ? (
        <span className="health nav-item__failed" data-health="failed">
          <Icon size={11} strokeWidth={2.25} />
          <span>{tally.failing}</span>
        </span>
      ) : null}
      <span className="nav-item__count">
        {tally.total}
        {tally.window !== undefined ? ` ${tally.window}` : null}
      </span>
    </span>
  );
}
