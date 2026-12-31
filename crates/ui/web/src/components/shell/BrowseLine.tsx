import { healthLamp } from "../health";
import type { BrowseStatus } from "../browse/browsed";

/**
 * Browse's place in the sidebar's count column: nothing while no session is
 * running, the word "live" while one is, and the failed icon when the last
 * one failed. Decoration over the link's description, which says the same as
 * a sentence — so none of it is spoken.
 */
export function BrowseLine({ status }: { status: BrowseStatus }) {
  if (status.state === "idle") return null;
  const Icon = healthLamp("failed").icon;
  return (
    <span className="nav-item__tally" aria-hidden="true" data-browse={status.state}>
      {status.state === "failed" ? (
        <span className="health nav-item__failed" data-health="failed">
          <Icon size={11} strokeWidth={2.25} />
          <span>failed</span>
        </span>
      ) : (
        <span className="nav-item__count">live</span>
      )}
    </span>
  );
}
