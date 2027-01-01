import { Camera, Database, FolderTree, GitBranch, Timer } from "lucide-react";
import type { ReactNode } from "react";

import { useSnapshotRetention, useSnapshots } from "../../../api/hooks";
import { SnapshotSizeChart } from "../../../charts/SnapshotSizeChart";
import { isNotPermitted, problemKind } from "../../../api/problem";
import type { Problem, SnapshotDetail as SnapshotDetailData } from "../../../api/types";
import {
  EMPTY_CELL,
  formatTimestamp,
  humanBytes,
  humanCount,
  relativeTime,
} from "../../../util/format";
import { ErrorState, NotPermittedState } from "../../ErrorState";
import { type Fact, Facts } from "../../Facts";
import { Finding } from "../../Finding";
import { healthLamp } from "../../health";
import { LineageTrail } from "../../LineageTrail";
import { LoadingState } from "../../LoadingState";
import { readState } from "../../readState";
import { StaleNotice } from "../../StaleNotice";
import { NotReported } from "../../NotReported";
import { RetentionPreview } from "../../RetentionPreview";
import { deletionPolicyLabel, originLabel, snapshotPhaseLamp } from "../../snapshot";
import { Disclosure } from "../../Disclosure";
import { DrawerSection } from "../DrawerSection";

/**
 * What the run did, where the snapshot lives and what it read — and, behind a
 * closed section, its size among its policy's other runs.
 */
export function OverviewTab({ detail, now }: { detail: SnapshotDetailData; now: Date }) {
  return (
    <>
      <DrawerSection title="This run" icon={Camera}>
        <Facts label="This run" facts={runFacts(detail, now)} />
      </DrawerSection>
      <DrawerSection title="In the repository" icon={Database}>
        <Facts label="In the repository" facts={storageFacts(detail)} />
      </DrawerSection>
      <DrawerSection title="Sources" icon={FolderTree}>
        {detail.sources.length > 0 ? (
          <ul className="ref-list" aria-label="Source paths">
            {detail.sources.map((source) => (
              <li key={source} className="label-strip">
                <span className="label-strip__kind">path</span>
                <span className="label-strip__name mono">{source}</span>
              </li>
            ))}
          </ul>
        ) : (
          <p className="page__section-note">No resolved sources are recorded.</p>
        )}
      </DrawerSection>
      {/* Closed until asked for: a policy's history is a list call the drawer
          must not pay for on every open. */}
      <section className="page__section drawer__region" aria-label="Size over time">
        <Disclosure label="Size over time">
          <SizeHistory detail={detail} />
        </Disclosure>
      </section>
    </>
  );
}

/** "All 13 snapshots", or "The newest 100 of 240 snapshots" when the history is cut. */
function historyText(shown: number, total: number): string {
  const count = (n: number) => `${String(n)} snapshot${n === 1 ? "" : "s"}`;
  return total > shown ? `The newest ${String(shown)} of ${count(total)}` : `All ${count(shown)}`;
}

/** How many runs the size history reads: the newest, which is what a trend is. */
const HISTORY_RUNS = 100;

/**
 * This snapshot's size among its policy's other runs into the same
 * repository. Read only once its section is opened — a policy's history is a
 * list call the drawer must not pay for unopened. A fan-out policy writes one
 * series per repository, so the repository narrows it: sizes in two
 * repositories are two different trends.
 *
 * The line above the chart says only what was read. Whether this snapshot's
 * own point is the one shown is the chart's to say (`SnapshotSizeChart`): a
 * policy with several sources charts one of them, and a run with no size has
 * no point at all.
 */
function SizeHistory({ detail }: { detail: SnapshotDetailData }) {
  const { row } = detail;
  const policy = row.policy ?? "";
  const history = useSnapshots(
    {
      namespace: row.namespace,
      policy,
      repository: row.repository ?? undefined,
      limit: HISTORY_RUNS,
    },
    { enabled: policy.length > 0 },
  );
  if (policy.length === 0) {
    return (
      <p className="page__section-note">
        No <span className="mono">SnapshotPolicy</span> governs this snapshot, so it has no runs to
        trend against.
      </p>
    );
  }
  const read = readState(history);
  if (read.state === "loading") {
    return <LoadingState what="this policy's earlier runs" rows={3} />;
  }
  if (read.state === "failed") {
    const { problem } = read;
    if (isNotPermitted(problem)) {
      return <NotPermittedState problem={problem} what="this policy's earlier runs" />;
    }
    return (
      <ErrorState
        problem={problem}
        what="this policy's earlier runs"
        onRetry={() => void history.refetch()}
      />
    );
  }
  return (
    <>
      {read.stale !== null ? (
        <StaleNotice stale={read.stale} onRetry={() => void history.refetch()} />
      ) : null}
      <p className="page__section-note">
        {historyText(read.data.items.length, read.data.total)} of{" "}
        <span className="mono">{policy}</span>
        {row.repository !== null && row.repository !== undefined ? (
          <>
            {" "}
            into <span className="mono">{row.repository}</span>
          </>
        ) : null}
        .
      </p>
      <SnapshotSizeChart
        rows={read.data.items}
        maxSeries={1}
        focus={{
          namespace: row.namespace,
          name: row.name,
          policy: row.policy,
          source: row.identity,
        }}
      />
    </>
  );
}

/**
 * Will this restore point still be here? The cheap verdict that rides on the
 * detail first, then the whole bucketed plan — read only once this tab is
 * open. The two never disagree: both come from `kopiur_api::retention`.
 */
export function RetentionTab({ detail }: { detail: SnapshotDetailData }) {
  const { retentionPreview: preview, row } = detail;
  return (
    <DrawerSection title="Retention" icon={Timer}>
      {preview !== null && preview !== undefined ? (
        <Finding
          what={
            preview.kept
              ? `Today's retention keeps this snapshot: ${preview.reasons.join(", ")}.`
              : "Today's retention does not keep this snapshot; the next retention run removes it."
          }
          why={
            preview.kept
              ? "The slot is its place in that rule's window: the higher it is, the sooner it ages out."
              : "It is older than every rule's window and is not pinned."
          }
          lamp={healthLamp(preview.kept ? "healthy" : "degraded")}
          meta={<span className="mono">computed {relativeTime(preview.computedAt)}</span>}
        />
      ) : (
        <NoPreview detail={detail} />
      )}
      <PlanSection namespace={row.namespace} name={row.name} />
    </DrawerSection>
  );
}

/** Where it was copied from and to: the first section of the Details tab. */
export function LineageSection({ detail }: { detail: SnapshotDetailData }) {
  return (
    <DrawerSection title="Lineage" icon={GitBranch}>
      <LineageTrail
        lineage={detail.lineage}
        name={detail.row.name}
        namespace={detail.row.namespace}
      />
    </DrawerSection>
  );
}

/**
 * Why there is no verdict — narrowed to the reason that actually applies.
 *
 * `retentionPreview` is null in four different situations and none of them
 * means "we could not work it out" (the wire doc is explicit). Two of the four
 * are decidable from what the detail already carries: the phase, and whether
 * the snapshot names a policy at all. For the other two the plan endpoint
 * answers precisely, which is what the wire doc tells a reader to do.
 */
function NoPreview({ detail }: { detail: SnapshotDetailData }) {
  const { row } = detail;
  const hasPolicy = row.policy !== null && row.policy !== undefined && row.policy.length > 0;
  const lamp = healthLamp("unknown");

  if (!hasPolicy) {
    return (
      <Finding
        what="GFS retention does not evaluate this snapshot, because no SnapshotPolicy governs it."
        why="Retention rules live on a SnapshotPolicy, and this snapshot names none."
        fix="look at the repository's catalog settings, or set spec.policyRef"
        lamp={lamp}
      />
    );
  }

  const phase = snapshotPhaseLamp(row.phase).word;
  return (
    <Finding
      what={`No retention verdict is available for this snapshot, which is ${phase}.`}
      why="Only succeeded snapshots count toward retention, and a policy with no retention rules prunes nothing."
      fix="read the full retention plan below to see which case applies"
      lamp={lamp}
    />
  );
}

/**
 * The bucketed plan, and the several honest answers that are not failures.
 *
 * `GET …/retention` answers 422 for three different situations that are all
 * *explanations*, not errors: no governing policy, a snapshot the prune does
 * not evaluate, and a population too large to assemble into one plan. Each
 * carries a what / why / fix, so each renders as a `Finding` rather than as a
 * red error state — the matching is on the problem's kind by prefix, never on
 * the status (addenda item 24).
 */
function PlanSection({ namespace, name }: { namespace: string; name: string }) {
  // Read here, in a component mounted only while the Retention tab is open:
  // for a fan-out policy the plan is every child of the policy, and opening
  // the drawer must not pay for it.
  const plan = useSnapshotRetention(namespace, name);
  const read = readState(plan);
  if (read.state === "loading") {
    return <LoadingState what="the retention plan" rows={5} />;
  }
  if (read.state === "failed") {
    const { problem } = read;
    if (isNotPermitted(problem)) {
      return <NotPermittedState problem={problem} what="this snapshot's retention plan" />;
    }
    if (isExplanation(problem)) {
      return (
        <Finding
          what={problem.what}
          why={problem.why}
          fix={problem.fix}
          lamp={healthLamp("unknown")}
        />
      );
    }
    return (
      <ErrorState problem={problem} what="the retention plan" onRetry={() => void plan.refetch()} />
    );
  }
  return (
    <>
      {read.stale !== null ? (
        <StaleNotice stale={read.stale} onRetry={() => void plan.refetch()} />
      ) : null}
      <RetentionPreview plan={read.data} />
    </>
  );
}

/** The three 422s that explain rather than fail. */
function isExplanation(problem: Problem): boolean {
  const kind = problemKind(problem);
  return (
    kind === "no-retention-policy" || kind === "not-retention-governed" || kind === "plan-too-large"
  );
}

/**
 * What the run did. The phase, the size and how long it took are not
 * repeated here: the panel's title and the strip above the tabs carry them.
 */
function runFacts(detail: SnapshotDetailData, now: Date): Fact[] {
  const { row, stats } = detail;
  return [
    { term: "Origin", value: originLabel(row.origin) },
    {
      term: "Started",
      value: instant(row.startTime, now),
    },
    {
      term: "Finished",
      value: instant(row.endTime, now),
    },
    {
      term: "New bytes",
      value:
        stats?.bytesNew !== null && stats?.bytesNew !== undefined ? (
          humanBytes(stats.bytesNew)
        ) : (
          // Declared on the CRD and written by no controller — see `unwired.ts`.
          // A blank would read as "nothing new"; a 0 as perfect deduplication.
          <NotReported field="snapshotBytesNew" />
        ),
    },
    { term: "Files new", value: humanCount(stats?.filesNew) },
    { term: "Files modified", value: humanCount(stats?.filesModified) },
    { term: "Files unchanged", value: humanCount(stats?.filesUnchanged) },
    {
      term: "Files failed",
      value:
        stats?.filesFailed !== null && stats?.filesFailed !== undefined && stats.filesFailed > 0 ? (
          <span className="snapshot-table__failed">
            {humanCount(stats.filesFailed)} could not be read
          </span>
        ) : (
          humanCount(stats?.filesFailed ?? row.filesFailed)
        ),
    },
  ];
}

/**
 * Where the snapshot lives and what happens to it. Its policy is the
 * reference above the tabs ("Taken under"), not a second row here.
 */
function storageFacts(detail: SnapshotDetailData): Fact[] {
  const { row } = detail;
  return [
    { term: "Repository", value: mono(row.repository) },
    { term: "kopia manifest", value: mono(row.kopiaSnapshotId) },
    { term: "kopia identity", value: mono(row.identity) },
    // Only there when it differs, and then it is what a restore by identity takes.
    ...(row.recordedIdentity !== null && row.recordedIdentity !== undefined
      ? [{ term: "Recorded as", value: mono(row.recordedIdentity) }]
      : []),
    {
      term: "Pinned",
      value: row.pinned ? "yes — retention does not prune it" : "no — retention decides",
    },
    {
      term: "Deletion policy",
      value: deletionPolicyLabel(row.deletionPolicy),
    },
    {
      term: "Browsable",
      value: detail.browsable
        ? "yes"
        : (detail.browseBlocker ?? "no — the operator did not say why"),
    },
  ];
}

/** An identifier, or the empty cell. */
function mono(value: string | null | undefined): ReactNode {
  return value !== null && value !== undefined && value.length > 0 ? (
    <span className="mono">{value}</span>
  ) : (
    EMPTY_CELL
  );
}

/** An exact instant with its age beside it — retention buckets on these. */
function instant(at: string | null | undefined, now: Date): ReactNode {
  if (at === null || at === undefined || at.length === 0) {
    return EMPTY_CELL;
  }
  return (
    <time dateTime={at} className="mono">
      {formatTimestamp(at)} <span className="facts__age">({relativeTime(at, now)})</span>
    </time>
  );
}
