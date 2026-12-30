/**
 * Shared fixtures for the Overview route tests: repositories, the status and
 * doctor reports, the fleet overview, and a fetch mock that keeps the reads a
 * test does not care about quiet.
 */

import type {
  DoctorReportView,
  MaintenanceRow,
  OverviewView,
  PolicyRow,
  Problem,
  RepositorySummary,
  StatusOverview,
} from "../api/types";
import { jsonResponse } from "../test-utils";

export const NOW = "2026-09-08T12:00:00Z";

export const repo = (
  name: string,
  health: RepositorySummary["health"],
  over: Partial<RepositorySummary> = {},
): RepositorySummary => ({
  kind: "Repository",
  kindPath: "repository",
  name,
  namespace: "media",
  health,
  mode: "ReadWrite",
  serverBacked: false,
  suspended: false,
  ...over,
});

export const repositories: RepositorySummary[] = [
  repo("nas", "healthy"),
  repo("offsite", "healthy"),
  repo("cold", "failed"),
  repo("lab", "suspended", { suspended: true }),
];

export const status: StatusOverview = {
  now: NOW,
  report: {
    repositories: [
      { kind: "Repository", name: "nas", namespace: "media", phase: "Ready", suspended: false },
      {
        kind: "Repository",
        name: "cold",
        namespace: "media",
        phase: "Failed",
        suspended: false,
        problem: "password Secret cold-pw not found",
      },
    ],
    policies: [{ name: "nightly", namespace: "media", repository: "Repository/nas" }],
    schedules: [],
    snapshotReplications: [],
    inFlight: { snapshots: 2, restores: 1 },
    stalled: [
      {
        kind: "Snapshot",
        object: "media/nightly-1",
        message: "MoverPermitted=False: namespace media has not opted in to privileged movers",
      },
    ],
  },
};

export const doctor: DoctorReportView = {
  ranAt: NOW,
  exitCode: 1,
  checks: [
    {
      check: "crds-installed",
      scope: "installation",
      title: "CRDs installed",
      outcome: "Pass",
      objects: [],
      otherObjects: [],
      denied: [],
    },
    {
      check: "no-stuck-work",
      scope: "namespace",
      title: "no blocked or stuck work",
      outcome: "Fail",
      what: "Snapshot media/nightly-1 is parked on MoverPermitted=False",
      why: "namespace media has not opted in to privileged movers",
      fix: "run the command in the condition message above",
      objects: [
        {
          kind: "snapshot",
          namespace: "media",
          name: "nightly-1",
          failing: true,
          message:
            "blocked on MoverPermitted=False: namespace media has not opted in. Fix: annotate namespace media with kopiur.home-operations.com/allow-privileged-mover=true",
          fix: "run the command in the condition message above",
        },
      ],
      otherObjects: [],
      denied: [],
    },
    {
      check: "recent-warnings",
      objects: [],
      otherObjects: [],
      denied: [],
      scope: "namespace",
      title: "recent warning events",
      outcome: "Warn",
      what: "3 Warning events in the last hour",
    },
  ],
};

export const allGood: DoctorReportView = {
  ranAt: NOW,
  exitCode: 0,
  checks: [
    {
      check: "crds-installed",
      scope: "installation",
      title: "CRDs installed",
      outcome: "Pass",
      objects: [],
      otherObjects: [],
      denied: [],
    },
  ],
};

/** The fleet by kind for {@link repositories}: one failed repository, one failed snapshot. */
export const overview: OverviewView = {
  snapshotWindowHours: 24,
  generatedAt: NOW,
  kinds: [
    {
      kind: "repository",
      total: 4,
      byHealth: [
        { health: "failed", count: 1 },
        { health: "suspended", count: 1 },
        { health: "healthy", count: 2 },
      ],
      notVisible: 0,
      refused: false,
    },
    { kind: "clusterRepository", total: 0, byHealth: [], notVisible: 0, refused: false },
    {
      kind: "maintenance",
      total: 1,
      byHealth: [{ health: "failed", count: 1 }],
      notVisible: 0,
      refused: false,
    },
    {
      kind: "snapshotPolicy",
      total: 1,
      byHealth: [{ health: "healthy", count: 1 }],
      notVisible: 0,
      refused: false,
    },
    { kind: "snapshotSchedule", total: 0, byHealth: [], notVisible: 0, refused: false },
    {
      kind: "snapshot",
      total: 3,
      byHealth: [
        { health: "failed", count: 1 },
        { health: "healthy", count: 2 },
      ],
      notVisible: 0,
      refused: false,
    },
    { kind: "restore", total: 0, byHealth: [], notVisible: 0, refused: false },
    { kind: "repositoryReplication", total: 0, byHealth: [], notVisible: 0, refused: false },
    { kind: "snapshotReplication", total: 0, byHealth: [], notVisible: 0, refused: false },
  ],
};

export const emptyOverview: OverviewView = {
  ...overview,
  kinds: overview.kinds.map((k) => ({ ...k, total: 0, byHealth: [] })),
};

export const failingMaintenance: MaintenanceRow = {
  readinessMode: "reconciled",
  namespace: "media",
  name: "cold",
  repository: "Repository/media/cold",
  managedByRepository: true,
  quick: { lastRunAt: "2026-09-08T06:00:00Z", consecutiveFailures: 2 },
  full: { lastRunAt: "2026-09-07T03:00:00Z", consecutiveFailures: 0 },
};

/** A policy with nothing to say for itself, typed so a new wire field cannot be forgotten. */
export const quietPolicy: PolicyRow = {
  readinessMode: "reconciled",
  namespace: "media",
  name: "nightly",
  repositories: ["Repository/media/nas"],
  missingRepositories: [],
  notVisibleRepositories: [],
  health: "healthy",
  multiRepo: false,
  suspended: false,
  lastSuccessfulSnapshot: NOW,
  lastVerified: NOW,
};

/** The body of a refresh that failed: a 503 keeps the data on screen, a 403 takes it away. */
export function refreshProblem(status: number): Problem {
  return {
    type: status === 403 ? "urn:kopiur:problem:forbidden" : "urn:kopiur:problem:unavailable",
    title: status === 403 ? "Forbidden" : "Unavailable",
    status,
    detail: "The apiserver did not answer.",
    what: status === 403 ? "You may not list this here." : "The apiserver did not answer.",
    why: "It may be restarting.",
    fix: "wait a moment and retry",
  };
}

/** The reads the overview makes besides the three each test sets: quiet unless overridden. */
export function calm(over: Record<string, Response | ((url: URL) => Response)> = {}) {
  return {
    "/api/v1/overview": jsonResponse(overview),
    "/api/v1/policies": jsonResponse([quietPolicy]),
    "/api/v1/schedules": jsonResponse([]),
    "/api/v1/maintenance": jsonResponse([]),
    "/api/v1/snapshots": jsonResponse({ items: [], total: 0, offset: 0, limit: 25 }),
    "/api/v1/restores": jsonResponse([]),
    "/api/v1/replications": jsonResponse({ repository: [], snapshot: [] }),
    ...over,
  };
}
