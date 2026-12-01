import { screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { formatTimestamp } from "../util/format";
import { problemBanner } from "../api/problem";
import {
  calledPaths,
  forbiddenProblem,
  jsonResponse,
  mockApi,
  mountApp,
  nth,
  problemResponse,
} from "../test-utils";
import {
  NOW,
  repo,
  repositories,
  status,
  doctor,
  allGood,
  emptyOverview,
  failingMaintenance,
  calm,
} from "../testing/overviewFixtures";

beforeEach(() => {
  problemBanner.dismiss();
  vi.useFakeTimers({ shouldAdvanceTime: true, now: new Date(NOW) });
});

afterEach(() => {
  vi.useRealTimers();
});

describe("Overview", () => {
  it("answers whether the data is safe, then shows the fleet by kind and what needs you", async () => {
    mockApi({
      ...calm({ "/api/v1/maintenance": jsonResponse([failingMaintenance]) }),
      "/api/v1/status": jsonResponse(status),
      "/api/v1/repositories": jsonResponse(repositories),
      "/api/v1/doctor": jsonResponse(doctor),
    });
    mountApp("/?namespace=media");

    // The verdict: worst thing first, in one sentence, on a lettered lamp.
    const verdict = await screen.findByRole("status", { name: "Vault verdict" });
    expect(verdict).toHaveTextContent(
      "Needs attention: 1 repository failed, 1 maintenance failed, 1 snapshot failed, 1 object stalled, 1 doctor check failing, 1 warning.",
    );
    expect(verdict.querySelector(".verdict__lamp")).toHaveAttribute("data-health", "failed");
    expect(verdict.querySelector("svg")).not.toBeNull();

    // The fleet by kind lives in the sidebar now: no section of its own here.
    expect(screen.queryByRole("region", { name: "Fleet by kind" })).toBeNull();
    const nav = screen.getByRole("navigation", { name: "Primary" });
    expect(
      await within(nav).findByRole("link", { name: "Snapshots", description: /1 failed/ }),
    ).toBeInTheDocument();
    expect(within(nav).getByRole("link", { name: "Repositories" })).toHaveAttribute(
      "href",
      "/repositories?health=failed&namespace=media",
    );

    // Below the verdict, two cards side by side with a handle between them:
    // what needs you first, then what has run.
    const split = screen.getByRole("group", { name: "Needs attention and recent activity" });
    const [first, second] = within(split).getAllByRole("region");
    expect(first).toHaveAccessibleName("Needs attention");
    expect(second).toHaveAccessibleName("Recent activity");
    expect(
      within(split).getByRole("separator", { name: "Resize the two columns" }),
    ).toBeInTheDocument();

    // What needs you: one row per object, worst first, whichever read
    // noticed it — the blocked snapshot is stalled AND named by the doctor,
    // and is shown once, with the doctor's account and the operator's fix.
    const attention = screen.getByRole("region", { name: "Needs attention" });
    const list = await within(attention).findByRole("list", { name: "Objects needing attention" });
    const rows = within(list).getAllByRole("listitem");
    expect(rows.map((r) => r.getAttribute("data-kind"))).toEqual([
      "snapshot",
      "repository",
      "maintenance",
    ]);
    const blocked = nth(rows, 0);
    expect(within(blocked).getByRole("link", { name: "nightly-1" })).toHaveAttribute(
      "href",
      expect.stringMatching(/inspect=snapshot%2Fmedia%2Fnightly-1$/),
    );
    // The whole row is the link: every row's name is the one stretched over it.
    for (const row of rows) {
      expect(row.querySelectorAll("a.row-link")).toHaveLength(1);
    }
    expect(blocked.querySelector(".health")).toHaveTextContent("Stuck");
    expect(blocked.querySelector(".attention-row__what")).toHaveTextContent(
      "blocked on MoverPermitted=False",
    );
    expect(blocked.querySelector(".finding__fix")).toHaveTextContent("annotate namespace media");
    expect(within(attention).getAllByText("nightly-1")).toHaveLength(1);
    expect(nth(rows, 1).querySelector(".health")).toHaveTextContent("Failed");
    expect(nth(rows, 2)).toHaveTextContent("2 quick maintenance runs in a row failed.");

    // No second and third style beside it: no stalled table, no check cards.
    expect(within(attention).queryByRole("table")).toBeNull();
    expect(within(attention).queryByRole("article")).toBeNull();
    expect(within(attention).getByRole("link", { name: /full doctor report/ })).toHaveAttribute(
      "href",
      "/doctor?namespace=media",
    );

    // Every read carried the namespace.
    const paths = calledPaths();
    expect(paths).toContain("/api/v1/status?namespace=media");
    expect(paths).toContain("/api/v1/repositories?namespace=media");
    expect(paths).toContain("/api/v1/overview?namespace=media");

    // The landing page asks for a subset, not the whole suite: running it all
    // here meant a dryRun create through the admission chain, a Secret read
    // per credential reference across the fleet and a cluster-wide Events
    // list, on every visit and again whenever the tab regained focus.
    const doctorPath = nth(
      paths.filter((p) => p.startsWith("/api/v1/doctor")),
      0,
    );
    const asked = new URL(doctorPath, "http://localhost").searchParams.get("checks");
    expect(asked).not.toBeNull();
    const askedFor = (asked ?? "").split(",");
    expect(askedFor).toContain("no-stuck-work");
    expect(askedFor).toContain("recent-failures");
    expect(askedFor).toContain("repositories-ready");
    expect(askedFor).not.toContain("webhook-admits");
    expect(askedFor).not.toContain("credentials-present");
    expect(askedFor).not.toContain("recent-warnings");
  });

  it("lists every run, newest first, beside what needs you — and names a read it could not make", async () => {
    mockApi({
      ...calm({
        "/api/v1/snapshots": jsonResponse({
          items: [
            {
              namespace: "media",
              name: "nightly-2",
              phase: "succeeded",
              policy: "nightly",
              repository: "Repository/media/nas",
              startTime: "2026-09-08T11:00:00Z",
              endTime: "2026-09-08T11:00:20Z",
              pinned: false,
            },
          ],
          total: 1,
          offset: 0,
          limit: 25,
        }),
        "/api/v1/maintenance": jsonResponse([failingMaintenance]),
        "/api/v1/restores": problemResponse(
          forbiddenProblem("Listing restores was refused.", "/api/v1/restores"),
        ),
      }),
      "/api/v1/status": jsonResponse(status),
      "/api/v1/repositories": jsonResponse(repositories),
      "/api/v1/doctor": jsonResponse(allGood),
    });
    mountApp("/?namespace=media");
    const recent = await screen.findByRole("region", { name: "Recent activity" });
    const runs = await within(recent).findByRole("list", { name: "Recent runs" });
    const rows = within(runs).getAllByRole("listitem");
    expect(rows.map((r) => r.getAttribute("data-kind"))).toEqual([
      "snapshot",
      "maintenance",
      "maintenance",
    ]);
    expect(within(nth(rows, 0)).getByRole("link", { name: "nightly-2" })).toHaveAttribute(
      "href",
      expect.stringMatching(/inspect=snapshot%2Fmedia%2Fnightly-2/),
    );
    expect(nth(rows, 0)).toHaveTextContent("nightly → nas");
    expect(nth(rows, 1)).toHaveTextContent("Quick maintenance of cold");
    expect(nth(rows, 1).querySelector(".health")).toHaveTextContent("Failed");
    expect(recent.querySelector('[data-state="not-permitted"]')).not.toBeNull();
  });

  it("reads as calm when everything is healthy, and says nothing needs you", async () => {
    mockApi({
      ...calm({ "/api/v1/overview": jsonResponse(emptyOverview) }),
      "/api/v1/status": jsonResponse({
        now: NOW,
        report: {
          ...(status.report as object),
          stalled: [],
          inFlight: { snapshots: 0, restores: 0 },
        },
      }),
      "/api/v1/repositories": jsonResponse([repo("nas", "healthy"), repo("offsite", "healthy")]),
      "/api/v1/doctor": jsonResponse(allGood),
    });
    mountApp("/");
    const verdict = await screen.findByRole("status", { name: "Vault verdict" });
    expect(verdict).toHaveTextContent(
      "All 2 repositories healthy, nothing stalled, no failing checks.",
    );
    expect(verdict.querySelector(".verdict__lamp")).toHaveAttribute("data-health", "healthy");
    const attention = screen.getByRole("region", { name: "Needs attention" });
    expect(await within(attention).findByRole("status")).toHaveTextContent("Nothing needs you");
    expect(within(attention).queryByRole("article")).toBeNull();
  });

  it("is not healthy beside a failed snapshot tile, and does not say nothing needs you", async () => {
    mockApi({
      ...calm(),
      "/api/v1/status": jsonResponse({
        now: NOW,
        report: {
          ...(status.report as object),
          stalled: [],
          inFlight: { snapshots: 0, restores: 0 },
        },
      }),
      "/api/v1/repositories": jsonResponse([repo("nas", "healthy"), repo("offsite", "healthy")]),
      "/api/v1/doctor": jsonResponse(allGood),
    });
    mountApp("/");
    const verdict = await screen.findByRole("status", { name: "Vault verdict" });
    await waitFor(() => {
      expect(verdict.querySelector(".verdict__lamp")).toHaveAttribute("data-health", "failed");
    });
    expect(verdict).toHaveTextContent("1 snapshot failed");
    expect(screen.queryByText("Nothing needs you")).toBeNull();
  });

  it("puts when an object went wrong beside its pill, and the instant on hover", async () => {
    const since = "2026-09-08T11:55:00+00:00";
    mockApi({
      ...calm(),
      "/api/v1/status": jsonResponse({
        now: NOW,
        report: {
          ...(status.report as object),
          stalled: [],
          inFlight: { snapshots: 0, restores: 0 },
        },
      }),
      "/api/v1/repositories": jsonResponse([repo("cold", "failed", { failingSince: since })]),
      "/api/v1/doctor": jsonResponse(allGood),
    });
    mountApp("/");
    const list = await screen.findByRole("list", { name: "Objects needing attention" });
    const time = await within(list).findByText("5m ago");
    expect(time.tagName).toBe("TIME");
    expect(time).toHaveAttribute("title", formatTimestamp(since));
  });
});
