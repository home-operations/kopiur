import { screen, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import type { RepositorySummary } from "../api/types";
import { bodyRows, nth, renderWithRouter } from "../test-utils";
import { formatTimestamp } from "../util/format";
import { RepositoryTable } from "./RepositoryTable";

const nas: RepositorySummary = {
  kind: "Repository",
  kindPath: "repository",
  name: "nas",
  namespace: "media",
  phase: "ready",
  health: "healthy",
  backend: "S3",
  mode: "ReadWrite",
  serverBacked: false,
  suspended: false,
  snapshotCount: 412,
  totalSizeBytes: 987654321,
  indexBlobCount: 17,
  lastObservedAt: null,
  serverEndpoint: null,
  admits: null,
};

const shared: RepositorySummary = {
  kind: "ClusterRepository",
  kindPath: "cluster-repository",
  name: "shared",
  namespace: null,
  phase: "degraded",
  health: "degraded",
  backend: "Filesystem",
  mode: "ReadOnly",
  serverBacked: true,
  suspended: false,
  snapshotCount: null,
  totalSizeBytes: null,
  indexBlobCount: null,
  lastObservedAt: null,
  serverEndpoint: "https://kopia.internal:51515",
  admits: "all",
};

function table() {
  return screen.findByRole("table", { name: "Repositories" });
}

describe("RepositoryTable", () => {
  it("shows the kind, name, namespace, health, phase, mode and storage of each row", async () => {
    renderWithRouter(<RepositoryTable repositories={[nas]} />);
    const row = nth(bodyRows(await table()), 0);
    expect(row).toHaveTextContent("Repository");
    expect(row).toHaveTextContent("nas");
    expect(row).toHaveTextContent("media");
    expect(row.querySelector(".health")).toHaveTextContent("Healthy");
    expect(row).toHaveTextContent("Ready");
    expect(row).toHaveTextContent("ReadWrite");
    expect(row).toHaveTextContent("412");
    expect(row).toHaveTextContent("941.9 MiB");
    expect(row).toHaveTextContent("17");
  });

  it("opens each row in the resource drawer, the cluster-scoped kind without a namespace", async () => {
    renderWithRouter(<RepositoryTable repositories={[nas, shared]} />);
    expect((await screen.findByRole("link", { name: "nas" })).getAttribute("href")).toMatch(
      /inspect=repository%2Fmedia%2Fnas$/,
    );
    expect((await screen.findByRole("link", { name: "shared" })).getAttribute("href")).toMatch(
      /inspect=cluster-repository%2Fshared$/,
    );
  });

  it("renders the never-written last-observed stamp as 'not reported', not as blank", async () => {
    renderWithRouter(<RepositoryTable repositories={[nas]} />);
    const row = nth(bodyRows(await table()), 0);
    expect(within(row).getByText("not reported")).toBeInTheDocument();
  });

  it("says how a server-backed repository is reached and which namespaces it admits", async () => {
    renderWithRouter(<RepositoryTable repositories={[shared]} />);
    const row = nth(bodyRows(await table()), 0);
    expect(row).toHaveTextContent("Repository server");
    expect(row).toHaveTextContent("admits all namespaces");
    expect(row).not.toHaveTextContent("-1");
  });

  it("marks a suspended repository as taking no new backups", async () => {
    renderWithRouter(
      <RepositoryTable repositories={[{ ...nas, suspended: true, health: "suspended" }]} />,
    );
    const row = nth(bodyRows(await table()), 0);
    expect(row.querySelector(".health")).toHaveTextContent("Suspended");
  });

  it("renders a phase from a newer operator as the raw word rather than as healthy", async () => {
    renderWithRouter(
      <RepositoryTable
        repositories={[{ ...nas, phase: { unknown: { raw: "Reconciling" } }, health: "unknown" }]}
      />,
    );
    const row = nth(bodyRows(await table()), 0);
    expect(row).toHaveTextContent("Reconciling");
    expect(row.querySelector(".health")).toHaveTextContent("Unknown");
  });

  it("keeps a count of zero as zero — an absent count is the one that is unknown", async () => {
    renderWithRouter(
      <RepositoryTable repositories={[{ ...nas, snapshotCount: 0, totalSizeBytes: 0 }]} />,
    );
    const row = nth(bodyRows(await table()), 0);
    expect(row).toHaveTextContent("0");
    expect(row).toHaveTextContent("0 B");
  });
});

describe("RepositoryTable — kind identity", () => {
  it("marks each row with its own kind, Repository and ClusterRepository apart", async () => {
    renderWithRouter(<RepositoryTable repositories={[nas, shared]} />);
    const rows = bodyRows(await table());
    expect(nth(rows, 0)).toHaveAttribute("data-kind", "repository");
    expect(nth(rows, 1)).toHaveAttribute("data-kind", "cluster-repository");
    // A table of mixed kinds leads each row with its kind's glyph and word.
    expect(nth(rows, 0).querySelector("td .kind-glyph svg")).not.toBeNull();
    expect(nth(rows, 0).querySelector(".kind-name")).toHaveTextContent("Repository");
    expect(nth(rows, 1).querySelector(".kind-name")).toHaveTextContent("ClusterRepository");
    expect(nth(rows, 0).querySelector(".has-stripe")).toBeNull();
  });

  it("renders last observed relative to the table's now, titled with the local instant", async () => {
    const at = "2026-09-08T09:00:00Z";
    renderWithRouter(
      <RepositoryTable
        repositories={[{ ...nas, lastObservedAt: at }]}
        now={new Date("2026-09-08T12:00:00Z")}
      />,
    );
    const row = nth(bodyRows(await table()), 0);
    const time = within(row).getByText("3h ago");
    expect(time.tagName).toBe("TIME");
    expect(time).toHaveAttribute("datetime", at);
    expect(time).toHaveAttribute("title", formatTimestamp(at));
  });
});
