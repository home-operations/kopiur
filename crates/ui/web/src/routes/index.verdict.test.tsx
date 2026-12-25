import { screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { problemBanner } from "../api/problem";
import type { OverviewView, SnapshotRow } from "../api/types";
import { jsonResponse, mockApi, mountApp } from "../test-utils";
import {
  NOW,
  allGood,
  calm,
  emptyOverview,
  quietPolicy,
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

function mount(over: Record<string, Response | ((url: URL) => Response)>) {
  mockApi({
    ...calm({ "/api/v1/overview": jsonResponse(emptyOverview) }),
    "/api/v1/status": jsonResponse(quietStatus),
    "/api/v1/repositories": jsonResponse([repo("nas", "healthy")]),
    "/api/v1/doctor": jsonResponse(allGood),
    ...over,
  });
  mountApp("/");
}

const tallies = (over: Partial<OverviewView["kinds"][number]>[]): OverviewView => ({
  ...emptyOverview,
  kinds: emptyOverview.kinds.map((k) => ({ ...k, ...over.find((o) => o.kind === k.kind) })),
});

describe("Overview — the verdict, scannable", () => {
  it("puts the state and a short headline on one line, and the counts as short facts", async () => {
    mount({
      "/api/v1/repositories": jsonResponse([repo("cold", "failed"), repo("nas", "healthy")]),
      "/api/v1/overview": jsonResponse(
        tallies([
          { kind: "restore", total: 2, byHealth: [{ health: "failed", count: 1 }] },
          { kind: "snapshotPolicy", total: 1, byHealth: [{ health: "failed", count: 1 }] },
        ]),
      ),
    });
    const verdict = await screen.findByRole("status", { name: "Vault verdict" });
    const line = await vi.waitFor(() => {
      const el = verdict.querySelector(".verdict__line");
      if (el === null || verdict.querySelector(".verdict__facts") === null) throw new Error("…");
      return el;
    });
    // One line: the lamp and the headline are siblings in it.
    expect(line.querySelector(".verdict__lamp")).toHaveTextContent("Failed");
    expect(line.querySelector(".verdict__text")).toHaveTextContent(/^Needs attention$/);
    const facts = Array.from(verdict.querySelectorAll(".verdict__facts > li")).map(
      (li) => li.textContent,
    );
    expect(facts).toEqual([
      "1 repository failed",
      "1 policy failed",
      "1 restore failed in the last 24h",
    ]);
    // Spoken once, as the sentence; the drawn pieces are not read again.
    expect(verdict.querySelector("p.visually-hidden")).toHaveTextContent(
      "Failed. Needs attention: 1 repository failed, 1 policy failed, 1 restore failed in the last 24h.",
    );
    expect(line).toHaveAttribute("aria-hidden", "true");
  });

  it("never leaves a red verdict without a line saying where to look", async () => {
    mount({
      "/api/v1/overview": jsonResponse(
        tallies([{ kind: "maintenance", total: 3, byHealth: [{ health: "failed", count: 2 }] }]),
      ),
    });
    const list = await screen.findByRole("list", { name: "Objects needing attention" });
    const link = await within(list).findByRole("link", { name: "2 more failed maintenance" });
    expect(link).toHaveAttribute("href", "/maintenance");
    expect(screen.queryByText("Nothing needs you")).toBeNull();
  });

  it("gives a failed snapshot the overview counts a row of its own", async () => {
    const bad: SnapshotRow = {
      namespace: "media",
      name: "nightly-bad",
      phase: "failed",
      pinned: false,
      startTime: "2026-09-08T11:00:00Z",
    };
    mount({
      "/api/v1/overview": jsonResponse(
        tallies([{ kind: "snapshot", total: 3, byHealth: [{ health: "failed", count: 1 }] }]),
      ),
      "/api/v1/snapshots": (url) =>
        jsonResponse({
          items: url.searchParams.get("phase") === "failed" ? [bad] : [],
          total: 1,
          offset: 0,
          limit: 25,
        }),
    });
    const list = await screen.findByRole("list", { name: "Objects needing attention" });
    expect(await within(list).findByRole("link", { name: "nightly-bad" })).toBeInTheDocument();
    expect(within(list).queryByText(/more failed/)).toBeNull();
  });

  it("gives a policy whose repository is missing a row that names it", async () => {
    mount({
      "/api/v1/policies": jsonResponse([
        {
          ...quietPolicy,
          name: "orphaned",
          health: "failed",
          missingRepositories: ["Repository/media/nas"],
        },
      ]),
      "/api/v1/overview": jsonResponse(
        tallies([{ kind: "snapshotPolicy", total: 1, byHealth: [{ health: "failed", count: 1 }] }]),
      ),
    });
    const list = await screen.findByRole("list", { name: "Objects needing attention" });
    const row = (await within(list).findByRole("link", { name: "orphaned" })).closest("li");
    expect(row).toHaveTextContent("Repository missing");
    expect(row).toHaveTextContent("Repository/media/nas does not exist");
    expect(within(list).queryByText(/more failed/)).toBeNull();
  });

  it("says quietly that some objects cannot be checked, and stays healthy", async () => {
    mount({
      "/api/v1/overview": jsonResponse(
        tallies([
          {
            kind: "snapshotPolicy",
            total: 2,
            byHealth: [{ health: "healthy", count: 1 }],
            notVisible: 1,
          },
        ]),
      ),
    });
    const verdict = await screen.findByRole("status", { name: "Vault verdict" });
    await vi.waitFor(() => {
      expect(verdict.querySelector(".verdict__lamp")).toHaveAttribute("data-health", "healthy");
    });
    expect(verdict.querySelector(".verdict__aside")).toHaveTextContent(
      "1 policy cannot be checked with your permissions.",
    );
    expect(verdict).not.toHaveTextContent(/unknown|Mostly healthy/);
  });
});
