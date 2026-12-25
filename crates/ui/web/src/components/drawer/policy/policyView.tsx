import type { PolicyDetail, RepositorySummary } from "../../../api/types";
import { humanCount, relativeTime } from "../../../util/format";
import { countFact } from "../../countFact";
import { gateSeverityLamp } from "../../gates";
import { type Lamp, healthLamp } from "../../health";
import { parseRef } from "../../kind";
import { cardFacts } from "../../objectCard";
import { policyVerdict } from "../../policy";
import { LastRunFinding } from "../../LastRun";
import { nodeMeaning } from "../../topology/drawer";
import type { TopologyModel } from "../../topology/model";
import { Chain, type ChainItem } from "../Chain";
import { DrawerHead } from "../DrawerHead";
import { conditionsTab } from "../conditionsTab";
import { GateFindings } from "../DrawerSection";
import { GraphFindings, GraphRelationships } from "../GraphSections";
import { graphContext } from "../graphFacts";
import type { DrawerView } from "../views";
import { PolicyActions } from "./PolicyActions";
import { RunsTab, TriggerFinding } from "./RunsTab";
import { BacksUpTab, RetentionTab, SnapshotsTab, VerificationTab } from "./PolicyTabs";

/**
 * The panel's one state: suspended, then the worst gate holding it, then
 * "Never succeeded" for a policy that has no successful snapshot to its name,
 * else active. A policy that has never worked must not sit under a calm
 * "Active" while its own facts say "never" beside it — the same degraded
 * state the overview's attention row gives it.
 */
function policyLamp(detail: PolicyDetail): Lamp {
  const { row } = detail;
  if (row.suspended) return healthLamp("suspended");
  const gates = detail.gates.map((gate) => gateSeverityLamp(gate.severity));
  const gate = gates.find((lamp) => lamp.key === "failed") ?? gates[0];
  if (gate !== undefined) return gate;
  if (row.lastSuccessfulSnapshot === null || row.lastSuccessfulSnapshot === undefined) {
    return { ...healthLamp("degraded"), word: "Never succeeded" };
  }
  return { ...healthLamp("healthy"), word: "Active" };
}

/**
 * The repositories it writes into, each with its own pill when its row is
 * loaded. A key the console cannot read stays its text, never dropped.
 */
function writesInto(
  keys: readonly string[],
  rows: readonly RepositorySummary[] | undefined,
  now: Date,
): ChainItem[] {
  return keys.map((key): ChainItem => {
    const ref = parseRef(key);
    if (ref === null) return { text: key };
    const row = rows?.find(
      (r) =>
        r.name === ref.name &&
        (r.kind === "ClusterRepository") === (ref.kind === "clusterRepository") &&
        (r.namespace ?? undefined) === ref.namespace,
    );
    const kind = ref.kind === "clusterRepository" ? "clusterRepository" : "repository";
    return { ref, health: row && cardFacts({ kind, row }, now).lamp };
  });
}

/**
 * One policy: what it writes and whether it has ever worked (the verdict),
 * the schedules that fire it and the repositories it writes into (the chain),
 * then the recipe, how its runs went (the last run, readiness, the manual
 * trigger), its retention, its verification and its snapshots a tab away.
 */
export function policyView(
  detail: PolicyDetail,
  repositories: readonly RepositorySummary[] | undefined,
  model: TopologyModel | undefined,
  now: Date,
): DrawerView {
  const { row } = detail;
  const graph = graphContext(model, {
    kind: "snapshotPolicy",
    name: row.name,
    namespace: row.namespace,
  });
  const lamp = policyLamp(detail);
  return {
    lamp,
    head: (
      <DrawerHead
        verdict={{ label: "Policy verdict", text: policyVerdict(row).text }}
        meaning={nodeMeaning("policy")}
        chain={
          <Chain
            namespace={row.namespace}
            before={[
              {
                label: "Fired by",
                items: detail.schedules.map((schedule) => ({
                  ref: {
                    kind: "snapshotSchedule",
                    name: schedule.name,
                    namespace: schedule.namespace,
                  },
                  health: cardFacts({ kind: "snapshotSchedule", row: schedule }, now).lamp,
                })),
              },
            ]}
            after={[
              { label: "Writes into", items: writesInto(row.repositories, repositories, now) },
            ]}
          />
        }
        stats={[
          { label: "Live snapshots", value: countFact(row.activeSnapshotCount) },
          {
            label: "Last success",
            value:
              row.lastSuccessfulSnapshot !== null && row.lastSuccessfulSnapshot !== undefined
                ? relativeTime(row.lastSuccessfulSnapshot, now)
                : { absent: "loud", text: "never succeeded" },
            abs: row.lastSuccessfulSnapshot ?? undefined,
          },
          {
            label: "Last verified",
            value:
              row.lastVerified !== null && row.lastVerified !== undefined
                ? relativeTime(row.lastVerified, now)
                : { absent: "loud", text: "never verified" },
            abs: row.lastVerified ?? undefined,
          },
          { label: "Schedules", value: humanCount(detail.schedules.length) },
        ]}
        statsLabel={`SnapshotPolicy ${row.name} at a glance`}
        findings={
          <>
            <LastRunFinding row={row} />
            <TriggerFinding trigger={row.trigger} />
            <GateFindings
              gates={detail.gates}
              title="Gates holding this policy"
              namespace={row.namespace}
            />
            {graph !== null ? <GraphFindings context={graph} /> : null}
          </>
        }
      />
    ),
    tabsLabel: "About this policy",
    tabs: [
      { id: "backs-up", label: "Backs up", render: () => <BacksUpTab detail={detail} now={now} /> },
      { id: "runs", label: "Runs", render: () => <RunsTab row={row} now={now} /> },
      { id: "retention", label: "Retention", render: () => <RetentionTab detail={detail} /> },
      {
        id: "verification",
        label: "Verification",
        render: () => <VerificationTab detail={detail} now={now} />,
      },
      {
        id: "snapshots",
        label: "Snapshots",
        count: detail.recentSnapshots.length,
        render: () => <SnapshotsTab detail={detail} now={now} />,
      },
      ...(graph !== null
        ? [
            {
              id: "relationships",
              label: "Relationships",
              render: () => <GraphRelationships context={graph} />,
            },
          ]
        : []),
      conditionsTab(detail.conditions, now, "policy"),
    ],
    actions: <PolicyActions row={row} />,
  };
}
