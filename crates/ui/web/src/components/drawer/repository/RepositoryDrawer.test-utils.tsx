/**
 * Shared fixtures for the Repository drawer tests: a reported and a cluster
 * detail, a receipt, capability and request-body helpers, and the drawer
 * locators.
 */

import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import type { ActionReceipt, Capabilities, RepositoryDetail } from "../../../api/types";
import { calledPaths, fetchMock, jsonResponse, ME } from "../../../test-utils";

export const detail: RepositoryDetail = {
  summary: {
    kind: "Repository",
    kindPath: "repository",
    name: "nas",
    namespace: "media",
    phase: "degraded",
    health: "degraded",
    backend: "S3",
    mode: "ReadWrite",
    access: "hostsWebUi",
    suspended: false,
    snapshotCount: 412,
    totalSizeBytes: 987654321,
    indexBlobCount: 17,
    lastObservedAt: null,
    serverEndpoint: "https://kopia.internal:51515",
    admits: null,
  },
  identityCluster: "east",
  catalog: {
    discoveredBackupCount: 12,
    foreignSnapshotCount: 3,
    lastRefreshAt: "2026-09-08T01:00:00Z",
  },
  health: {
    lastProbeAt: "2026-09-08T05:00:00Z",
    lastHealthyAt: "2026-09-07T05:00:00Z",
    consecutiveProbeFailures: 4,
  },
  server: { endpoint: "https://kopia.internal:51515", readOnly: false, authMode: "repository" },
  seed: {
    mode: "Clone",
    source: "ClusterRepository/shared",
    seededAt: "2026-08-01T00:00:00Z",
    snapshotsCopied: 90,
  },
  maintenance: {
    readinessMode: "reconciled",
    namespace: "media",
    name: "nas-maintenance",
    repository: "Repository/media/nas",
    owner: "Repository/media/nas",
    managedByRepository: true,
    quick: {
      lastRunAt: "2026-09-08T04:00:00Z",
      nextScheduledAt: null,
      consecutiveFailures: 0,
      lastContentReclaimedBytes: null,
    },
    full: {
      lastRunAt: "2026-09-01T04:00:00Z",
      nextScheduledAt: null,
      consecutiveFailures: 2,
      lastContentReclaimedBytes: 1048576,
    },
    manualRun: null,
  },
  gates: [
    {
      condition: "MoverPermitted",
      reason: "PrivilegedMoverNotPermitted",
      severity: "error",
      message: "namespace media has not opted in to privileged movers",
    },
  ],
  conditions: [
    {
      type: "Ready",
      status: "False",
      reason: "ProbeFailing",
      message: "the backend refused four consecutive probes",
      lastTransitionTime: "2026-09-08T05:00:00Z",
    },
  ],
  policies: [{ namespace: "media", name: "nightly" }],
  schedules: [],
  replicationsOut: [{ kind: "snapshotReplication", namespace: "media", name: "offsite" }],
  replicationsIn: [],
  sessions: [
    {
      namespace: "media",
      job: "kopiur-browse-nas-abc",
      pod: null,
      reused: true,
      expiresAt: "2026-09-08T07:00:00Z",
      downloadMaxBytes: 1000,
      manifestMaxBytes: 100,
    },
  ],
};

export const clusterDetail: RepositoryDetail = {
  ...detail,
  summary: {
    ...detail.summary,
    kind: "ClusterRepository",
    kindPath: "cluster-repository",
    name: "shared",
    namespace: null,
    admits: "all",
  },
  maintenance: null,
  gates: [],
  sessions: [],
};

export const receipt: ActionReceipt = {
  kind: "Repository",
  created: [],
  requestedAt: "2026-09-08T06:00:00Z",
  note: "Repository/media/nas in namespace media is now suspended",
};

/** `/me` answering with only these flags true. */
export function meWith(allowed: Partial<Capabilities>) {
  return jsonResponse({
    ...ME,
    can: Object.fromEntries(
      Object.keys(ME.can).map((key) => [key, allowed[key as keyof Capabilities] ?? false]),
    ),
  });
}

/** The JSON body the SPA sent to `path`. */
export function sentBody(path: string): unknown {
  const call = fetchMock.mock.calls.find(([input]) => input === path);
  if (call === undefined) {
    throw new Error(`no request to ${path}; sent ${calledPaths().join(", ")}`);
  }
  const body = call[1]?.body;
  if (typeof body !== "string") {
    throw new Error(`request to ${path} carried no JSON body`);
  }
  return JSON.parse(body) as unknown;
}

/** A page with nothing of its own to confuse with the drawer's. */
export const NAS = "/doctor?inspect=repository/media/nas";
export const SHARED = "/doctor?inspect=cluster-repository/shared";

export async function drawer() {
  return screen.findByRole("dialog");
}

export async function openTab(name: string) {
  const panel = await drawer();
  await userEvent.click(await within(panel).findByRole("tab", { name: new RegExp(`^${name}`) }));
  return within(panel).getByRole("tabpanel");
}

/** The drawer's action bar, once the detail has loaded. */
export async function foot() {
  const panel = await drawer();
  return waitFor(() => {
    const f = panel.querySelector<HTMLElement>(".side-panel__foot");
    if (f === null) throw new Error("no action bar yet");
    return f;
  });
}
