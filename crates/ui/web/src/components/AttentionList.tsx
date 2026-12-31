import { Link } from "@tanstack/react-router";
import { Stethoscope } from "lucide-react";

import type { ObjectKind } from "../api/types";
import type { Attention, AttentionItem, AttentionProblem, AttentionUnlisted } from "./attention";
import { HealthBadge, LampBadge } from "./HealthBadge";
import { InspectLink } from "./InspectLink";
import { KindGlyph, KindName } from "./KindMark";
import { Message } from "./Message";
import { doctorOutcomeLamp } from "./doctor";
import { KIND_META } from "./kind";
import type { NavPath } from "./nav";
import { RowTime } from "./RowTime";

/**
 * The overview's "Needs attention": every object that needs someone as one
 * row of one shape, the whole row its link — its kind, its name (opening the
 * resource drawer), a badge saying what is wrong and when, then under the
 * name the problem in the operator's words and the fix on its plate — then
 * the failing doctor checks that are about no object in particular, in the
 * same shape. Last come the two things that keep a red verdict honest when no
 * row can: failed objects the overview counts that no read on this page
 * names (a link to their list), and stalled objects of a kind this bundle
 * cannot open.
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
  const { items, checks, unlisted, unplaced } = attention;
  if (items.length + checks.length + unlisted.length + unplaced.length === 0) return null;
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
      {unplaced.map((row) => (
        <li
          key={`${row.kind}/${row.object}`}
          className="attention-row"
          data-health="failed"
          data-unplaced=""
        >
          <span className="row-kind">
            <span className="kind-name">{row.kind}</span>
          </span>
          <span className="object-id">
            <span className="object-name">{row.object}</span>
          </span>
          <span className="attention-row__state">
            <HealthBadge health="failed" label="Stalled" />
          </span>
          <Problems
            problems={[
              row.fix !== undefined ? { what: row.what, fix: row.fix } : { what: row.what },
            ]}
          />
        </li>
      ))}
      {unlisted.map((row) => (
        <UnlistedRow key={row.kind} row={row} search={search} />
      ))}
    </ul>
  );
}

/** Where each kind is listed, and what the link calls it. Exhaustive. */
function listOf(kind: ObjectKind): { to: NavPath; one: string; many: string } {
  switch (kind) {
    case "repository":
    case "clusterRepository":
      return { to: "/repositories", one: "repository", many: "repositories" };
    case "maintenance":
      return { to: "/maintenance", one: "maintenance", many: "maintenance" };
    case "snapshotPolicy":
      return { to: "/policies", one: "policy", many: "policies" };
    case "snapshotSchedule":
      return { to: "/schedules", one: "schedule", many: "schedules" };
    case "snapshot":
      return { to: "/snapshots", one: "snapshot", many: "snapshots" };
    case "restore":
      return { to: "/restores", one: "restore", many: "restores" };
    case "repositoryReplication":
    case "snapshotReplication":
      return { to: "/replications", one: "replication", many: "replications" };
  }
}

/**
 * Failed objects the verdict counts and no row above names: how many, of
 * which kind, and the list that shows them. The verdict is never red without
 * a line that says where to look.
 */
function UnlistedRow({ row, search }: { row: AttentionUnlisted; search: { namespace?: string } }) {
  const list = listOf(row.kind);
  const noun = row.count === 1 ? list.one : list.many;
  return (
    <li
      className="attention-row"
      data-kind={KIND_META[row.kind].slug}
      data-health="failed"
      data-unlisted=""
    >
      <span className="row-kind">
        <KindGlyph kind={row.kind} />
        <KindName kind={row.kind} />
      </span>
      <span className="object-id">
        <Link
          className="object-name row-link"
          to={list.to}
          search={row.kind === "snapshot" ? { ...search, phase: "failed" } : search}
        >
          {row.count} more failed {noun}
        </Link>
      </span>
      <span className="attention-row__state">
        <HealthBadge health="failed" />
      </span>
      <Problems
        problems={[
          {
            what: `The overview counts ${String(row.count)} failed ${noun} that no row here names. The list shows ${row.count === 1 ? "it" : "them"}.`,
          },
        ]}
      />
    </li>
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
