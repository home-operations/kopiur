import type { ReactNode } from "react";

import type { Lamp } from "../health";
import { KIND_META } from "../kind";
import { type CardRow, cardFacts } from "../objectCard";
import { LastRunFinding } from "../LastRun";
import type { TabSpec } from "../Tabs";
import { Chain, type ChainStep } from "./Chain";
import type { DrawerData } from "./drawerData";
import { type DrawerRelation, drawerFacts } from "./drawerFacts";
import { DrawerHead } from "./DrawerHead";
import { GateFindings } from "./DrawerSection";
import { FactsList } from "./FactsList";
import { ListActions } from "./ListActions";
import { policyView } from "./policy/policyView";
import { repositoryView } from "./repository/repositoryView";
import { restoreView } from "./restore/restoreView";
import { snapshotView } from "./snapshot/snapshotView";

/**
 * Everything the drawer shows for one resource, in its three bands: the main
 * information at the top, the tabs in the middle, the actions at the bottom.
 */
export interface DrawerView {
  /** The panel title's pill. */
  lamp: Lamp;
  head: ReactNode;
  /** Names the tab list: "About this policy". */
  tabsLabel: string;
  tabs: readonly TabSpec[];
  /**
   * The tab a drawer opens on when it is not the first: a failed run opens on
   * its log. Read once, when the resource first shows; the reader's own choice
   * is kept after that.
   */
  initialTab?: string | undefined;
  actions?: ReactNode;
}

/** The view for whatever the drawer read. Exhaustive: a new kind does not compile until it has one. */
export function drawerView(data: DrawerData, now: Date): DrawerView {
  switch (data.kind) {
    case "repository":
    case "clusterRepository":
      return repositoryView(data.kind, data.detail, data, now);
    case "snapshotPolicy":
      return policyView(data.detail, data.repositories, data.graph, now);
    case "snapshot":
      return snapshotView(data.detail, now);
    case "restore":
      return restoreView(data.detail, now);
    case "snapshotSchedule":
    case "maintenance":
    case "repositoryReplication":
    case "snapshotReplication":
      return cardView(data, now, <ListActions card={data} />);
  }
}

/** Relations on one side of the resource as chain steps, one step per label. */
function steps(related: readonly DrawerRelation[], side: DrawerRelation["side"]): ChainStep[] {
  const out = new Map<string, ChainStep["items"][number][]>();
  for (const rel of related) {
    if (rel.side !== side) continue;
    const items = out.get(rel.label) ?? [];
    items.push({ ref: rel.target });
    out.set(rel.label, items);
  }
  return [...out].map(([label, items]) => ({ label, items }));
}

/** "this policy" without the "this": what the tab list is about. */
export function aboutLabel(kind: CardRow["kind"]): string {
  return `About this ${KIND_META[kind].label.replace(/^Snapshot(?=Policy|Schedule)/, "").toLowerCase()}`;
}

/**
 * What needs fixing on a resource told from its card: a failed last run, for
 * the two kinds here that record one, and the gates that stop a schedule
 * firing. Nothing for a replication, whose phase
 * is its pill; the kinds with a view of their own place theirs themselves.
 */
function cardFindings(card: CardRow): ReactNode {
  switch (card.kind) {
    case "snapshotSchedule":
      return card.row.lastRunSucceeded === false || card.row.gates.length > 0 ? (
        <>
          <GateFindings
            gates={card.row.gates}
            title="Gates stopping this schedule"
            namespace={card.row.namespace}
          />
          <LastRunFinding row={card.row} />
        </>
      ) : undefined;
    case "maintenance":
      return card.row.lastRunSucceeded === false ? <LastRunFinding row={card.row} /> : undefined;
    case "repository":
    case "clusterRepository":
    case "snapshotPolicy":
    case "snapshot":
    case "restore":
    case "repositoryReplication":
    case "snapshotReplication":
      return undefined;
  }
}

/**
 * A resource told from its card: where it sits, its headline stats, and its
 * facts in one panel.
 */
function cardView(card: CardRow, now: Date, actions: ReactNode): DrawerView {
  const facts = cardFacts(card, now);
  const { facts: list, related } = drawerFacts(card);
  const label = KIND_META[card.kind].label;
  return {
    lamp: facts.lamp,
    head: (
      <DrawerHead
        chain={
          <Chain
            namespace={facts.namespace}
            before={steps(related, "before")}
            after={steps(related, "after")}
          />
        }
        stats={facts.stats}
        statsLabel={`${label} ${facts.name} at a glance`}
        findings={cardFindings(card)}
      />
    ),
    tabsLabel: aboutLabel(card.kind),
    tabs: [{ id: "details", label: "Details", render: () => <FactsList facts={list} /> }],
    actions,
  };
}
