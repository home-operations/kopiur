import type { ActivityItem } from "./activity";
import { LampBadge } from "./HealthBadge";
import { InspectLink } from "./InspectLink";
import { KindGlyph, KindName } from "./KindMark";
import { KIND_META } from "./kind";
import { RowTime } from "./RowTime";

/**
 * The overview's "Recent activity": one line per run, newest first, the whole
 * row opening the object — the attention row's columns (kind, object, state,
 * when) with what ran between the object and its state. That summary is the
 * one thing a narrow row cuts short; its full text is its title, and the
 * object's name never is.
 */
export function ActivityList({ items, now }: { items: readonly ActivityItem[]; now: Date }) {
  return (
    <ul className="activity" aria-label="Recent runs">
      {items.map((item) => {
        const { target } = item;
        return (
          <li
            key={`${target.kind}/${target.namespace ?? ""}/${target.name}/${item.what}/${item.at}`}
            className="activity-row"
            data-kind={KIND_META[target.kind].slug}
          >
            <span className="row-kind">
              <KindGlyph kind={target.kind} />
              <KindName kind={target.kind} />
            </span>
            <span className="object-id">
              <InspectLink className="object-name row-link" target={target}>
                {target.name}
              </InspectLink>
              <span className="object-ns">{target.namespace ?? "cluster-scoped"}</span>
            </span>
            <p className="activity-row__what" title={item.what.length > 0 ? item.what : undefined}>
              {item.what}
            </p>
            <span className="activity-row__state">
              <LampBadge lamp={item.lamp} />
            </span>
            <RowTime at={item.at} now={now} target={target} />
          </li>
        );
      })}
    </ul>
  );
}
