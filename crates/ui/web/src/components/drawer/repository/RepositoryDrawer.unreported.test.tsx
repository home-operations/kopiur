import { screen, within } from "@testing-library/react";
import { beforeEach, describe, expect, it } from "vitest";

import { problemBanner } from "../../../api/problem";
import type { RepositoryDetail } from "../../../api/types";
import { jsonResponse, mockApi, mountApp } from "../../../test-utils";
import { detail, openTab } from "./RepositoryDrawer.test-utils";

beforeEach(() => {
  problemBanner.dismiss();
});

describe("Repository drawer — nothing reported yet", () => {
  const bare: RepositoryDetail = {
    ...detail,
    summary: {
      ...detail.summary,
      name: "fresh",
      phase: null,
      health: "unknown",
      access: "direct",
      snapshotCount: null,
      totalSizeBytes: null,
      indexBlobCount: null,
      serverEndpoint: null,
    },
    identityCluster: null,
    catalog: null,
    health: null,
    server: null,
    seed: null,
    maintenance: null,
    gates: [],
    conditions: [],
    policies: [],
    replicationsOut: [],
    sessions: [],
  };
  const FRESH = "/doctor?inspect=repository/media/fresh";
  const mock = (d: RepositoryDetail = bare) => {
    mockApi({ "/api/v1/repositories/repository/fresh": jsonResponse(d) });
  };

  it("never lights the healthy lamp over a repository with no phase", async () => {
    mock();
    mountApp(FRESH);
    const verdict = await screen.findByRole("status", { name: "Repository verdict" });
    expect(document.querySelector(".side-panel__status .health")).toHaveAttribute(
      "data-health",
      "unknown",
    );
    expect(verdict).toHaveTextContent("has written no phase");
  });

  it("says no catalog scan has run rather than showing zeroes, nor any probe", async () => {
    mock();
    mountApp(FRESH);
    const tab = await openTab("Overview");
    const catalog = within(tab).getByRole("region", { name: "Catalog" });
    expect(catalog).toHaveTextContent("No catalog scan has been recorded");
    expect(catalog).not.toHaveTextContent("0");
    expect(within(tab).getByRole("region", { name: "Health probe" })).toHaveTextContent(
      "No probe result has been recorded",
    );
  });

  it("qualifies a partial catalog count so it is not read as the whole repository", async () => {
    mock({ ...bare, catalog: { discoveredBackupCount: 1000, coverage: "partial" } });
    mountApp(FRESH);
    expect(
      within(await openTab("Overview")).getByRole("region", { name: "Catalog" }),
    ).toHaveTextContent("1,000 (newest window only; deleted snapshots are not expired)");
  });

  it("explains what an ungoverned repository loses by having no maintenance", async () => {
    mock();
    mountApp(FRESH);
    const maintenance = within(await openTab("Maintenance")).getByRole("region", {
      name: "Maintenance",
    });
    expect(maintenance).toHaveTextContent("No Maintenance resource governs this repository");
    expect(maintenance).toHaveTextContent("grows without bound");
  });

  it("says movers open direct storage themselves, with no word about a server", async () => {
    mock();
    mountApp(FRESH);
    const access = within(await openTab("Overview")).getByRole("region", { name: "Access" });
    expect(access).toHaveTextContent("Movers open the storage directly.");
    expect(access).not.toHaveTextContent(/server|web UI/);
  });

  it("says a web UI that has reported nothing yet is not running", async () => {
    mock({ ...bare, summary: { ...bare.summary, access: "hostsWebUi" } });
    mountApp(FRESH);
    expect(
      within(await openTab("Overview")).getByRole("region", { name: "Access" }),
    ).toHaveTextContent("The web UI is not running yet. Movers open the storage directly.");
  });

  it("draws the drawer for an older server that does not say how it is reached", async () => {
    // `undefined` is left out of the JSON.
    const summary = { ...bare.summary, access: undefined };
    mock({ ...bare, summary: summary as unknown as RepositoryDetail["summary"] });
    mountApp(FRESH);
    const access = within(await openTab("Overview")).getByRole("region", { name: "Access" });
    expect(access).toHaveTextContent("Reachednot reported");
    expect(access).not.toHaveTextContent("directly");
    const maintenance = within(await openTab("Maintenance")).getByRole("region", {
      name: "Maintenance",
    });
    expect(maintenance).toHaveTextContent("No Maintenance resource governs this repository.");
    expect(maintenance).not.toHaveTextContent("grows without bound");
  });

  it("says an unreconciled repository is unreconciled, not healthy", async () => {
    mock();
    mountApp(FRESH);
    expect(
      within(await openTab("Details")).getByRole("region", { name: "Conditions" }),
    ).toHaveTextContent("the operator has not reconciled this repository");
  });

  it("draws no gates finding when nothing is holding the repository back", async () => {
    mock();
    mountApp(FRESH);
    await screen.findByRole("status", { name: "Repository verdict" });
    expect(screen.queryByRole("region", { name: "Gates holding this repository" })).toBeNull();
  });
});
