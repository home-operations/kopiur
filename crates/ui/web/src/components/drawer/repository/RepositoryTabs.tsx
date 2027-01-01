import {
  Database,
  FolderSearch,
  HeartPulse,
  KeyRound,
  Server,
  Sprout,
  TerminalSquare,
} from "lucide-react";

import type {
  CatalogView,
  MaintenanceRow,
  RepositoryAccessView,
  RepositoryDetail,
  RunStatusView,
} from "../../../api/types";
import { EMPTY_CELL, humanBytes, humanCount, relativeTime } from "../../../util/format";
import { admitsText } from "../../admits";
import { type Fact, Facts } from "../../Facts";
import { NotReported } from "../../NotReported";
import {
  accessLabel,
  catalogCoverageNote,
  kopiaServer,
  readAccess,
  storageFact,
} from "../../repository";
import { LastObserved } from "../../RepositoryTable";
import { ValueOrAbsence } from "../../StatStrip";
import { DrawerSection, Instant } from "../DrawerSection";
import { StopSession } from "./StopSession";

/** What it stores and how it is reached, then what a scan and the probe last found. */
export function OverviewTab({ detail, now }: { detail: RepositoryDetail; now: Date }) {
  return (
    <>
      <StorageSections detail={detail} now={now} />
      <CatalogSections detail={detail} now={now} />
    </>
  );
}

/** A value of `spec.backend.kopiaServer`, which the server leaves out when kopia would refuse it. */
function FromSpec({ value }: { value: string | null | undefined }) {
  return value === null || value === undefined ? (
    "malformed, see Conditions under Details"
  ) : (
    <span className="mono">{value}</span>
  );
}

/** What the Access section adds while no web UI has reported itself. */
function directNote(view: RepositoryAccessView): string | null {
  const access = readAccess(view);
  switch (access.kind) {
    case "direct":
      return "Movers open the storage directly.";
    case "hostsWebUi":
      return "The web UI is not running yet. Movers open the storage directly.";
    case "kopiaServer":
    case "unknown":
      return null;
  }
}

function StorageSections({ detail, now }: { detail: RepositoryDetail; now: Date }) {
  const { summary } = detail;
  const server = kopiaServer(summary.access);
  const accessNote = directNote(summary.access);
  return (
    <>
      <DrawerSection title="Storage" icon={Database}>
        <Facts
          label="Storage"
          facts={[
            { term: "Backend", value: summary.backend ?? EMPTY_CELL },
            { term: "Mode", value: summary.mode },
            { term: "Snapshots", value: humanCount(summary.snapshotCount) },
            {
              term: "Size",
              value: (
                <ValueOrAbsence
                  value={storageFact(summary.access, humanBytes(summary.totalSizeBytes))}
                />
              ),
            },
            {
              term: "Index blobs",
              value: (
                <ValueOrAbsence
                  value={storageFact(summary.access, humanCount(summary.indexBlobCount))}
                />
              ),
            },
            {
              term: "Last observed",
              value: <LastObserved at={summary.lastObservedAt} now={now} />,
            },
            ...(summary.admits !== null && summary.admits !== undefined
              ? [{ term: "Namespaces", value: admitsText(summary.admits) }]
              : []),
            ...(detail.identityCluster !== null && detail.identityCluster !== undefined
              ? [
                  {
                    term: "Identity cluster",
                    value: <span className="mono">{detail.identityCluster}</span>,
                  },
                ]
              : []),
          ]}
        />
        {server !== null ? (
          <p className="page__section-note">
            Kopiur cannot see how much storage the repository uses: only the kopia server opens it.
            The snapshots counted here are the ones the server shows this login.
          </p>
        ) : null}
      </DrawerSection>

      <DrawerSection title="Access" icon={Server}>
        <Facts
          label="Access"
          facts={[
            { term: "Reached", value: accessLabel(summary.access) },
            ...(server !== null
              ? [
                  { term: "Server", value: <FromSpec value={server.url} /> },
                  { term: "Login", value: <FromSpec value={server.login} /> },
                ]
              : []),
            ...(detail.server !== null && detail.server !== undefined
              ? [
                  {
                    term: "Endpoint",
                    value: <span className="mono">{detail.server.endpoint ?? EMPTY_CELL}</span>,
                  },
                  {
                    term: "Writes",
                    value:
                      detail.server.readOnly === null || detail.server.readOnly === undefined
                        ? EMPTY_CELL
                        : detail.server.readOnly
                          ? "Refused — the server is read-only"
                          : "Accepted",
                  },
                  { term: "Auth", value: detail.server.authMode ?? EMPTY_CELL },
                ]
              : []),
          ]}
        />
        {accessNote !== null && (detail.server === null || detail.server === undefined) ? (
          <p className="page__section-note">{accessNote}</p>
        ) : null}
      </DrawerSection>

      {detail.seed !== null && detail.seed !== undefined ? (
        <DrawerSection title="Seed" icon={Sprout}>
          <Facts
            label="Seed"
            facts={[
              { term: "Mode", value: detail.seed.mode ?? EMPTY_CELL },
              {
                term: "Seeded from",
                value: <span className="mono">{detail.seed.source ?? EMPTY_CELL}</span>,
              },
              { term: "Completed", value: <Instant at={detail.seed.seededAt} now={now} /> },
              { term: "Snapshots copied", value: humanCount(detail.seed.snapshotsCopied) },
            ]}
          />
        </DrawerSection>
      ) : null}
    </>
  );
}

/** The discovered count, qualified when the scan saw only part of the repository. */
function discoveredWithCoverage(catalog: CatalogView, access: RepositoryAccessView): string {
  const base = humanCount(catalog.discoveredBackupCount);
  const note = catalogCoverageNote(catalog.coverage, access);
  return note === null || base === EMPTY_CELL ? base : `${base} (${note})`;
}

function CatalogSections({ detail, now }: { detail: RepositoryDetail; now: Date }) {
  return (
    <>
      <DrawerSection title="Catalog" icon={FolderSearch}>
        {detail.catalog === null || detail.catalog === undefined ? (
          <p className="page__section-note">No catalog scan has been recorded.</p>
        ) : (
          <Facts
            label="Catalog"
            facts={[
              {
                term: "Discovered backups",
                value: discoveredWithCoverage(detail.catalog, detail.summary.access),
              },
              { term: "Foreign snapshots", value: humanCount(detail.catalog.foreignSnapshotCount) },
              { term: "Last scan", value: <Instant at={detail.catalog.lastRefreshAt} now={now} /> },
            ]}
          />
        )}
      </DrawerSection>

      <DrawerSection title="Health probe" icon={HeartPulse}>
        {detail.health === null || detail.health === undefined ? (
          <p className="page__section-note">No probe result has been recorded.</p>
        ) : (
          <Facts
            label="Health probe"
            facts={[
              { term: "Last probe", value: <Instant at={detail.health.lastProbeAt} now={now} /> },
              {
                term: "Last healthy",
                value: <Instant at={detail.health.lastHealthyAt} now={now} />,
              },
              {
                term: "Failures since success",
                value: humanCount(detail.health.consecutiveProbeFailures),
              },
            ]}
          />
        )}
      </DrawerSection>
    </>
  );
}

/**
 * How many browse sessions hold the repository open, said in the drawer's
 * head: each is a pod with the repository's credentials mounted, so it is
 * something to notice on opening the drawer, not to find behind a tab. The
 * sessions themselves, and the button that stops each, are under Details.
 */
export function SessionsNote({ count }: { count: number }) {
  if (count === 0) return null;
  return (
    <p className="drawer__note" role="note" aria-label="Browse sessions">
      <KeyRound size={14} strokeWidth={2} aria-hidden="true" />
      <span>
        {count === 1 ? "1 browse session is" : `${String(count)} browse sessions are`} running with
        this repository&apos;s credentials mounted. Stop {count === 1 ? "it" : "them"} under
        Details.
      </span>
    </p>
  );
}

/** Who is browsing it: the first section of the Details tab. */
export function SessionsSection({ detail, now }: { detail: RepositoryDetail; now: Date }) {
  const { summary } = detail;
  return (
    <DrawerSection title="Browse sessions" icon={TerminalSquare}>
      {detail.sessions.length === 0 ? (
        <p className="page__section-note">No browse session is running.</p>
      ) : (
        <ul className="ref-list ref-list--stacked" aria-label="Browse sessions">
          {detail.sessions.map((session) => (
            <li key={`${session.namespace}/${session.job}`}>
              <span className="label-strip">
                <span className="label-strip__kind">{session.namespace}</span>
                <span className="label-strip__name">{session.job}</span>
              </span>
              <span className="page__section-note">
                {session.expiresAt !== null && session.expiresAt !== undefined
                  ? `reaped ${relativeTime(session.expiresAt, now)}`
                  : "no expiry reported"}
              </span>
              <StopSession
                session={session}
                kindPath={summary.kindPath}
                name={summary.name}
                namespace={summary.namespace ?? undefined}
              />
            </li>
          ))}
        </ul>
      )}
    </DrawerSection>
  );
}

export function MaintenanceCoverage({
  maintenance,
  access,
  now,
}: {
  maintenance: MaintenanceRow | null | undefined;
  access: RepositoryAccessView;
  now: Date;
}) {
  const facts =
    maintenance !== null && maintenance !== undefined ? (
      <MaintenanceFacts maintenance={maintenance} now={now} />
    ) : null;
  switch (readAccess(access).kind) {
    case "direct":
    case "hostsWebUi":
      return (
        facts ?? (
          <p className="page__section-note">
            No Maintenance resource governs this repository, so it grows without bound. Check that{" "}
            <span className="mono">spec.maintenance</span> is not disabled.
          </p>
        )
      );
    case "kopiaServer":
      return (
        <>
          <p className="page__section-note">
            The kopia server&apos;s owner runs maintenance. Kopiur never does for this repository,
            and cannot see when it last ran.
          </p>
          {facts}
        </>
      );
    case "unknown":
      return (
        facts ?? (
          <p className="page__section-note">No Maintenance resource governs this repository.</p>
        )
      );
  }
}

function MaintenanceFacts({ maintenance, now }: { maintenance: MaintenanceRow; now: Date }) {
  const manual = maintenance.manualRun;
  return (
    <Facts
      label="Maintenance"
      facts={[
        {
          term: "Resource",
          value: (
            <span className="mono">
              {maintenance.namespace}/{maintenance.name}
            </span>
          ),
        },
        {
          term: "Authored by",
          value: maintenance.managedByRepository
            ? "the operator, from the repository's spec.maintenance"
            : "a user",
        },
        ...trackFacts("Quick", maintenance.quick, now, "maintenanceQuickNextRun"),
        ...trackFacts("Full", maintenance.full, now, "maintenanceFullNextRun"),
        ...(manual !== null && manual !== undefined
          ? [
              {
                term: "Manual run",
                value: `${manual.mode ?? "run"} ${manual.phase ?? "requested"}${
                  manual.requestedAt !== null && manual.requestedAt !== undefined
                    ? `, asked for ${relativeTime(manual.requestedAt, now)}`
                    : ""
                }`,
              },
            ]
          : []),
      ]}
    />
  );
}

/** One maintenance track's facts. */
function trackFacts(
  label: string,
  track: RunStatusView,
  now: Date,
  nextField: "maintenanceQuickNextRun" | "maintenanceFullNextRun",
): Fact[] {
  return [
    { term: `${label} last run`, value: <Instant at={track.lastRunAt} now={now} /> },
    {
      term: `${label} next run`,
      value:
        track.nextScheduledAt !== null && track.nextScheduledAt !== undefined ? (
          <Instant at={track.nextScheduledAt} now={now} />
        ) : (
          // Never written by any controller — see `unwired.tsx`.
          <NotReported field={nextField} />
        ),
    },
    { term: `${label} failures since success`, value: String(track.consecutiveFailures) },
    ...(track.lastContentReclaimedBytes !== null && track.lastContentReclaimedBytes !== undefined
      ? [{ term: `${label} reclaimed`, value: humanBytes(track.lastContentReclaimedBytes) }]
      : []),
  ];
}
