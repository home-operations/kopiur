import type { SnapshotDetail } from "../../../api/types";
import { humanBytes, humanDuration, relativeTime } from "../../../util/format";
import { countFact } from "../../countFact";
import { parseRef } from "../../kind";
import { durationSeconds, snapshotPhaseLamp, snapshotVerdict } from "../../snapshot";
import { SnapshotActions } from "../../SnapshotActions";
import { Chain, type ChainItem } from "../Chain";
import { DrawerHead } from "../DrawerHead";
import { detailsTab } from "../detailsTab";
import { GateFindings } from "../DrawerSection";
import { FailureFinding, type RetryFix } from "../FailureFinding";
import { LogTail } from "../LogTail";
import type { DrawerView } from "../views";
import { BrowseFiles } from "./BrowseFiles";
import { LineageSection, OverviewTab, RetentionTab } from "./SnapshotTabs";

/** A failed snapshot's next step, by the operator's retry classification. */
const SNAPSHOT_RETRY: RetryFix = {
  yes: "A retry is likely to succeed: take the snapshot again (Snapshot now, or wait for the next scheduled run).",
  no: "A retry will not help until the cause above is fixed.",
};

/** What an empty mover log tail means for a snapshot. */
const SNAPSHOT_NO_LOG =
  "The mover Job wrote no log lines. If it failed before starting, see the failure above.";

/** A repository key as a chain item: a reference when it reads as one, its text otherwise. */
function repositoryItem(key: string | null | undefined): ChainItem[] {
  if (key === null || key === undefined || key.length === 0) return [];
  const ref = parseRef(key);
  return [ref === null ? { text: key } : { ref }];
}

/**
 * One snapshot: its phase in a sentence, the repository and policy it was
 * made through, its size and timing, and anything holding or failing it —
 * then four tabs: what the run did and where it lives, whether retention keeps
 * it, the log, and its lineage and conditions. Its actions, and the way into
 * its files, are in the foot.
 */
export function snapshotView(detail: SnapshotDetail, now: Date): DrawerView {
  const { row } = detail;
  const verdict = snapshotVerdict(row);
  const failure = detail.failure;
  const took = durationSeconds(row);
  return {
    lamp: verdict.lamp,
    head: (
      <DrawerHead
        verdict={{ label: "Snapshot verdict", text: verdict.text }}
        chain={
          <Chain
            namespace={row.namespace}
            before={[
              { label: "Copied from", items: repositoryItem(row.copiedFrom) },
              { label: "In", items: repositoryItem(row.repository) },
              {
                label: "Taken under",
                items:
                  row.policy !== null && row.policy !== undefined && row.policy.length > 0
                    ? [
                        {
                          ref: {
                            kind: "snapshotPolicy",
                            name: row.policy,
                            namespace: row.namespace,
                          },
                        },
                      ]
                    : [],
              },
            ]}
            after={[]}
          />
        }
        stats={[
          { label: "Size", value: humanBytes(detail.stats?.sizeBytes ?? row.sizeBytes) },
          {
            label: "Files",
            value: countFact(row.filesTotal),
          },
          {
            // A run still going, or one whose end precedes its start (clock
            // skew), has no duration: the worded absence, as on the restore
            // drawer and both cards — never the table's bare `-`.
            label: "Took",
            value: took === null ? { absent: "na" } : humanDuration(took),
          },
          {
            label: "Started",
            value:
              row.startTime !== null && row.startTime !== undefined
                ? relativeTime(row.startTime, now)
                : { absent: "na" },
            abs: row.startTime ?? undefined,
          },
        ]}
        statsLabel={`Snapshot ${row.name} at a glance`}
        findings={
          <>
            {failure !== null && failure !== undefined ? (
              <FailureFinding failure={failure} retryFix={SNAPSHOT_RETRY} />
            ) : null}
            <GateFindings
              gates={detail.gates}
              title="Gates holding this snapshot"
              namespace={row.namespace}
            />
          </>
        }
      />
    ),
    tabsLabel: "About this snapshot",
    tabs: [
      {
        id: "overview",
        label: "Overview",
        render: () => <OverviewTab detail={detail} now={now} />,
      },
      { id: "retention", label: "Retention", render: () => <RetentionTab detail={detail} /> },
      {
        id: "log",
        label: "Log",
        render: () => <LogTail lines={detail.logTail} emptyNote={SNAPSHOT_NO_LOG} />,
      },
      detailsTab(detail.conditions, now, "snapshot", <LineageSection detail={detail} />),
    ],
    // A failed run is opened to find out why: its log comes first.
    initialTab: snapshotPhaseLamp(row.phase).key === "failed" ? "log" : undefined,
    actions: (
      <div className="drawer-actions">
        <SnapshotActions
          row={row}
          extra={
            detail.browsable ? <BrowseFiles namespace={row.namespace} name={row.name} /> : undefined
          }
        />
      </div>
    ),
  };
}
