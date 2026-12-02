import { ChevronLeft, ChevronRight } from "lucide-react";
import type { ReactNode } from "react";

import type { PageWindow } from "../util/pagination";

export interface PagerProps {
  /** Names the landmark: "Snapshot pages", "Directory pages". */
  label: string;
  /** The slice on screen and its neighbours (named `page`, not `window`, so it never shadows the global). */
  page: PageWindow;
  /** A request for this listing is in flight: the window line says so. */
  pending?: boolean | undefined;
  /**
   * The link to the page starting at `offset`, wrapping `children` (the
   * chevron and the word). The route builds it, because only the route knows
   * its own typed search.
   */
  step: (offset: number, children: ReactNode) => ReactNode;
}

/**
 * Which slice of a listing is on screen, and the two steps either side.
 *
 * The window is stated in words rather than as a page number — "Showing
 * 501–1000 of 12043" says both how much is in front of the reader and that
 * there is more. The line is a polite live region, so a screen-reader user
 * hears where a step landed. A step that does not exist is not drawn.
 */
export function Pager({ label, page, pending = false, step }: PagerProps) {
  const { previousOffset, nextOffset } = page;
  return (
    <nav className="pager" aria-label={label}>
      <p className="pager__window" aria-live="polite">
        {pending ? "Loading…" : `Showing ${page.first}–${page.last} of ${page.total}`}
      </p>
      <div className="pager__steps">
        {previousOffset !== null
          ? step(
              previousOffset,
              <>
                <ChevronLeft size={14} strokeWidth={2} aria-hidden="true" />
                Previous
              </>,
            )
          : null}
        {nextOffset !== null
          ? step(
              nextOffset,
              <>
                Next
                <ChevronRight size={14} strokeWidth={2} aria-hidden="true" />
              </>,
            )
          : null}
      </div>
    </nav>
  );
}
