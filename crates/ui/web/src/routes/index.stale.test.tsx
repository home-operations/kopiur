import { act, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { problemBanner } from "../api/problem";
import type { RestoreRow } from "../api/types";
import { jsonResponse, mockApi, mountApp, problemResponse } from "../test-utils";
import {
  NOW,
  allGood,
  calm,
  emptyOverview,
  refreshProblem,
  repo,
  status,
} from "../testing/overviewFixtures";

beforeEach(() => {
  problemBanner.dismiss();
  vi.useFakeTimers({ shouldAdvanceTime: true, now: new Date(NOW) });
});

afterEach(() => {
  vi.useRealTimers();
});

const quietStatus = {
  now: NOW,
  report: { ...(status.report as object), stalled: [], inFlight: { snapshots: 0, restores: 0 } },
};

const restore: RestoreRow = {
  namespace: "media",
  name: "bring-back",
  phase: "completed",
  targetKind: "Pvc",
  claims: [],
  endTime: "2026-09-08T11:00:00Z",
};

/** Load the overview on good reads, then make the next read of `path` answer `code`. */
async function loadThenFail(path: string, key: string, code: number) {
  let failing = false;
  const good: Record<string, unknown> = {
    "/api/v1/repositories": [repo("cold", "failed"), repo("nas", "healthy")],
    "/api/v1/restores": [restore],
  };
  mockApi({
    ...calm({ "/api/v1/overview": jsonResponse(emptyOverview) }),
    "/api/v1/status": jsonResponse(quietStatus),
    "/api/v1/doctor": jsonResponse(allGood),
    "/api/v1/repositories": jsonResponse(good["/api/v1/repositories"]),
    "/api/v1/restores": jsonResponse(good["/api/v1/restores"]),
    [path]: () => (failing ? problemResponse(refreshProblem(code)) : jsonResponse(good[path])),
  });
  const { client } = mountApp("/");
  const attention = await screen.findByRole("region", { name: "Needs attention" });
  await within(attention).findByRole("link", { name: "cold" });
  const activity = screen.getByRole("region", { name: "Recent activity" });
  await within(activity).findByRole("link", { name: "bring-back" });
  failing = true;
  await act(() => client.refetchQueries({ queryKey: [key] }));
  const verdict = screen.getByRole("status", { name: "Vault verdict" });
  return { attention, activity, verdict };
}

describe("Overview — a refresh that fails", () => {
  it("keeps what needs attention and the verdict through a 503, and says the data is old", async () => {
    const { attention, verdict } = await loadThenFail("/api/v1/repositories", "repositories", 503);
    expect(
      await within(attention).findByText(/Could not refresh; showing data from/),
    ).toHaveTextContent("The apiserver did not answer.");
    expect(within(attention).getByRole("link", { name: "cold" })).toBeInTheDocument();
    expect(verdict).toHaveTextContent("1 repository failed");
    expect(verdict.querySelector(".verdict__lamp")).toHaveAttribute("data-health", "failed");
    expect(within(attention).queryByText(/Could not load/)).toBeNull();
  });

  it("drops the rows and the verdict's claim when the refresh is refused", async () => {
    const { attention, verdict } = await loadThenFail("/api/v1/repositories", "repositories", 403);
    await waitFor(() => {
      expect(within(attention).queryByRole("link", { name: "cold" })).toBeNull();
    });
    expect(attention.querySelector('[data-state="not-permitted"]')).not.toBeNull();
    expect(within(attention).queryByText(/Could not refresh/)).toBeNull();
    // Nothing the caller may no longer read is still counted, or called fine.
    expect(verdict).not.toHaveTextContent("1 repository failed");
    expect(verdict).toHaveTextContent("the repositories did not load");
    expect(verdict.querySelector(".verdict__lamp")).toHaveAttribute("data-health", "unknown");
    expect(screen.queryByText("Nothing needs you")).toBeNull();
  });

  it("keeps the runs through a 503 on one of their reads", async () => {
    const { activity } = await loadThenFail("/api/v1/restores", "restores", 503);
    expect(
      await within(activity).findByText(/Could not refresh; showing data from/),
    ).toBeInTheDocument();
    expect(within(activity).getByRole("link", { name: "bring-back" })).toBeInTheDocument();
  });

  it("takes a refused read's runs away, and names the read", async () => {
    const { activity } = await loadThenFail("/api/v1/restores", "restores", 403);
    await waitFor(() => {
      expect(within(activity).queryByRole("link", { name: "bring-back" })).toBeNull();
    });
    expect(activity.querySelector('[data-state="not-permitted"]')).not.toBeNull();
  });
});
