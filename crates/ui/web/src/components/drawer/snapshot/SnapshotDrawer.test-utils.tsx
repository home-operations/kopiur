/**
 * Shared fixtures for the Snapshot drawer tests: row, detail and retention-plan
 * builders, the snapshot-now body, and the drawer locators.
 */

import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import type {
  Me,
  RetentionCandidate,
  RetentionPlan,
  SnapshotDetail,
  SnapshotRow,
} from "../../../api/types";
import { fetchMock, ME } from "../../../test-utils";

export const PATH = "/api/v1/snapshots/media/nightly-29";
export const RETENTION = `${PATH}/retention`;

export function row(over: Partial<SnapshotRow> = {}): SnapshotRow {
  return {
    namespace: "media",
    name: "nightly-29",
    phase: "succeeded",
    origin: "scheduled",
    policy: "nightly",
    repository: "media/nas",
    kopiaSnapshotId: "k9f2",
    identity: "kopiur@media:/data",
    startTime: "2026-09-09T01:00:00Z",
    endTime: "2026-09-09T01:04:00Z",
    sizeBytes: 987654321,
    bytesNew: null,
    filesTotal: 12045,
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
    stats: {
      sizeBytes: 987654321,
      bytesNew: null,
      filesNew: 40,
      filesModified: 5,
      filesUnchanged: 12000,
      filesFailed: null,
    },
    durationSeconds: 240,
    sources: ["/data"],
    lineage: { copiedFromRepository: null, sourceManifestId: null, copies: [] },
    retentionPreview: {
      kept: true,
      reasons: ["keepDaily slot 1"],
      computedAt: "2026-09-10T08:00:00Z",
    },
    failure: null,
    logTail: [],
    conditions: [],
    gates: [],
    browsable: true,
    browseBlocker: null,
    ...over,
  };
}

export function candidate(over: Partial<RetentionCandidate> = {}): RetentionCandidate {
  return {
    namespace: "media",
    name: "nightly-29",
    endTime: "2026-09-09T01:04:00Z",
    kept: true,
    rules: ["keepDaily slot 1"],
    pinned: false,
    subject: false,
    ...over,
  };
}

export function plan(over: Partial<RetentionPlan> = {}): RetentionPlan {
  return {
    buckets: [
      {
        key: "",
        candidates: [
          candidate({ subject: true }),
          candidate({ name: "nightly-01", kept: false, rules: [] }),
        ],
      },
    ],
    policy: { namespace: "media", name: "nightly" },
    computedAt: "2026-09-10T08:59:00Z",
    unbounded: false,
    ...over,
  };
}

/**
 * The JSON body of the snapshot-now request, read off the recorded `fetch`
 * init rather than off the mock's `Request` (whose body is a stream).
 */
export function snapshotNowBody(): unknown {
  for (const [, init] of fetchMock.mock.calls) {
    const body = init?.body;
    if (typeof body === "string" && body.includes('"policy"')) {
      return JSON.parse(body);
    }
  }
  return undefined;
}

/** `/me` with one capability cleared, for the not-permitted paths. */
export function meWithout(flag: keyof Me["can"]): Me {
  return { ...ME, can: { ...ME.can, [flag]: false } };
}

export const OPEN = "/doctor?inspect=snapshot/media/nightly-29";

export async function drawer() {
  return screen.findByRole("dialog");
}

export async function openTab(name: string) {
  const panel = await drawer();
  await userEvent.click(await within(panel).findByRole("tab", { name: new RegExp(`^${name}`) }));
  return within(panel).getByRole("tabpanel");
}

export async function foot() {
  const panel = await drawer();
  return waitFor(() => {
    const f = panel.querySelector<HTMLElement>(".side-panel__foot");
    if (f === null) throw new Error("no action bar yet");
    return f;
  });
}
