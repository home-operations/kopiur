import { cleanup, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";

import { problemBanner } from "../../../api/problem";
import type { RepositoryDetail } from "../../../api/types";
import { jsonResponse, mockApi, mountApp } from "../../../test-utils";
import { detail, drawer, foot, NAS, openTab } from "./RepositoryDrawer.test-utils";

beforeEach(() => {
  problemBanner.dismiss();
});

/** The same repository, reached through somebody else's kopia server. */
const behindServer: RepositoryDetail = {
  ...detail,
  summary: {
    ...detail.summary,
    phase: "ready",
    health: "healthy",
    backend: "KopiaServer",
    access: { kopiaServer: { url: "https://kopia.example.com:51515", login: "kopiur@home" } },
    // What the operator adds up from the snapshots it may see.
    totalSizeBytes: 987654321,
    indexBlobCount: null,
    serverEndpoint: null,
  },
  catalog: { discoveredBackupCount: 12, coverage: "partial" },
  server: null,
  seed: null,
  maintenance: null,
  gates: [],
  sessions: [],
};

const mock = (d: RepositoryDetail = behindServer) => {
  mockApi({ "/api/v1/repositories/repository/nas": jsonResponse(d) });
};

async function section(tab: string, name: string) {
  return within(await openTab(tab)).getByRole("region", { name });
}

describe("Repository drawer — behind a kopia server", () => {
  it("shows the server and the login, and never says movers reach the storage", async () => {
    mock();
    mountApp(NAS);
    const access = await section("Overview", "Access");
    expect(access).toHaveTextContent("Through a kopia server");
    expect(access).toHaveTextContent("https://kopia.example.com:51515");
    expect(access).toHaveTextContent("kopiur@home");
    expect(await drawer()).not.toHaveTextContent(/storage backend directly|directly by/);
  });

  it("says the storage's size cannot be seen instead of showing a sum of snapshots", async () => {
    mock();
    mountApp(NAS);
    const storage = await section("Overview", "Storage");
    expect(within(storage).getAllByText("not visible")).toHaveLength(2);
    expect(storage).toHaveTextContent("Kopiur cannot see how much storage the repository uses");
    const stats = (await drawer()).querySelector('dl[aria-label="Repository nas at a glance"]');
    expect(stats).toHaveTextContent("Storednot visible");
    expect(await drawer()).not.toHaveTextContent("941.9 MiB");
  });

  it("says who runs maintenance rather than that nothing does", async () => {
    mock();
    mountApp(NAS);
    const maintenance = await section("Maintenance", "Maintenance");
    expect(maintenance).toHaveTextContent("The kopia server's owner runs maintenance");
    expect(maintenance).not.toHaveTextContent("grows without bound");
    expect(maintenance).not.toHaveTextContent("spec.maintenance");
  });

  it("still shows a Maintenance somebody wrote for it by hand", async () => {
    mock({ ...behindServer, maintenance: detail.maintenance ?? null });
    mountApp(NAS);
    const maintenance = await section("Maintenance", "Maintenance");
    expect(maintenance).toHaveTextContent("The kopia server's owner runs maintenance");
    expect(maintenance).toHaveTextContent("media/nas-maintenance");
  });

  it("refuses a maintenance run with the reason, whether or not there is a Maintenance", async () => {
    for (const maintenance of [null, detail.maintenance ?? null]) {
      mock({ ...behindServer, maintenance });
      mountApp(NAS);
      const run = await within(await foot()).findByRole("button", { name: /Run maintenance/ });
      expect(run).toHaveAttribute("aria-disabled", "true");
      expect(run).toHaveAttribute(
        "data-reason",
        "nas is behind a kopia server, whose owner runs maintenance.",
      );
      cleanup();
    }
  });

  it("lists only work a server repository can have among what suspending holds", async () => {
    mock();
    mountApp(NAS);
    const bar = await foot();
    await userEvent.click(await within(bar).findByRole("button", { name: /Suspend/ }));
    const confirm = within(bar).getByRole("dialog", { name: "Suspend" });
    expect(confirm).toHaveTextContent("backups, restores and verification are all held");
    expect(confirm).not.toHaveTextContent(/maintenance|replication|seeding/);
  });

  it("does not call what the login may see the newest window", async () => {
    mock();
    mountApp(NAS);
    const catalog = await section("Overview", "Catalog");
    expect(catalog).toHaveTextContent(
      "12 (at most what the server shows this login, and possibly only the newest",
    );
  });

  it("points at the condition when the address or login is malformed", async () => {
    mock({ ...behindServer, summary: { ...behindServer.summary, access: { kopiaServer: {} } } });
    mountApp(NAS);
    const access = await section("Overview", "Access");
    expect(within(access).getAllByText("malformed, see Conditions under Details")).toHaveLength(2);
    expect(screen.queryByText("undefined")).toBeNull();
  });
});
