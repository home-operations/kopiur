import { Link } from "@tanstack/react-router";
import { Stethoscope } from "lucide-react";

import type { Attention, AttentionItem, AttentionProblem } from "./attention";
import { HealthBadge, LampBadge } from "./HealthBadge";
import { InspectLink } from "./InspectLink";
import { KindGlyph, KindName } from "./KindMark";
import { Message } from "./Message";
import { doctorOutcomeLamp } from "./doctor";
import { KIND_META } from "./kind";
import { RowTime } from "./RowTime";

/**
 * The overview's "Needs attention": every object that needs someone as one
 * row of one shape, the whole row its link — its kind, its name (opening the
 * resource drawer), a badge saying what is wrong and when, then under the
 * name the problem in the operator's words and the fix on its plate — then
 * the failing doctor checks that are about no object in particular, in the
 * same shape.
 */
export function AttentionList({
  attention,
  namespace,
  now,
}: {
  attention: Attention;
  namespace: string | undefined;
  now: Date;
}) {
  const { items, checks } = attention;
  if (items.length === 0 && checks.length === 0) return null;
  const search = namespace !== undefined ? { namespace } : {};
  return (
    <ul className="attention" aria-label="Objects needing attention">
      {items.map((item) => (
        <ObjectRow key={rowKey(item)} item={item} now={now} />
      ))}
      {checks.map((check) => (
        <li key={check.check} className="attention-row" data-health="failed">
          <span className="row-kind">
            <span className="kind-glyph" aria-hidden="true">
              <Stethoscope strokeWidth={1.75} />
            </span>
            <span className="kind-name">Doctor check</span>
          </span>
          <span className="object-id">
            <Link className="object-name row-link" to="/doctor" search={search}>
              {check.title}
            </Link>
          </span>
          <span className="attention-row__state">
            <LampBadge lamp={doctorOutcomeLamp("Fail")} />
          </span>
          <Problems
            problems={[
              check.fix !== undefined ? { what: check.what, fix: check.fix } : { what: check.what },
            ]}
          />
        </li>
      ))}
    </ul>
  );
}

function rowKey(item: AttentionItem): string {
  const t = item.target;
  return `${t.kind}/${t.namespace ?? ""}/${t.name}`;
}

function ObjectRow({ item, now }: { item: AttentionItem; now: Date }) {
  const { target } = item;
  return (
    <li className="attention-row" data-kind={KIND_META[target.kind].slug} data-health={item.health}>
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
      <span className="attention-row__state">
        <HealthBadge health={item.health} label={item.state} />
      </span>
      {item.at !== undefined ? <RowTime at={item.at} now={now} target={target} /> : null}
      <Problems problems={item.problems} />
    </li>
  );
}

function Problems({ problems }: { problems: readonly AttentionProblem[] }) {
  return (
    <div className="attention-row__body">
      {problems.map((problem) => (
        <div key={problem.what} className="attention-row__problem">
          <p className="attention-row__what">
            <Message text={problem.what} />
          </p>
          {problem.fix !== undefined ? (
            <p className="fix-plate">
              <span className="fix-plate__label">Fix</span>
              <span>
                <Message text={problem.fix} />
              </span>
            </p>
          ) : null}
        </div>
      ))}
    </div>
  );
}
