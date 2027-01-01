import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import type { PolicyDetail } from "../../../api/types";
import { jsonResponse, mockApi, mountApp } from "../../../test-utils";

const PATH = "/api/v1/policies/media/nightly";
const OPEN = "/doctor?inspect=snapshot-policy/media/nightly";

const detail: PolicyDetail = {
  row: {
    readinessMode: "reconciled",
    namespace: "media",
    name: "nightly",
    repositories: ["Repository/media/nas", "ClusterRepository/shared"],
    missingRepositories: [],
    notVisibleRepositories: [],
    health: "healthy",
    multiRepo: true,
    suspended: false,
    lastSuccessfulSnapshot: "2026-09-09T02:04:00Z",
    lastVerified: null,
    activeSnapshotCount: 42,
  },
  sources: ["/data"],
  verification: [
    { repository: "Repository/media/nas", lastVerified: null },
    { repository: "ClusterRepository/shared", lastVerified: null },
  ],
  schedules: [],
  recentSnapshots: [],
  gates: [],
  conditions: [],
};

function withRow(row: Partial<PolicyDetail["row"]>, rest: Partial<PolicyDetail> = {}) {
  return jsonResponse({ ...detail, ...rest, row: { ...detail.row, ...row } });
}

async function open(response: Response) {
  mockApi({ [PATH]: response, "/api/v1/repositories": jsonResponse([]) });
  mountApp(OPEN);
  const verdict = await screen.findByRole("status", { name: "Policy verdict" });
  const panel = await screen.findByRole("dialog");
  const pill = panel.querySelector(".side-panel__status .health");
  return { verdict, panel, pill };
}

describe("Policy drawer — its kopia identity", () => {
  it("keeps the name kopia records its snapshots under beside its own", async () => {
    const recordedIdentity = "kopiur@home:/media/nightly/data";
    const { panel } = await open(
      withRow({}, { identity: "nightly@media:/data", recordedIdentity }),
    );
    const region = within(panel).getByRole("region", { name: "What it backs up" });
    expect(region).toHaveTextContent("Kopia identitynightly@media:/data");
    expect(region).toHaveTextContent(`Recorded as${recordedIdentity}`);
  });
});

describe("Policy drawer — the state every screen agrees on", () => {
  it("is failed, and names the repository, when one it writes into does not exist", async () => {
    const { verdict, panel, pill } = await open(
      withRow({ health: "degraded", missingRepositories: ["ClusterRepository/shared"] }),
    );
    expect(pill).toHaveAttribute("data-health", "degraded");
    expect(pill).toHaveTextContent("Repository missing");
    expect(verdict).toHaveTextContent("ClusterRepository/shared does not exist");
    const writes = within(panel).getByRole("listitem", { name: "Writes into" });
    expect(within(writes).getByRole("link", { name: /shared/ })).toHaveTextContent(
      "does not exist",
    );
    expect(within(writes).getByRole("link", { name: /nas/ })).not.toHaveTextContent(
      "does not exist",
    );
  });

  it("is neutral about a repository the caller may not see, and does not link to it", async () => {
    const { verdict, panel, pill } = await open(
      withRow({ health: "unknown", notVisibleRepositories: ["ClusterRepository/shared"] }),
    );
    expect(pill).toHaveAttribute("data-health", "unknown");
    expect(pill).toHaveTextContent("Not visible to you");
    expect(verdict).toHaveTextContent("You may not list ClusterRepository/shared");
    const writes = within(panel).getByRole("listitem", { name: "Writes into" });
    expect(within(writes).queryByRole("link", { name: /shared/ })).toBeNull();
    expect(writes).toHaveTextContent("ClusterRepository/shared");
    expect(panel.querySelector('.health[data-health="failed"]')).toBeNull();
  });

  it("follows the server's failed health for a failed run, with the run's reason", async () => {
    const { panel, pill } = await open(
      withRow({
        health: "failed",
        lastRunSucceeded: false,
        lastRunFailure: "1 of 1 cell(s) failed their latest run.",
      }),
    );
    expect(pill).toHaveAttribute("data-health", "failed");
    expect(pill).toHaveTextContent("Run failed");
    expect(within(panel).getByRole("article", { name: "Last run failed" })).toHaveTextContent(
      "1 of 1 cell(s) failed their latest run.",
    );
  });

  it("is failed as Blocked while a gate holds it", async () => {
    const { pill } = await open(
      withRow(
        { health: "failed" },
        {
          gates: [
            { condition: "Ready", reason: "MoverNotPermitted", severity: "error", message: "no" },
          ],
        },
      ),
    );
    expect(pill).toHaveAttribute("data-health", "failed");
    expect(pill).toHaveTextContent("Blocked");
  });

  it("says a policy never succeeded once: the pill and its sentence, not four alarms", async () => {
    const { panel, pill } = await open(withRow({ lastSuccessfulSnapshot: null }));
    expect(pill).toHaveTextContent("Never succeeded");
    // Everything below the title is a fact worded quietly.
    expect(panel.querySelectorAll(".absent--loud")).toHaveLength(0);
    expect(panel.querySelectorAll('.health[data-health="failed"]')).toHaveLength(0);
    expect(panel.textContent.match(/never succeeded/gi)).toHaveLength(1);
    expect(panel.querySelector("dl.stats")).toHaveTextContent("never");
  });

  it("keeps never verified quiet where the wire cannot prove verification is configured", async () => {
    const { panel } = await open(withRow({}));
    expect(panel.querySelector("dl.stats .absent--loud")).toBeNull();
    await userEvent.click(within(panel).getByRole("tab", { name: "Overview" }));
    const tab = within(panel).getByRole("tabpanel");
    expect(tab.querySelector('.health[data-health="failed"]')).toBeNull();
    // Said once, in the strip above: no table of identical "never verified" rows.
    const region = within(tab).getByRole("region", { name: "Verification" });
    expect(within(region).queryByRole("table")).toBeNull();
    expect(region).toHaveTextContent("No verification is recorded for this policy");
    expect(within(tab).queryByText("never verified")).toBeNull();
  });

  it("is loud about a repository never verified while a sibling has been", async () => {
    const { panel } = await open(
      withRow(
        { lastVerified: "2026-09-07T04:00:00Z" },
        {
          verification: [
            { repository: "Repository/media/nas", lastVerified: "2026-09-07T04:00:00Z" },
            { repository: "ClusterRepository/shared", lastVerified: null },
          ],
        },
      ),
    );
    await userEvent.click(within(panel).getByRole("tab", { name: "Overview" }));
    const loud = within(within(panel).getByRole("tabpanel")).getByText("never verified");
    expect(loud.closest(".health")).toHaveAttribute("data-health", "failed");
  });
});
