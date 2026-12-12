import { screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { problemBanner } from "../api/problem";
import { jsonResponse, mockApi, mountApp } from "../test-utils";
import { NOW, repo, status, allGood, emptyOverview, calm } from "../testing/overviewFixtures";

/**
 * #871: a status report section the server left out because the caller may
 * not list that kind (a 403 on maintenances) is named on the overview — never
 * silently missing from a stalled list that would then look complete.
 */

beforeEach(() => {
  problemBanner.dismiss();
  vi.useFakeTimers({ shouldAdvanceTime: true, now: new Date(NOW) });
});

afterEach(() => {
  vi.useRealTimers();
});

const NOTE =
  "maintenances (forbidden): your credentials may not list maintenances (403), so this report " +
  "cannot say whether any exist or are stalled. Grant `list` on " +
  "maintenances.kopiur.home-operations.com to see them";

describe("Overview — sections the status report could not read", () => {
  it("says which kind is not shown, quietly, under the page", async () => {
    mockApi({
      ...calm({ "/api/v1/overview": jsonResponse(emptyOverview) }),
      "/api/v1/status": jsonResponse({
        now: NOW,
        report: { ...(status.report as object), notes: [NOTE] },
      }),
      "/api/v1/repositories": jsonResponse([repo("nas", "healthy")]),
      "/api/v1/doctor": jsonResponse(allGood),
    });
    mountApp("/");
    const notShown = await screen.findByRole("note", { name: "Not shown" });
    expect(within(notShown).getByText(/^Not shown:/)).toBeInTheDocument();
    expect(notShown).toHaveTextContent("maintenances (forbidden)");
  });

  it("renders nothing when the report left nothing out", async () => {
    mockApi({
      ...calm({ "/api/v1/overview": jsonResponse(emptyOverview) }),
      "/api/v1/status": jsonResponse(status),
      "/api/v1/repositories": jsonResponse([repo("nas", "healthy")]),
      "/api/v1/doctor": jsonResponse(allGood),
    });
    mountApp("/");
    await screen.findByRole("status", { name: "Vault verdict" });
    expect(screen.queryByRole("note", { name: "Not shown" })).toBeNull();
  });
});
