import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRouter,
} from "@tanstack/react-router";
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import type { PolicyDetail, SnapshotRow } from "../../../api/types";
import { bodyRows, nth } from "../../../test-utils";
import { EMPTY_CELL, formatTimestamp } from "../../../util/format";
import { SnapshotsTab } from "./PolicyTabs";

function snapshot(name: string): SnapshotRow {
  return {
    namespace: "media",
    name,
    phase: "succeeded",
    origin: null,
    policy: "nightly",
    repository: "Repository/media/nas",
    kopiaSnapshotId: name,
    identity: "kopiur@media:/data",
    startTime: "2026-09-09T02:04:00Z",
    endTime: "2026-09-09T02:09:00Z",
    sizeBytes: 1024,
    bytesNew: null,
    filesTotal: 12,
    filesFailed: 0,
    pinned: false,
    deletionPolicy: "Delete",
    copiedFrom: null,
  };
}

const detail = {
  row: { namespace: "media", name: "nightly" },
  recentSnapshots: [snapshot("nightly-0"), snapshot("nightly-1"), snapshot("nightly-2")],
} as unknown as PolicyDetail;

async function mountTab(d: PolicyDetail = detail) {
  const router = createRouter({
    routeTree: createRootRoute({
      component: () => <SnapshotsTab detail={d} now={new Date("2026-09-10T00:00:00Z")} />,
    }),
    history: createMemoryHistory({ initialEntries: ["/policies?namespace=media"] }),
  });
  render(<RouterProvider router={router} />);
  const table = await screen.findByRole("table", { name: "Recent snapshots" });
  const inspect = () => (router.state.location.search as Record<string, unknown>).inspect;
  return { rows: bodyRows(table), inspect };
}

/* #583: the policy drawer's recent-snapshots table is hand-drawn, not a
   ColumnLedger, so it opts in to the row click on its own. */
describe("Policy drawer — recent snapshots, whole-row link", () => {
  it("marks each row as a link target", async () => {
    const { rows } = await mountTab();
    expect(rows).toHaveLength(3);
    for (const row of rows) {
      expect(row).toHaveClass("row--link");
      expect(row).not.toHaveAttribute("tabindex");
    }
  });

  it("opens the clicked row's snapshot from a plain cell, for the first and last rows", async () => {
    const { rows, inspect } = await mountTab();
    await userEvent.click(within(nth(rows, 0)).getByText("1.0 KiB"));
    await waitFor(() => {
      expect(inspect()).toBe("snapshot/media/nightly-0");
    });
    await userEvent.click(within(nth(rows, 2)).getByText("1.0 KiB"));
    await waitFor(() => {
      expect(String(inspect())).toMatch(/snapshot\/media\/nightly-2$/);
    });
  });
});

describe("Policy drawer — recent snapshots, repository column", () => {
  it("names the repository per row only for a policy that fans out", async () => {
    const single = await mountTab();
    expect(nth(single.rows, 0)).not.toHaveTextContent("Repository/media/nas");
    expect(screen.queryByRole("columnheader", { name: "Repository" })).toBeNull();
    cleanup();
    const fanOut = await mountTab({
      ...detail,
      row: { ...detail.row, multiRepo: true },
    });
    expect(nth(fanOut.rows, 0)).toHaveTextContent("Repository/media/nas");
    expect(screen.getByRole("columnheader", { name: "Repository" })).toBeInTheDocument();
  });
});

describe("Policy drawer — recent snapshots, started column", () => {
  it("reads the start relative to the drawer's now, titled with the local instant", async () => {
    const { rows } = await mountTab();
    const time = within(nth(rows, 0)).getByText("21h ago");
    expect(time.tagName).toBe("TIME");
    expect(time).toHaveAttribute("datetime", "2026-09-09T02:04:00Z");
    expect(time).toHaveAttribute("title", formatTimestamp("2026-09-09T02:04:00Z"));
  });

  it("renders a snapshot that never started as the empty cell, with no <time>", async () => {
    const unstarted = { ...snapshot("nightly-q"), startTime: null };
    const { rows } = await mountTab({ ...detail, recentSnapshots: [unstarted] });
    const cells = nth(rows, 0).querySelectorAll("td");
    expect(cells[cells.length - 1]).toHaveTextContent(EMPTY_CELL);
    expect(nth(rows, 0).querySelector("time")).toBeNull();
  });
});
