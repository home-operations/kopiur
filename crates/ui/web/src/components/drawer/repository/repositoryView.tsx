import { Wrench } from "lucide-react";

import type {
  PolicyRow,
  ReplicationRef,
  ReplicationsView,
  RepositoryDetail,
} from "../../../api/types";
import { unknownVariant } from "../../../util/assertNever";
import { humanBytes, relativeTime } from "../../../util/format";
import { countFact } from "../../countFact";
import { cardFacts } from "../../objectCard";
import { repositoryVerdict, storageFact } from "../../repository";
import { RepositoryActions } from "../../RepositoryActions";
import type { TopologyModel } from "../../topology/model";
import { Chain, type ChainItem } from "../Chain";
import { DrawerHead } from "../DrawerHead";
import { detailsTab } from "../detailsTab";
import { DrawerSection, GateFindings } from "../DrawerSection";
import { GraphFindings, GraphRelationships, NoCopyFinding } from "../GraphSections";
import { graphContext } from "../graphFacts";
import type { DrawerView } from "../views";
import { MaintenanceCoverage, OverviewTab, SessionsNote, SessionsSection } from "./RepositoryTabs";

/** What the repository drawer reads besides the detail: rows that give its chain live pills. */
export interface RepositoryExtras {
  policies?: readonly PolicyRow[] | undefined;
  replications?: ReplicationsView | undefined;
  graph?: TopologyModel | undefined;
}

/**
 * A replication the server named, with its own pill when its row is loaded —
 * matched on kind, namespace and name, never a same-named one elsewhere.
 */
function replicationItem(
  ref: ReplicationRef,
  rows: ReplicationsView | undefined,
  now: Date,
): ChainItem {
  const same = (r: { namespace: string; name: string }) =>
    r.namespace === ref.namespace && r.name === ref.name;
  const target = { kind: ref.kind, name: ref.name, namespace: ref.namespace };
  switch (ref.kind) {
    case "snapshotReplication": {
      const row = rows?.snapshot.find(same);
      return { ref: target, health: row && cardFacts({ kind: ref.kind, row }, now).lamp };
    }
    case "repositoryReplication": {
      const row = rows?.repository.find(same);
      return { ref: target, health: row && cardFacts({ kind: ref.kind, row }, now).lamp };
    }
    default: {
      // A kind this bundle does not know, or an older server's bare name: shown
      // as the server sent it, never dropped and never guessed into a link.
      const raw: unknown = ref;
      return {
        text: typeof raw === "string" ? raw : unknownVariant(ref.kind, "ReplicationKind"),
      };
    }
  }
}

/**
 * One repository: what it is doing (the verdict), what feeds it and what it
 * feeds (the chain), its headline numbers and anything holding it — then
 * three tabs: what is in it and how it is reached, how it is maintained, and
 * who is browsing it, its relationships and its conditions.
 */
export function repositoryView(
  kind: "repository" | "clusterRepository",
  detail: RepositoryDetail,
  extras: RepositoryExtras,
  now: Date,
): DrawerView {
  const { summary } = detail;
  const verdict = repositoryVerdict(summary);
  const namespace = summary.namespace ?? undefined;
  const graph = graphContext(extras.graph, { kind, name: summary.name, namespace });
  const written: ChainItem[] = detail.policies.map((p) => {
    const row = extras.policies?.find((r) => r.namespace === p.namespace && r.name === p.name);
    return {
      ref: { kind: "snapshotPolicy", name: p.name, namespace: p.namespace },
      health: row && cardFacts({ kind: "snapshotPolicy", row }, now).lamp,
    };
  });
  return {
    lamp: verdict.lamp,
    head: (
      <DrawerHead
        verdict={{ label: "Repository verdict", text: verdict.text }}
        chain={
          <Chain
            namespace={namespace}
            before={[
              {
                label: "Fired by",
                items: detail.schedules.map((row) => ({
                  ref: { kind: "snapshotSchedule", name: row.name, namespace: row.namespace },
                  health: cardFacts({ kind: "snapshotSchedule", row }, now).lamp,
                })),
              },
              { label: "Written by", items: written },
              {
                label: "Copied in by",
                items: detail.replicationsIn.map((r) =>
                  replicationItem(r, extras.replications, now),
                ),
              },
            ]}
            after={[
              {
                label: "Copies to",
                items: detail.replicationsOut.map((r) =>
                  replicationItem(r, extras.replications, now),
                ),
              },
            ]}
          />
        }
        stats={[
          {
            label: "Snapshots",
            value: countFact(summary.snapshotCount),
          },
          {
            label: "Stored",
            value: storageFact(summary.access, humanBytes(summary.totalSizeBytes)),
          },
          {
            label: "Index blobs",
            value: storageFact(summary.access, countFact(summary.indexBlobCount)),
          },
          {
            label: "Last observed",
            value:
              summary.lastObservedAt !== null && summary.lastObservedAt !== undefined
                ? relativeTime(summary.lastObservedAt, now)
                : { absent: "unreported", field: "repositoryLastObserved" },
          },
        ]}
        statsLabel={`Repository ${summary.name} at a glance`}
        findings={
          <>
            <SessionsNote count={detail.sessions.length} />
            <GateFindings
              gates={detail.gates}
              title="Gates holding this repository"
              namespace={namespace}
            />
            {graph?.node.replicatesNowhere === true ? (
              <NoCopyFinding name={summary.name} access={summary.access} />
            ) : null}
            {graph !== null ? <GraphFindings context={graph} /> : null}
          </>
        }
      />
    ),
    tabsLabel: "About this repository",
    tabs: [
      {
        id: "overview",
        label: "Overview",
        render: () => <OverviewTab detail={detail} now={now} />,
      },
      {
        id: "maintenance",
        label: "Maintenance",
        render: () => (
          <DrawerSection title="Maintenance" icon={Wrench}>
            <MaintenanceCoverage
              maintenance={detail.maintenance}
              access={summary.access}
              now={now}
            />
          </DrawerSection>
        ),
      },
      // Always the last tab; what the graph adds appears inside it when it arrives.
      detailsTab(
        detail.conditions,
        now,
        "repository",
        <>
          <SessionsSection detail={detail} now={now} />
          {graph !== null ? <GraphRelationships context={graph} /> : null}
        </>,
      ),
    ],
    actions: (
      <div className="drawer-actions">
        <RepositoryActions detail={detail} />
      </div>
    ),
  };
}
