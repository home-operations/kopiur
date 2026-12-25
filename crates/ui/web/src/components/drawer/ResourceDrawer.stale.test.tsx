import { act, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import type { PolicyDetail, Problem } from "../../api/types";
import { jsonResponse, mockApi, mountApp, problemResponse } from "../../test-utils";

const policy: PolicyDetail = {
  row: {
    readinessMode: "reconciled",
    namespace: "kopiur-dev",
    name: "app-data",
    repositories: ["Repository/kopiur-dev/dev-repo"],
    missingRepositories: [],
    notVisibleRepositories: [],
    health: "healthy",
    multiRepo: false,
    suspended: false,
    lastSuccessfulSnapshot: "2026-10-08T02:20:00Z",
    lastVerified: null,
    activeSnapshotCount: 4,
  },
  sources: [],
  verification: [],
  schedules: [],
  recentSnapshots: [],
  gates: [],
  conditions: [],
};

function problem(status: number): Problem {
  return {
    type: "urn:kopiur:problem:unavailable",
    title: "Unavailable",
    status,
    detail: "The apiserver did not answer.",
    what: "The apiserver did not answer.",
    why: "It may be restarting.",
    fix: "wait a moment and retry",
  };
}

const DETAIL = "/api/v1/policies/kopiur-dev/app-data";

/** Open the policy's drawer on a good read, then make the next read answer `status`. */
async function openThenFail(status: number) {
  let failing = false;
  mockApi({
    "/api/v1/policies": jsonResponse([policy.row]),
    [DETAIL]: () => (failing ? problemResponse(problem(status)) : jsonResponse(policy)),
  });
  const { client } = mountApp("/policies?inspect=snapshot-policy/kopiur-dev/app-data");
  const dialog = await screen.findByRole("dialog", { name: /app-data/ });
  await within(dialog).findByRole("button", { name: "Snapshot now" });
  failing = true;
  await act(() => client.refetchQueries({ queryKey: ["policies", "kopiur-dev", "app-data"] }));
  return { dialog, client, recover: () => (failing = false) };
}

describe("ResourceDrawer — a refresh that fails", () => {
  it("keeps the drawer, its actions and what it showed through a 503, and says the data is old", async () => {
    const { dialog, client, recover } = await openThenFail(503);
    const notice = await within(dialog).findByText(/Could not refresh; showing data from/);
    expect(notice).toHaveTextContent("The apiserver did not answer.");
    // The same drawer, not an error panel: its lamp and its actions are there.
    expect(within(dialog).getByRole("button", { name: "Snapshot now" })).toBeInTheDocument();
    expect(dialog.querySelector(".side-panel__status .health[data-health]")).not.toBeNull();
    expect(within(dialog).queryByText(/Could not load/)).toBeNull();
    // Retry asks again, and a good answer takes the notice away.
    recover();
    await act(async () => {
      within(dialog).getByRole("button", { name: "Retry" }).click();
      await client.refetchQueries({ queryKey: ["policies", "kopiur-dev", "app-data"] });
    });
    await waitFor(() => {
      expect(within(dialog).queryByText(/Could not refresh/)).toBeNull();
    });
  });

  it("replaces what it showed when the refresh says the resource is gone", async () => {
    const { dialog } = await openThenFail(404);
    expect(
      await within(dialog).findByText(/No SnapshotPolicy named app-data in kopiur-dev/),
    ).toBeInTheDocument();
    expect(within(dialog).queryByRole("button", { name: "Snapshot now" })).toBeNull();
  });

  it("replaces what it showed when the refresh is refused", async () => {
    const { dialog } = await openThenFail(403);
    await waitFor(() => {
      expect(dialog.querySelector('[data-state="not-permitted"]')).not.toBeNull();
    });
    expect(within(dialog).queryByRole("button", { name: "Snapshot now" })).toBeNull();
  });
});
