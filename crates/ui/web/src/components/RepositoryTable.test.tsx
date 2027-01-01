import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";

import type { RepositorySummary } from "../api/types";
import { bodyRows, nth, renderWithRouter } from "../test-utils";
import { formatTimestamp } from "../util/format";
import { COLUMNS_KEY, forgetColumnPrefs } from "./columnPrefs";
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
  access: "direct",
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
  access: "hostsWebUi",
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

const headers = async () =>
  within(await table())
    .getAllByRole("columnheader")
    .map((th) => th.textContent);

/** What a person's browser remembers about this table's columns. */
function remember(prefs: object) {
  window.localStorage.setItem(COLUMNS_KEY, JSON.stringify({ repositories: prefs }));
  forgetColumnPrefs();
}

afterEach(() => {
  window.localStorage.clear();
  forgetColumnPrefs();
});

describe("RepositoryTable", () => {
  it("shows the kind, name, namespace, health, mode and storage of each row", async () => {
    renderWithRouter(<RepositoryTable repositories={[nas]} />);
    const row = nth(bodyRows(await table()), 0);
    expect(row).toHaveTextContent("Repository");
    expect(row).toHaveTextContent("nas");
    expect(row).toHaveTextContent("media");
    expect(row.querySelector(".health")).toHaveTextContent("Healthy");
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

  it("leaves Phase and Last observed off until asked for: Health says the first, nothing writes the second", async () => {
    renderWithRouter(<RepositoryTable repositories={[nas]} />);
    expect(await headers()).toEqual([
      "Repository",
      "Health",
      "Access",
      "Admits",
      "Backend",
      "Snapshots",
      "Size",
      "Index blobs",
    ]);
    const row = nth(bodyRows(await table()), 0);
    expect(row).not.toHaveTextContent("Ready");
    expect(within(row).queryByText("not reported")).toBeNull();
  });

  it("keeps the columns a person chose before those two were turned off", async () => {
    // Someone who had ticked them on, moved Size forward and hidden Backend.
    remember({
      hidden: { phase: false, lastObserved: false, backend: true },
      order: ["size", "phase", "access", "backend", "snapshots", "indexBlobs", "lastObserved"],
      width: { size: 140 },
    });
    renderWithRouter(<RepositoryTable repositories={[nas]} />);
    // Health is new to nothing; Admits, new to them, takes its declared place
    // after what they ordered.
    expect(await headers()).toEqual([
      "Repository",
      "Size",
      "Phase",
      "Access",
      "Snapshots",
      "Index blobs",
      "Last observed",
      "Health",
      "Admits",
    ]);
    const row = nth(bodyRows(await table()), 0);
    expect(row).toHaveTextContent("Ready");
    expect(within(row).getByText("not reported")).toBeInTheDocument();
  });

  it("renders the never-written last-observed stamp as 'not reported', not as blank", async () => {
    remember({ hidden: { lastObserved: false } });
    renderWithRouter(<RepositoryTable repositories={[nas]} />);
    const row = nth(bodyRows(await table()), 0);
    expect(within(row).getByText("not reported")).toBeInTheDocument();
  });

  it("says a repository is behind a kopia server, and that its size is not to be seen", async () => {
    renderWithRouter(
      <RepositoryTable
        repositories={[
          {
            ...nas,
            backend: "KopiaServer",
            access: { kopiaServer: { url: "https://kopia:51515", login: "kopiur@home" } },
          },
        ]}
      />,
    );
    const row = nth(bodyRows(await table()), 0);
    expect(row).toHaveTextContent("Through a kopia server");
    // The address is long enough to make the row several lines tall: it is in the
    // drawer, and here only in the title.
    expect(row).not.toHaveTextContent("https://kopia:51515");
    expect(within(row).getByText("Through a kopia server")).toHaveAttribute(
      "title",
      "Through the kopia server at https://kopia:51515",
    );
    // Size and index blobs: what the operator adds up is not the storage's size.
    expect(within(row).getAllByText("not visible")).toHaveLength(2);
    expect(row).not.toHaveTextContent("941.9 MiB");
    // How many snapshots the login sees is known.
    expect(row).toHaveTextContent("412");
  });

  it("gives a kopia server whose address is malformed no title", async () => {
    renderWithRouter(<RepositoryTable repositories={[{ ...nas, access: { kopiaServer: {} } }]} />);
    const row = nth(bodyRows(await table()), 0);
    expect(within(row).getByText("Through a kopia server")).not.toHaveAttribute("title");
  });

  it("does not sort by a number it does not show", async () => {
    const behind = (name: string, indexBlobCount: number): RepositorySummary => ({
      ...nas,
      name,
      indexBlobCount,
      access: { kopiaServer: { url: "https://kopia:51515", login: "kopiur@home" } },
    });
    // Rows without a value keep the order they came in, whatever the number is.
    const rows = [behind("a", 1), behind("b", 9), { ...nas, name: "c", indexBlobCount: 5 }];
    renderWithRouter(<RepositoryTable repositories={rows} />);
    const header = within(await table()).getByRole("columnheader", { name: /Index blobs/ });
    await userEvent.click(within(header).getByRole("button"));
    const shown = bodyRows(await table()).map((r) => within(r).getByRole("link").textContent);
    await userEvent.click(within(header).getByRole("button"));
    const reversed = bodyRows(await table()).map((r) => within(r).getByRole("link").textContent);
    expect([shown, reversed]).toEqual([
      ["c", "a", "b"],
      ["c", "a", "b"],
    ]);
  });

  it("says how a repository that hosts a web UI is reached and which namespaces it admits", async () => {
    renderWithRouter(<RepositoryTable repositories={[nas, shared]} />);
    const [direct, server] = bodyRows(await table());
    expect(server).toHaveTextContent("Direct, hosts a web UI");
    expect(server).toHaveTextContent("https://kopia.internal:51515");
    expect(server).toHaveTextContent("all namespaces");
    expect(server).not.toHaveTextContent("-1");
    // Direct to the backend is the ordinary case and is not said on every row;
    // a namespaced Repository admits nobody else, so the question does not apply.
    expect(direct).not.toHaveTextContent(/direct/i);
    expect(nth(Array.from(direct?.querySelectorAll("td") ?? []), 3)).toHaveTextContent("—");
  });

  it("names a selector by the selector itself", async () => {
    renderWithRouter(
      <RepositoryTable
        repositories={[{ ...shared, admits: { selector: { selector: "team=media" } } }]}
      />,
    );
    const cell = within(nth(bodyRows(await table()), 0)).getByText("team=media");
    expect(cell).toHaveAttribute("title", "admits namespaces matching team=media");
  });

  it("marks a suspended repository as taking no new backups", async () => {
    renderWithRouter(
      <RepositoryTable repositories={[{ ...nas, suspended: true, health: "suspended" }]} />,
    );
    const row = nth(bodyRows(await table()), 0);
    expect(row.querySelector(".health")).toHaveTextContent("Suspended");
  });

  it("renders a phase from a newer operator as the raw word rather than as healthy", async () => {
    remember({ hidden: { phase: false } });
    renderWithRouter(
      <RepositoryTable
        repositories={[{ ...nas, phase: { unknown: { raw: "Reconciling" } }, health: "unknown" }]}
      />,
    );
    const row = nth(bodyRows(await table()), 0);
    expect(row).toHaveTextContent("Reconciling");
    expect(row.querySelector(".health")).toHaveTextContent("Unknown");
  });

  it("shows a phase it cannot read as the raw word beside the health, though Phase is hidden", async () => {
    // Health says Unknown and the column that would say why is off by
    // default: the operator's own word must still be on the row.
    renderWithRouter(
      <RepositoryTable
        repositories={[
          { ...nas, phase: { unknown: { raw: "Reconciling" } }, health: "unknown" },
          { ...nas, name: "fine" },
        ]}
      />,
    );
    expect(await headers()).not.toContain("Phase");
    const [odd, fine] = bodyRows(await table());
    const health = nth(Array.from(odd?.querySelectorAll("td") ?? []), 1);
    expect(health.querySelector(".health")).toHaveTextContent("Unknown");
    expect(health).toHaveTextContent("Reconciling");
    // A phase the console can read is what Health already says.
    expect(fine).not.toHaveTextContent("Ready");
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
    remember({ hidden: { lastObserved: false } });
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
