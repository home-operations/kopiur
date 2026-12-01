import { screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { problemBanner } from "../api/problem";
import type { DoctorReportView } from "../api/types";
import {
  fetchMock,
  forbiddenProblem,
  jsonResponse,
  mockApi,
  mountApp,
  problemResponse,
} from "../test-utils";
import { credentialsNotPermitted, serverCheck } from "../testing/doctorFixture";
import {
  NOW,
  repo,
  repositories,
  status,
  allGood,
  emptyOverview,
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
  it("never says nothing needs you when the policies read was refused, and says it did not load", async () => {
    mockApi({
      ...calm({
        "/api/v1/overview": jsonResponse(emptyOverview),
        "/api/v1/policies": problemResponse(
          forbiddenProblem("Listing policies was refused.", "/api/v1/policies"),
        ),
      }),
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
    const attention = await screen.findByRole("region", { name: "Needs attention" });
    expect(await within(attention).findByText(/Listing policies was refused/)).toBeInTheDocument();
    const verdict = screen.getByRole("status", { name: "Vault verdict" });
    expect(verdict.querySelector(".verdict__lamp")).not.toHaveAttribute("data-health", "healthy");
    expect(verdict).toHaveTextContent("the policies");
    expect(within(attention).queryByText("Nothing needs you")).toBeNull();
  });

  it("never calls an empty scope healthy", async () => {
    mockApi({
      ...calm({
        "/api/v1/overview": jsonResponse(emptyOverview),
        "/api/v1/policies": jsonResponse([]),
      }),
      "/api/v1/status": jsonResponse({
        now: NOW,
        report: {
          repositories: [],
          policies: [],
          schedules: [],
          snapshotReplications: [],
          inFlight: { snapshots: 0, restores: 0 },
          stalled: [],
        },
      }),
      "/api/v1/repositories": jsonResponse([]),
      "/api/v1/doctor": jsonResponse(allGood),
    });
    mountApp("/?namespace=empty");
    const verdict = await screen.findByRole("status", { name: "Vault verdict" });
    expect(verdict).toHaveTextContent("No repositories in scope");
    expect(verdict.querySelector(".verdict__lamp")).toHaveAttribute("data-health", "unknown");
    const nav = screen.getByRole("navigation", { name: "Primary" });
    expect(
      await within(nav).findByRole("link", { name: "Repositories", description: "none in scope" }),
    ).toBeInTheDocument();
  });

  it("says once, in its place, that the fleet overview was refused — and the verdict cannot be green", async () => {
    mockApi({
      ...calm({
        "/api/v1/overview": problemResponse(
          forbiddenProblem("Listing kopiur objects was refused.", "/api/v1/overview"),
        ),
      }),
      "/api/v1/status": jsonResponse({
        ...status,
        report: { ...(status.report as object), stalled: [] },
      }),
      "/api/v1/repositories": jsonResponse([repo("nas", "healthy")]),
      "/api/v1/doctor": jsonResponse(allGood),
    });
    mountApp("/");
    const verdict = await screen.findByRole("status", { name: "Vault verdict" });
    expect(verdict).toHaveTextContent("did not load");
    expect(verdict.querySelector(".verdict__lamp")).not.toHaveAttribute("data-health", "healthy");
    // Said where it matters — under what needs you — and the sidebar draws no
    // counts it could not read.
    const attention = screen.getByRole("region", { name: "Needs attention" });
    expect(attention.querySelector('[data-state="not-permitted"]')).not.toBeNull();
    expect(within(attention).queryByRole("button", { name: "Retry" })).toBeNull();
    const nav = screen.getByRole("navigation", { name: "Primary" });
    expect(nav.querySelector(".nav-item__count")).toBeNull();
  });

  it("renders the status report's refusal where the stalled objects would be", async () => {
    mockApi({
      ...calm(),
      "/api/v1/status": problemResponse(
        forbiddenProblem("Listing repositories was refused.", "/api/v1/status"),
      ),
      "/api/v1/repositories": jsonResponse(repositories),
      "/api/v1/doctor": jsonResponse(allGood),
    });
    mountApp("/");
    const verdict = await screen.findByRole("status", { name: "Vault verdict" });
    // What did load still counts — a failed repository outranks a missing report.
    expect(verdict).toHaveTextContent("Needs attention");
    expect(verdict).toHaveTextContent("The status report did not load.");
    const attention = screen.getByRole("region", { name: "Needs attention" });
    expect(attention.querySelector('[data-state="not-permitted"]')).not.toBeNull();
    expect(within(attention).getByRole("alert")).toHaveTextContent("kopiur-ui-viewer");
    expect(within(attention).queryByRole("button", { name: "Retry" })).toBeNull();
    expect(screen.getAllByRole("alert")).toHaveLength(1);
  });

  it("renders the error state with a retry for any other failure", async () => {
    mockApi({
      ...calm(),
      "/api/v1/status": jsonResponse(status),
      "/api/v1/repositories": new Response("<html>gateway</html>", {
        status: 502,
        headers: { "content-type": "text/html" },
      }),
      "/api/v1/doctor": jsonResponse(allGood),
    });
    mountApp("/");
    const attention = await screen.findByRole("region", { name: "Needs attention" });
    expect(await within(attention).findByRole("alert")).toHaveTextContent("answered 502");
    expect(within(attention).getByRole("button", { name: "Retry" })).toBeInTheDocument();
    const verdict = screen.getByRole("status", { name: "Vault verdict" });
    expect(verdict).toHaveTextContent("did not load");
  });

  it("shows skeletons, not spinners, while the answers are on their way", async () => {
    fetchMock.resetMocks();
    fetchMock.mockResponse(() => new Promise<Response>(() => undefined));
    mountApp("/");
    const busy = await screen.findAllByRole("status", { busy: true });
    expect(busy.length).toBeGreaterThanOrEqual(2);
    expect(document.querySelector(".spinner")).toBeNull();
    expect(screen.getByRole("status", { name: "Vault verdict" })).toHaveTextContent(
      "Checking the vault",
    );
  });

  it("tells a read-only viewer their permissions blocked two checks, not that the cluster is degraded", async () => {
    // Every check that could run passed; the other two are the server's
    // `NotPermitted` rows (`../testing/doctorFixture`): the console asked the
    // cluster as this user and was refused.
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
      "/api/v1/repositories": jsonResponse([repo("nas", "healthy")]),
      "/api/v1/doctor": jsonResponse({
        ranAt: NOW,
        exitCode: 0,
        checks: [
          serverCheck("crds-installed"),
          serverCheck("repositories-ready"),
          serverCheck("webhook-admits"),
          credentialsNotPermitted,
        ],
      } satisfies DoctorReportView),
    });
    mountApp("/");
    const verdict = await screen.findByRole("status", { name: "Vault verdict" });
    expect(verdict).toHaveTextContent(
      "Cannot fully check: 2 doctor checks could not run with your permissions.",
    );
    expect(verdict.querySelector(".verdict__lamp")).toHaveAttribute("data-health", "unknown");
    expect(verdict).not.toHaveTextContent(/warning/);
  });

  it("survives a report this bundle cannot read and says it was incomplete", async () => {
    mockApi({
      ...calm(),
      "/api/v1/status": jsonResponse({ now: NOW, report: "not-the-report" }),
      "/api/v1/repositories": jsonResponse(repositories),
      "/api/v1/doctor": jsonResponse(allGood),
    });
    mountApp("/");
    await screen.findByRole("status", { name: "Vault verdict" });
    expect(screen.getByText(/could not read part of the status report/)).toBeInTheDocument();
    // The sidebar's counts do not depend on the report.
    const nav = screen.getByRole("navigation", { name: "Primary" });
    expect(
      await within(nav).findByRole("link", { name: "Snapshots", description: /1 failed/ }),
    ).toBeInTheDocument();
  });
});
