import type { RestoreDetail } from "../../../api/types";
import { elapsedSeconds, humanBytes, humanDuration, relativeTime } from "../../../util/format";
import { countFact } from "../../countFact";
import { parseRef } from "../../kind";
import { restoreVerdict, startAbsence } from "../../restore";
import { Chain, type ChainItem } from "../Chain";
import { DrawerHead } from "../DrawerHead";
import { detailsTab } from "../detailsTab";
import { FailureFinding, type RetryFix } from "../FailureFinding";
import { LogTail } from "../LogTail";
import type { DrawerView } from "../views";
import { OverviewTab } from "./RestoreTabs";

/** A failed restore's next step, by the operator's retry classification. */
const RESTORE_RETRY: RetryFix = {
  yes: "A retry is likely to succeed: create the restore again.",
  no: "A retry will not help until the cause above is fixed.",
};

/** What an empty mover log tail means for a restore. */
const RESTORE_NO_LOG =
  "The mover Job wrote no log lines. If it failed before starting, see the failure above.";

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
  const took = elapsedSeconds(row.startTime, row.endTime);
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
        verdict={{ label: "Restore verdict", text: verdict.text }}
        chain={
          <Chain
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
            value: countFact(row.filesRestored),
          },
          { label: "Took", value: took === null ? { absent: "na" } : humanDuration(took) },
          {
            label: "Started",
            value:
              row.startTime !== null && row.startTime !== undefined
                ? relativeTime(row.startTime, now)
                : // Never "—" (does not apply) and never "not started" for
                  // one that ran: which absence it is (`restoreStart`).
                  { absent: "quiet", text: startAbsence(row) },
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
      {
        id: "overview",
        label: "Overview",
        render: () => <OverviewTab detail={detail} now={now} />,
      },
      {
        id: "log",
        label: "Log",
        render: () => <LogTail lines={detail.logTail} emptyNote={RESTORE_NO_LOG} />,
      },
      detailsTab(detail.conditions, now, "restore"),
    ],
    // A failed restore is opened to find out why: its log comes first.
    initialTab: verdict.lamp.key === "failed" ? "log" : undefined,
  };
}
