import { Link, createFileRoute } from "@tanstack/react-router";
import type { UseQueryResult } from "@tanstack/react-query";
import { Activity, Stethoscope } from "lucide-react";
import type { ReactNode } from "react";

import {
  useDoctor,
  useMaintenance,
  useOverview,
  usePolicies,
  useReplications,
  useRepositories,
  useRestores,
  useSchedules,
  useSnapshots,
  useStatus,
} from "../api/hooks";
import { narrowStatusReport } from "../api/statusReport";
import { EmptyState } from "../components/EmptyState";
import { ErrorState } from "../components/ErrorState";
import { LoadingState } from "../components/LoadingState";
import { ActivityList } from "../components/ActivityList";
import { activity } from "../components/activity";
import { AttentionList } from "../components/AttentionList";
import { attention } from "../components/attention";
import { OVERVIEW_DOCTOR_CHECKS, summarizeDoctor } from "../components/doctor";
import { countByHealth } from "../components/health";
import { type ReadState, type StaleRead, readState } from "../components/readState";
import { StaleNotice } from "../components/StaleNotice";
import { VerdictLine } from "../components/VerdictLine";
import { overviewVerdict, tallyPhrases } from "../components/verdict";
import { relativeTime } from "../util/format";
import { useCurrentNamespace } from "../util/namespace";

/**
 * Overview — the screen an operator opens first when they suspect something
 * is wrong, read top to bottom. One sentence answers "is my data safe?";
 * under it, one list of what needs someone — each object once, whichever read
 * noticed it, with the fix on its plate (`components/attention.ts`) — and
 * under that what has run lately, one line per run (`components/activity.ts`).
 * A healthy fleet is the verdict, one line saying nothing needs you, and the
 * runs.
 *
 * Three reads, each with its own loading / empty / error / not-permitted
 * state so one refused read does not blank the page:
 *
 * - `/repositories` for the health strip — the only place the typed `Health`
 *   lives, so the counts are the server's, not a phase table here.
 * - `/status` (`?namespace=` only, addenda item 12) for the CLI's own report:
 *   in-flight counts and the stalled objects. Its `report` is `unknown` on
 *   the wire by design and is narrowed defensively (addenda item 15).
 * - `/doctor` for the failing checks — the one source of `fix` text. It asks
 *   for `OVERVIEW_DOCTOR_CHECKS`, not the whole suite: this page is the one
 *   an operator opens most and it refetches on window focus, so it must not
 *   drag a dryRun admission create, a Secret read per credential reference
 *   and a cluster-wide Events list along with it.
 *
 * # A refresh that fails
 *
 * Every read here is polled, and a poll can fail over an answer already on
 * screen. Each is read through `readState`: a 503 keeps what it showed —
 * the rows, the runs, the verdict they add up to — under one line saying the
 * data is old; a 403 (or a 404) takes that read's data away at once, because
 * showing a caller rows they may no longer list would be a lie, not merely
 * old. So nothing below reads `query.data` directly.
 */
export const Route = createFileRoute("/")({
  component: Overview,
});

/** One of the page's reads: what it is called, and where it stands. */
interface PageRead<T> {
  /** What was being loaded, for its error state: "repositories". */
  what: string;
  /** How the verdict names it when it did not load: "the repositories". */
  named: string;
  state: ReadState<T>;
  /** The answer, when there is one the caller may still see. */
  data: T | undefined;
  stale: StaleRead | null;
  retry: () => void;
}

function pageRead<T>(query: UseQueryResult<T>, what: string, named = what): PageRead<T> {
  const state = readState(query);
  return {
    what,
    named,
    state,
    data: state.state === "ready" ? state.data : undefined,
    stale: state.state === "ready" ? state.stale : null,
    retry: () => void query.refetch(),
  };
}

function Overview() {
  const namespace = useCurrentNamespace();
  const overview = pageRead(useOverview(namespace), "the fleet overview");
  const repositories = pageRead(useRepositories(namespace), "repositories", "the repositories");
  const policies = pageRead(usePolicies(namespace), "policies", "the policies");
  const schedules = pageRead(useSchedules(namespace), "schedules", "the schedules");
  const maintenance = pageRead(useMaintenance(namespace), "maintenance");
  const status = pageRead(useStatus(namespace), "the status report");
  const doctor = pageRead(
    useDoctor({ namespace, checks: OVERVIEW_DOCTOR_CHECKS }),
    "the doctor report",
    "doctor",
  );
  const snapshots = pageRead(useSnapshots({ namespace, limit: RECENT_SNAPSHOTS }), "snapshots");
  const restores = pageRead(useRestores(namespace), "restores");
  const replications = pageRead(useReplications(namespace), "replications");
  // The failed snapshots the verdict counts may be older than the newest
  // twenty-five: they are asked for by phase, and only when there are any.
  const failedCounted = tallyPhrases(
    (overview.data?.kinds ?? []).filter((k) => k.kind === "snapshot"),
  ).failed.length;
  const failedSnapshots = pageRead(
    useSnapshots(
      { namespace, phase: "failed", limit: RECENT_SNAPSHOTS },
      { enabled: failedCounted > 0 },
    ),
    "failed snapshots",
  );

  const report = status.data !== undefined ? narrowStatusReport(status.data.report) : null;
  const now = status.data !== undefined ? new Date(status.data.now) : new Date();
  const search = namespace !== undefined ? { namespace } : {};
  const needs = attention({
    repositories: repositories.data,
    policies: policies.data,
    schedules: schedules.data,
    maintenance: maintenance.data,
    replications: replications.data,
    stalled: report?.stalled,
    checks: doctor.data?.checks,
    snapshots: failedSnapshots.data?.items,
    restores: restores.data,
    overview: overview.data,
    now,
  });
  const needing =
    needs.items.length + needs.checks.length + needs.unlisted.length + needs.unplaced.length;

  // The verdict is these seven, in the order it names one that did not load.
  const judged: readonly PageRead<unknown>[] = [
    repositories,
    status,
    doctor,
    overview,
    policies,
    schedules,
    maintenance,
  ];
  const unavailable = judged.filter((r) => r.state.state === "failed").map((r) => r.named);
  const pending = judged.some((r) => r.state.state === "loading");
  const verdict =
    pending && unavailable.length === 0
      ? null
      : overviewVerdict({
          repositories: countByHealth(repositories.data ?? []),
          stalled: report?.stalled.length ?? 0,
          doctor: summarizeDoctor(doctor.data?.checks ?? []),
          unavailable,
          tallies: overview.data?.kinds,
          windowHours: overview.data?.snapshotWindowHours,
        });
  const ran: readonly PageRead<unknown>[] = [snapshots, restores, replications, maintenance];

  return (
    <div className="page">
      <VerdictLine
        verdict={verdict}
        asOf={status.data !== undefined ? relativeTime(status.data.now, new Date()) : undefined}
      />

      <Section
        title="Needs attention"
        count={needing}
        note={
          <Link to="/doctor" search={search}>
            full doctor report
          </Link>
        }
      >
        <Stale reads={[...judged, restores, failedSnapshots]} />
        {status.state.state === "loading" || doctor.state.state === "loading" ? (
          <LoadingState what="what needs attention" rows={2} />
        ) : (
          <AttentionList attention={needs} namespace={namespace} now={now} />
        )}
        <Refused
          reads={[repositories, policies, schedules, maintenance, status, doctor, overview]}
        />
        {
          // Every read must have answered: a refused read is not pending, and
          // "none" from a read that did not load is not "none failing".
          judged.every((r) => r.state.state === "ready") && needing === 0 ? (
            <EmptyState title="Nothing needs you" icon={Stethoscope}>
              No repository, policy, schedule or maintenance is failing, nothing is stalled, and the
              doctor checks found nothing to fix.
            </EmptyState>
          ) : null
        }
      </Section>

      <Section title="Recent activity">
        <Stale reads={ran} />
        {ran.every((r) => r.state.state === "loading") ? (
          <LoadingState what="recent activity" rows={4} />
        ) : (
          <RecentActivity
            now={now}
            items={activity({
              snapshots: snapshots.data?.items,
              restores: restores.data,
              replications: replications.data,
              maintenance: maintenance.data,
            })}
            reads={ran}
          />
        )}
      </Section>

      {report !== null && report.notes.length > 0 ? (
        <div className="page__prose" role="note" aria-label="Not shown">
          {report.notes.map((note) => (
            <p key={note}>Not shown: {note}</p>
          ))}
        </div>
      ) : null}
      {report !== null && !report.complete ? (
        <p className="page__prose">
          kopiur-ui could not read part of the status report; the rest is shown. The console and
          server may be different releases. <span className="mono">kubectl kopiur status</span>{" "}
          prints the full report.
        </p>
      ) : null}
    </div>
  );
}

/**
 * One line for every read in a section that could not be refreshed: the
 * oldest answer still on screen dates it, and Retry asks for all of them
 * again. One line, not one per read — when the backend is away every poll
 * fails together, and seven identical notices would bury the data they are
 * about.
 */
function Stale({ reads }: { reads: readonly PageRead<unknown>[] }) {
  const stale = reads.filter((r) => r.stale !== null);
  const oldest = stale
    .map((r) => r.stale)
    .filter((s): s is StaleRead => s !== null)
    .sort((a, b) => a.at - b.at)[0];
  if (oldest === undefined) return null;
  return (
    <StaleNotice
      stale={oldest}
      onRetry={() => {
        for (const read of stale) read.retry();
      }}
    />
  );
}

/** Each read that has nothing to show for itself, named where its rows would be. */
function Refused({ reads }: { reads: readonly PageRead<unknown>[] }) {
  return (
    <>
      {reads.map((read) =>
        read.state.state === "failed" ? (
          <ErrorState
            key={read.what}
            problem={read.state.problem}
            what={read.what}
            onRetry={read.retry}
          />
        ) : null,
      )}
    </>
  );
}

interface SectionProps {
  title: string;
  /** How many rows are under the heading; shown beside it when there are any. */
  count?: number | undefined;
  note?: ReactNode;
  children: ReactNode;
}

function Section({ title, count, note, children }: SectionProps) {
  return (
    <section className="page__section" aria-label={title}>
      <div className="page__section-head">
        <h2>
          <span>{title}</span>
          {count !== undefined && count > 0 ? (
            <span className="page__section-count" aria-hidden="true">
              {count}
            </span>
          ) : null}
        </h2>
        {note !== undefined && note !== null ? (
          <span className="page__section-note">{note}</span>
        ) : null}
      </div>
      {children}
    </section>
  );
}

/** The newest snapshots the timeline reads; the snapshot list pages the rest. */
const RECENT_SNAPSHOTS = 25;

/**
 * Every run, newest first, from four reads. Each read keeps its own state: a
 * refused one is named where its runs would be, never silently missing from
 * a timeline that would then look complete.
 */
function RecentActivity({
  now,
  items,
  reads,
}: {
  now: Date;
  items: ReturnType<typeof activity>;
  reads: readonly PageRead<unknown>[];
}) {
  return (
    <>
      {items.length > 0 ? <ActivityList items={items} now={now} /> : null}
      <Refused reads={reads} />
      {reads.every((r) => r.state.state === "ready") && items.length === 0 ? (
        <EmptyState title="No runs yet" icon={Activity}>
          Nothing in this scope has run yet: no snapshot, restore, replication or maintenance.
        </EmptyState>
      ) : null}
    </>
  );
}
