import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import type { Page, SnapshotRow } from "../api/types";
import { bodyRows, calledPaths, jsonResponse, mockApi, mountApp } from "../test-utils";

const row = (name: string): SnapshotRow => ({
  namespace: "media",
  name,
  phase: "succeeded",
  origin: "scheduled",
  policy: "photos",
  repository: "Repository/media/nas",
  kopiaSnapshotId: "k1",
  identity: "photos@media:/pvc/photos",
  startTime: "2026-09-10T12:00:00Z",
  endTime: "2026-09-10T12:00:30Z",
  sizeBytes: 2048,
  filesTotal: 3,
  pinned: false,
  deletionPolicy: "Delete",
});

const page = (items: SnapshotRow[], total = items.length): Page<SnapshotRow> => ({
  items,
  total,
  offset: 0,
  limit: 50,
});

/** Answers `/snapshots` the way the server's `q` does: by name. */
function snapshotsByName(all: SnapshotRow[]) {
  mockApi({
    "/api/v1/snapshots": (url) => {
      const q = url.searchParams.get("q")?.toLowerCase() ?? "";
      return jsonResponse(page(all.filter((r) => r.name.toLowerCase().includes(q))));
    },
  });
}

const snapshotCalls = () => calledPaths().filter((p) => p.startsWith("/api/v1/snapshots"));

describe("Snapshots — the name search", () => {
  it("sends ?q= to the server once typing pauses, not once per letter, and keeps it in the URL", async () => {
    snapshotsByName([row("photos-1"), row("photos-2"), row("ledger-1")]);
    const { router } = mountApp("/snapshots?namespace=media");
    await screen.findByRole("table", { name: "Snapshots" });
    const before = snapshotCalls().length;

    await userEvent.type(
      screen.getByRole("searchbox", { name: "Filter snapshots by name" }),
      "ledger",
    );
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ q: "ledger", namespace: "media" });
    });
    await waitFor(async () => {
      expect(bodyRows(await screen.findByRole("table", { name: "Snapshots" }))).toHaveLength(1);
    });
    const asked = snapshotCalls().slice(before);
    expect(asked).toHaveLength(1);
    expect(asked[0]).toContain("q=ledger");
  });

  it("starts from the first page and keeps the other filters and the order", async () => {
    snapshotsByName([row("photos-1")]);
    const { router } = mountApp("/snapshots?policy=photos&sort=-size&offset=50");
    await userEvent.type(
      await screen.findByRole("searchbox", { name: "Filter snapshots by name" }),
      "photos",
    );
    await waitFor(() => {
      expect(router.state.location.search).toEqual({
        policy: "photos",
        sort: "-size",
        q: "photos",
      });
    });
  });

  it("reads a name search from a shared link", async () => {
    snapshotsByName([row("photos-1"), row("ledger-1")]);
    mountApp("/snapshots?q=ledger");
    expect(bodyRows(await screen.findByRole("table", { name: "Snapshots" }))).toHaveLength(1);
    expect(screen.getByRole("searchbox", { name: "Filter snapshots by name" })).toHaveValue(
      "ledger",
    );
    expect(snapshotCalls()[0]).toContain("q=ledger");
  });

  it("says nothing matches, and Clear filters brings the list back", async () => {
    snapshotsByName([row("photos-1"), row("ledger-1")]);
    const { router } = mountApp("/snapshots?q=zzz&sort=-size");
    expect(await screen.findByText("No snapshots match")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Clear filters" }));
    expect(bodyRows(await screen.findByRole("table", { name: "Snapshots" }))).toHaveLength(2);
    // The order a person chose is not a filter.
    expect(router.state.location.search).toEqual({ sort: "-size" });
    expect(screen.getByRole("searchbox", { name: "Filter snapshots by name" })).toHaveValue("");
  });
});
