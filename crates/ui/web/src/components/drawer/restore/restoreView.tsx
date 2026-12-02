import type { RestoreDetail } from "../../../api/types";
import { humanBytes, humanDuration, relativeTime } from "../../../util/format";
import { parseRef } from "../../kind";
import { restoreVerdict } from "../../restore";
import { Chain, type ChainItem } from "../Chain";
import { DrawerHead } from "../DrawerHead";
import { conditionsTab } from "../conditionsTab";
import { FailureFinding, type RetryFix } from "../FailureFinding";
import { LogTail } from "../LogTail";
import type { DrawerView } from "../views";
import { SourceTab, TargetTab } from "./RestoreTabs";

/** A failed restore's next step, by the operator's retry classification. */
const RESTORE_RETRY: RetryFix = {
  yes: "A retry is likely to succeed: create the restore again.",
  no: "A retry will not help until the cause above is fixed.",
};

/** What an empty mover log tail means for a restore. */
const RESTORE_NO_LOG =
  "The mover Job wrote no log lines. If it failed before starting, see the failure above.";

/** Seconds from start to end; `null` while it runs or when either is unwritten. */
function tookSeconds(start: string | null | undefined, end: string | null | undefined) {
  if (start === null || start === undefined || end === null || end === undefined) return null;
  const ms = Date.parse(end) - Date.parse(start);
  return Number.isNaN(ms) ? null : ms / 1000;
}

/**
 * One restore, in the order someone recovering data needs it: its phase and
 * how far it got, the repository and snapshot it reads and the claims it
 * writes, and — when it failed — why, at the top. The wire carries no policy
 * for the snapshot, so the chain stops there rather than guessing one. A
 * restore has nothing to act on, so it has no action bar.
 */
export function restoreView(detail: RestoreDetail, now: Date): DrawerView {
  const { row } = detail;
  const verdict = restoreVerdict(row);
  const repo = row.repository ? parseRef(row.repository) : null;
  const snapshot = detail.source?.snapshot;
  const failure = detail.failure;
  const readFrom: ChainItem[] = [];
  if (repo !== null) readFrom.push({ ref: repo });
  else if (row.repository) readFrom.push({ text: row.repository });
  if (snapshot !== null && snapshot !== undefined) {
    readFrom.push({
      ref: { kind: "snapshot", name: snapshot.name, namespace: snapshot.namespace },
    });
  }
  return {
    lamp: verdict.lamp,
    head: (
      <DrawerHead
        verdict={{ label: "Restore verdict", lamp: verdict.lamp, text: verdict.text }}
        chain={
          <Chain
            kind="restore"
            namespace={row.namespace}
            before={[{ label: "Reads", items: readFrom }]}
            after={[
              {
                label: "Writes into",
                items: (row.claims.length > 0
                  ? row.claims.map((c) => c.pvc)
                  : detail.target?.pvc
                    ? [detail.target.pvc]
                    : []
                ).map((pvc) => ({ text: pvc })),
              },
            ]}
          />
        }
        stats={[
          { label: "Restored", value: humanBytes(row.bytesRestored) },
          {
            label: "Files",
            value:
              row.filesRestored !== null && row.filesRestored !== undefined
                ? row.filesRestored.toLocaleString()
                : { absent: "na" },
          },
          { label: "Took", value: humanDuration(tookSeconds(row.startTime, row.endTime)) },
          {
            label: "Started",
            value:
              row.startTime !== null && row.startTime !== undefined
                ? relativeTime(row.startTime, now)
                : { absent: "na" },
            abs: row.startTime ?? undefined,
          },
        ]}
        statsLabel={`Restore ${row.name} at a glance`}
        findings={
          failure !== null && failure !== undefined ? (
            <FailureFinding failure={failure} retryFix={RESTORE_RETRY} />
          ) : undefined
        }
      />
    ),
    tabsLabel: "About this restore",
    tabs: [
      { id: "source", label: "Source", render: () => <SourceTab detail={detail} now={now} /> },
      { id: "target", label: "Target", render: () => <TargetTab detail={detail} now={now} /> },
      {
        id: "log",
        label: "Log",
        render: () => <LogTail lines={detail.logTail} emptyNote={RESTORE_NO_LOG} />,
      },
      conditionsTab(detail.conditions, now, "restore"),
    ],
  };
}
