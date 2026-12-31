import { cleanup, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import type { PolicyDetail, RestoreDetail } from "../../api/types";
import { FIXTURE_GRAPH } from "../topology/fixture";
import { jsonResponse, mockApi, mountApp } from "../../test-utils";
import { detail as snapshotDetail, row as snapshotRow } from "./snapshot/SnapshotDrawer.test-utils";

const SNAPSHOT = "/api/v1/snapshots/media/nightly-29";
const OPEN_SNAPSHOT = "/doctor?inspect=snapshot/media/nightly-29";

const restore: RestoreDetail = {
  row: {
    namespace: "media",
    name: "recover-db",
    phase: "failed",
    sourceKind: "SnapshotRef",
    targetKind: "PvcRef",
    repository: "Repository/media/nas",
    kopiaSnapshotId: "k123",
    startTime: "2026-09-10T12:00:00Z",
    endTime: "2026-09-10T12:01:00Z",
    bytesRestored: null,
    filesRestored: null,
    claims: [],
  },
  source: null,
  selectedPaths: [],
  target: { pvc: "data", pvcPrime: null },
  conditions: [],
  failure: {
    message: "connection refused",
    kopiaErrorClass: "RepositoryUnreachable",
    op: "restore",
    exitCode: 1,
    retryRecommended: true,
  },
  logTail: ["restoring /data", "connection refused"],
};

const policy = {
  row: {
    namespace: "media",
    name: "nightly",
    repositories: ["Repository/media/nas"],
    missingRepositories: [],
    notVisibleRepositories: [],
    activeSnapshotCount: 3,
    lastSuccessfulSnapshot: "2026-09-10T01:04:00Z",
    lastVerified: null,
    lastRunSucceeded: true,
    multiRepo: false,
    suspended: false,
  },
  sources: ["/data"],
  verification: [{ repository: "Repository/media/nas", lastVerified: null }],
  schedules: [],
  recentSnapshots: [],
  gates: [],
  conditions: [],
} as unknown as PolicyDetail;

async function tabs(): Promise<HTMLElement[]> {
  const panel = await screen.findByRole("dialog");
  return within(panel).findAllByRole("tab");
}

function selected(all: readonly HTMLElement[]): string | null | undefined {
  return all.find((tab) => tab.getAttribute("aria-selected") === "true")?.textContent;
}

describe("which tab a drawer opens on", () => {
  it("opens a succeeded snapshot on Overview", async () => {
    mockApi({ [SNAPSHOT]: jsonResponse(snapshotDetail()) });
    mountApp(OPEN_SNAPSHOT);
    expect(selected(await tabs())).toBe("Overview");
  });

  it("opens a failed snapshot on its log", async () => {
    mockApi({
      [SNAPSHOT]: jsonResponse(
        snapshotDetail({ row: snapshotRow({ phase: "failed" }), logTail: ["boom"] }),
      ),
    });
    mountApp(OPEN_SNAPSHOT);
    expect(selected(await tabs())).toBe("Log");
    const panel = await screen.findByRole("dialog");
    expect(within(panel).getByLabelText("Last lines of the mover log")).toHaveTextContent("boom");
  });

  it("opens a failed restore on its log", async () => {
    mockApi({ "/api/v1/restores/media/recover-db": jsonResponse(restore) });
    mountApp("/doctor?inspect=restore/media/recover-db");
    const all = await tabs();
    expect(all.map((tab) => tab.textContent)).toEqual(["Overview", "Log", "Details"]);
    expect(selected(all)).toBe("Log");
  });

  it("keeps the tab the reader chose when the snapshot fails under it", async () => {
    let failed = false;
    mockApi({
      [SNAPSHOT]: () =>
        jsonResponse(
          snapshotDetail({ row: snapshotRow({ phase: failed ? "failed" : "running" }) }),
        ),
    });
    const { client } = mountApp(OPEN_SNAPSHOT);
    const panel = await screen.findByRole("dialog");
    await userEvent.click(await within(panel).findByRole("tab", { name: "Retention" }));
    failed = true;
    await client.invalidateQueries();
    await waitFor(() => {
      expect(within(panel).getByText("Failed")).toBeInTheDocument();
    });
    expect(selected(within(panel).getAllByRole("tab"))).toBe("Retention");
  });
});

describe("a drawer's tabs do not move when late data arrives", () => {
  it("shows a policy's four tabs with and without the topology graph", async () => {
    const names = ["Overview", "Snapshots 0", "Retention", "Details"];
    mockApi({ "/api/v1/policies/media/nightly": jsonResponse(policy) });
    mountApp("/doctor?inspect=snapshot-policy/media/nightly");
    expect((await tabs()).map((tab) => tab.textContent)).toEqual(names);
    cleanup();

    mockApi({
      "/api/v1/policies/media/nightly": jsonResponse(policy),
      "/api/v1/graph": jsonResponse(FIXTURE_GRAPH),
    });
    mountApp("/doctor?inspect=snapshot-policy/media/nightly");
    expect((await tabs()).map((tab) => tab.textContent)).toEqual(names);
  });
});

describe("what the policy drawer no longer says", () => {
  it("does not define the kind, and links to this policy's snapshots only", async () => {
    mockApi({ "/api/v1/policies/media/nightly": jsonResponse(policy) });
    mountApp("/doctor?inspect=snapshot-policy/media/nightly");
    const panel = await screen.findByRole("dialog");
    await within(panel).findByRole("status", { name: "Policy verdict" });
    expect(panel).not.toHaveTextContent("what to back up and which repositories");
    await userEvent.click(within(panel).getByRole("tab", { name: /^Snapshots/ }));
    const all = within(panel).getByRole("link", { name: "All snapshots of nightly" });
    const href = all.getAttribute("href") ?? "";
    expect(href).toContain("/snapshots");
    expect(href).toContain("policy=nightly");
    expect(href).toContain("namespace=media");
  });
});
