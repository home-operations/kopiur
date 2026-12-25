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
      serverBacked: false,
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
    const tab = await openTab("Catalog");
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
      within(await openTab("Catalog")).getByRole("region", { name: "Catalog" }),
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

  it("says every mover talks to the backend itself when no server fronts it", async () => {
    mock();
    mountApp(FRESH);
    expect(
      within(await openTab("Storage")).getByRole("region", { name: "Access" }),
    ).toHaveTextContent("No repository server is running");
  });

  it("says an unreconciled repository is unreconciled, not healthy", async () => {
    mock();
    mountApp(FRESH);
    expect(
      within(await openTab("Conditions")).getByRole("region", { name: "Conditions" }),
    ).toHaveTextContent("the operator has not reconciled this repository");
  });

  it("draws no gates finding when nothing is holding the repository back", async () => {
    mock();
    mountApp(FRESH);
    await screen.findByRole("status", { name: "Repository verdict" });
    expect(screen.queryByRole("region", { name: "Gates holding this repository" })).toBeNull();
  });
});
