/**
 * Shared fixtures for the Browse route tests: the snapshot under browse and its
 * API paths, session/listing/problem builders, and a per-method fetch mock
 * for the browse endpoints.
 */

import { screen } from "@testing-library/react";

import type {
  DirEntryView,
  DirListing,
  Me,
  Page,
  Problem,
  SessionInfo,
  SnapshotDetail,
  SnapshotRow,
} from "../api/types";
import { ME, fetchMock, jsonResponse, problemResponse } from "../test-utils";

export const MIB = 1024 * 1024;
export const ROUTE = "/browse?snapshot=media%2Fnightly-1";
export const DETAIL_PATH = "/api/v1/snapshots/media/nightly-1";
export const LIST_PATH = "/api/v1/snapshots";
export const SESSION_PATH = "/api/v1/snapshots/media/nightly-1/session";
export const TREE_PATH = "/api/v1/snapshots/media/nightly-1/tree";
export const FILE_PATH = "/api/v1/snapshots/media/nightly-1/file";

/**
 * A deadline `n` whole minutes out, landing mid-minute.
 *
 * The half-minute is what makes the assertion deterministic: the label floors
 * the remaining seconds into minutes, so a fixture built at module load and
 * read a few seconds later would otherwise slip from `in 27m` to `in 26m`
 * whenever the suite ran under load. Called from inside the test that reads
 * the label, so the slack is measured from the render and not from import.
 */
export function expiringIn(minutes: number): string {
  return new Date(Date.now() + minutes * 60_000 + 30_000).toISOString();
}

export const SESSION: SessionInfo = {
  namespace: "media",
  job: "kopiur-browse-nas",
  pod: "kopiur-browse-nas-abcde",
  reused: true,
  expiresAt: expiringIn(27),
  downloadMaxBytes: 100 * MIB,
  manifestMaxBytes: 32 * MIB,
};

export const ENTRIES: DirEntryView[] = [
  { name: "log", kind: "dir", size: 40960, mtime: "2026-06-10T09:00:00Z", mode: "drwxr-xr-x" },
  { name: "app.log", kind: "file", size: 2048, mtime: "2026-06-11T08:15:00Z", mode: "-rw-r--r--" },
  { name: "core.img", kind: "file", size: 512 * MIB, mtime: null, mode: "-rw-------" },
];

export function listing(over: Partial<DirListing> = {}): DirListing {
  return {
    path: "",
    entries: ENTRIES,
    total: ENTRIES.length,
    offset: 0,
    limit: 500,
    session: SESSION,
    ...over,
  };
}

/** A kopiur problem, as `crates/ui/src/api/problem.rs` writes one. */
export function kopiurProblem(kind: string, status: number, what = `a ${kind} answer`): Problem {
  return {
    type: `urn:kopiur:problem:${kind}`,
    title: kind,
    status,
    detail: what,
    what,
    why: `why ${kind} happened`,
    fix: `how to fix ${kind}`,
    instance: null,
    kubeReason: null,
  };
}

/** The one answer both statuses carry — 404 from `…/session`, 409 from `…/tree`. */
export function sessionRequired(status: number): Problem {
  return kopiurProblem(
    "session-required",
    status,
    "No browse session is running for media/nightly-1.",
  );
}

export function row(over: Partial<SnapshotRow> = {}): SnapshotRow {
  return {
    namespace: "media",
    name: "nightly-1",
    phase: "succeeded",
    origin: "scheduled",
    policy: "nightly",
    repository: "nas",
    kopiaSnapshotId: "k9f2",
    identity: "kopiur@media:/data",
    startTime: "2026-09-09T01:00:00Z",
    endTime: "2026-09-09T01:04:00Z",
    sizeBytes: 4 * MIB,
    bytesNew: null,
    filesTotal: 3,
    filesFailed: null,
    pinned: false,
    deletionPolicy: "Delete",
    copiedFrom: null,
    ...over,
  };
}

export function detail(over: Partial<SnapshotDetail> = {}): SnapshotDetail {
  return {
    row: row(),
    stats: null,
    durationSeconds: 240,
    sources: ["/data"],
    lineage: { copiedFromRepository: null, sourceManifestId: null, copies: [] },
    retentionPreview: null,
    failure: null,
    logTail: [],
    conditions: [],
    gates: [],
    browsable: true,
    browseBlocker: null,
    ...over,
  };
}

export function page(items: SnapshotRow[]): Page<SnapshotRow> {
  return { items, total: items.length, offset: 0, limit: 200 };
}

export type Method = "GET" | "POST" | "DELETE";
export type Reply = () => Response;

/**
 * A fetch mock that can tell the three `…/session` methods apart, which
 * `mockApi` deliberately cannot — this screen is the only one whose GET,
 * POST and DELETE all land on one path.
 *
 * An unrouted `…/session` GET defaults to the 404 `session-required` the
 * server actually sends when none is running, so the common case needs no
 * setup at all.
 */
export function mockBrowse(routes: {
  session?: Partial<Record<Method, Reply>>;
  tree?: (url: URL) => Response;
  detail?: () => Response;
  list?: (url: URL) => Response;
  /** `…/file`, asked only to learn why a download did not start. */
  file?: (url: URL) => Response;
  me?: Me;
}): void {
  fetchMock.resetMocks();
  fetchMock.mockResponse((request) => {
    const url = new URL(request.url, "http://localhost");
    const method = request.method.toUpperCase() as Method;
    if (url.pathname === "/api/v1/me") {
      return Promise.resolve(jsonResponse(routes.me ?? ME));
    }
    if (url.pathname === SESSION_PATH) {
      const reply = routes.session?.[method];
      return Promise.resolve(reply === undefined ? problemResponse(sessionRequired(404)) : reply());
    }
    if (url.pathname === DETAIL_PATH) {
      return Promise.resolve(
        routes.detail === undefined ? jsonResponse(detail()) : routes.detail(),
      );
    }
    if (url.pathname === LIST_PATH) {
      return Promise.resolve(
        routes.list === undefined ? jsonResponse(page([row()])) : routes.list(url),
      );
    }
    if (url.pathname === FILE_PATH && routes.file !== undefined) {
      return Promise.resolve(routes.file(url));
    }
    if (url.pathname === TREE_PATH) {
      return Promise.resolve(
        routes.tree === undefined ? jsonResponse(listing()) : routes.tree(url),
      );
    }
    return Promise.resolve(
      new Response(`no mock for ${method} ${url.pathname}`, {
        status: 404,
        headers: { "content-type": "text/plain" },
      }),
    );
  });
}

/** A session that is running; `…/tree` then serves whatever the test set. */
export function running(): Partial<Record<Method, Reply>> {
  return { GET: () => jsonResponse(SESSION) };
}

export function table(name = "Entries in the snapshot") {
  return screen.findByRole("table", { name });
}
