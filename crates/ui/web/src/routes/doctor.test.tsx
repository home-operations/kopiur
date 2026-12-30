import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { problemBanner } from "../api/problem";
import type { DoctorReportView } from "../api/types";
import {
  calledPaths,
  fetchMock,
  forbiddenProblem,
  jsonResponse,
  mockApi,
  mountApp,
  nth,
  problemResponse,
} from "../test-utils";
import { serverReport } from "../testing/doctorFixture";

const NOW = "2026-09-08T12:00:00Z";

/**
 * The console user's report exactly as the server emits it (see
 * `../testing/doctorFixture`), run thirty seconds before this test's clock.
 */
const report: DoctorReportView = { ...serverReport, ranAt: "2026-09-08T11:59:30Z" };

/** Opens the Run doctor button's options. */
async function openOptions(user: ReturnType<typeof userEvent.setup>) {
  await user.click(screen.getByRole("button", { name: "Run doctor" }));
  return screen.getByRole("dialog", { name: "Doctor options" });
}

beforeEach(() => {
  problemBanner.dismiss();
  vi.useFakeTimers({ shouldAdvanceTime: true, now: new Date(NOW) });
});

afterEach(() => {
  vi.useRealTimers();
});

/** The report, once its checks are on screen. */
const report_ = () => screen.findByRole("region", { name: "Passing checks" });

/** One row per check, problems first. */
const checkRows = () => Array.from(document.querySelectorAll<HTMLElement>(".doctor-check"));

describe("Doctor", () => {
  it("renders one row per check, a summary counted from the rows, and passes the windows through in seconds", async () => {
    mockApi({ "/api/v1/doctor": jsonResponse(report) });
    mountApp("/doctor?namespace=media&stuckThreshold=2h&failureLookback=24h");

    await report_();
    expect(checkRows()).toHaveLength(11);
    // Problems first, then the passes as a compact list of their own.
    const attention = screen.getByRole("region", { name: "Checks that need attention" });
    const passing = screen.getByRole("region", { name: "Passing checks" });
    expect(attention.querySelectorAll(".doctor-check")).toHaveLength(4);
    expect(passing.querySelectorAll(".doctor-check--pass")).toHaveLength(7);
    expect(
      attention.compareDocumentPosition(passing) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(passing.querySelector(".finding")).toBeNull();
    const summary = screen.getByRole("status", { name: "Doctor verdict" });
    // Three checks the viewer may not run are counted as that, not as cluster
    // warnings; `credentials-present` passes on the controller's connect.
    expect(summary).toHaveTextContent("11 checks: 7 pass, 0 warn, 1 fail, 3 not permitted");
    expect(summary.querySelector(".verdict__lamp")).toHaveAttribute("data-health", "failed");
    expect(screen.getByText(/ran 30s ago/)).toBeInTheDocument();

    // The options are behind the one Run doctor button, and reflect the URL,
    // which is the state.
    expect(screen.queryByRole("dialog", { name: "Doctor options" })).toBeNull();
    const options = await openOptions(userEvent.setup({ advanceTimers: vi.advanceTimersByTime }));
    // The namespace is picked, like the shell's scope, not typed blind.
    expect(within(options).getByRole("button", { name: "Namespace: media" })).toBeInTheDocument();
    expect(within(options).getByRole("textbox", { name: "Stuck threshold" })).toHaveValue("2h");
    expect(within(options).getByRole("textbox", { name: "Failure lookback" })).toHaveValue("24h");

    // A namespaced run says which checks the namespace moved.
    const rows = checkRows();
    const rowOf = (id: string) => {
      const row = rows.find((r) => r.querySelector(".doctor-checks__id")?.textContent === id);
      if (row === undefined) throw new Error(`no row for ${id}`);
      return row;
    };
    expect(rowOf("crds-installed")).toHaveTextContent(/installation-wide/);
    expect(rowOf("no-stuck-work")).toHaveTextContent("scoped to media");
    // `webhook-admits`: the viewer may not create SnapshotPolicies.
    expect(rowOf("webhook-admits")).toHaveAttribute("data-not-permitted", "true");
    expect(rowOf("webhook-admits")).toHaveTextContent(
      "you may not create snapshotpolicies in namespace kopiur-system",
    );
    // `credentials-present`: a pass, with the server's note.
    expect(rowOf("credentials-present").querySelector(".health")).toHaveAttribute(
      "data-health",
      "healthy",
    );
    expect(rowOf("credentials-present")).toHaveTextContent("the controller connected with it");
    expect(rowOf("no-stuck-work").querySelector(".fix-plate")).toHaveTextContent(
      "run the command in the condition message above",
    );

    // This screen is the full report, so it names no subset: `checks` absent
    // runs all ten, and an absent row here would read as a check that passed.
    expect(calledPaths()).toContain(
      "/api/v1/doctor?namespace=media&stuckThreshold=7200&failureLookback=86400",
    );
    expect(calledPaths().filter((p) => p.includes("checks="))).toHaveLength(0);
    expect(screen.getByRole("link", { name: /gate registry/i })).toHaveAttribute(
      "href",
      "/gates?namespace=media",
    );
  });

  it("has one Run doctor button, under the verdict, and no settings form on the page", async () => {
    mockApi({ "/api/v1/doctor": jsonResponse(report) });
    mountApp("/doctor");
    await report_();
    expect(screen.queryByRole("form", { name: "Doctor controls" })).toBeNull();
    expect(screen.queryByRole("button", { name: /Run again/ })).toBeNull();
    const run = screen.getAllByRole("button", { name: "Run doctor" });
    expect(run).toHaveLength(1);
    const verdict = screen.getByRole("status", { name: "Doctor verdict" });
    expect(
      verdict.compareDocumentPosition(nth(run, 0)) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  it("runs again with the same settings when nothing was changed", async () => {
    mockApi({ "/api/v1/doctor": jsonResponse(report) });
    mountApp("/doctor?stuckThreshold=2h");
    await report_();
    const asked = () => calledPaths().filter((p) => p.startsWith("/api/v1/doctor")).length;
    const before = asked();
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
    const options = await openOptions(user);
    await user.click(within(options).getByRole("button", { name: "Run" }));
    expect(screen.queryByRole("dialog", { name: "Doctor options" })).toBeNull();
    await vi.waitFor(() => {
      expect(asked()).toBe(before + 1);
    });
    expect(calledPaths().at(-1)).toBe("/api/v1/doctor?stuckThreshold=7200");
  });

  it("re-runs with new windows from the options and refuses a duration the server would refuse", async () => {
    mockApi({ "/api/v1/doctor": jsonResponse(report) });
    mountApp("/doctor");
    await report_();
    expect(calledPaths()).toContain("/api/v1/doctor");

    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
    const options = await openOptions(user);
    const stuck = within(options).getByRole("textbox", { name: "Stuck threshold" });
    await user.clear(stuck);
    await user.type(stuck, "1d");
    await user.click(within(options).getByRole("button", { name: "Run" }));
    // Refused before it leaves: the options stay open and say why.
    expect(stuck).toHaveAttribute("aria-invalid", "true");
    expect(within(options).getByText(/like 90s, 30m or 1h/)).toBeInTheDocument();
    expect(calledPaths().filter((p) => p.includes("stuckThreshold"))).toHaveLength(0);

    await user.clear(stuck);
    await user.type(stuck, "30m");
    await user.click(within(options).getByRole("button", { name: "Namespace: all namespaces" }));
    const picker = screen.getByRole("dialog", { name: "Choose the namespace" });
    await user.type(within(picker).getByRole("searchbox", { name: "Filter namespaces" }), "prod");
    await user.click(within(picker).getByRole("button", { name: /^prod/ }));
    // Choosing closes the picker only; the options stay open to run.
    expect(screen.getByRole("dialog", { name: "Doctor options" })).toBeInTheDocument();
    await user.click(within(options).getByRole("button", { name: "Run" }));
    await vi.waitFor(() => {
      expect(calledPaths()).toContain("/api/v1/doctor?namespace=prod&stuckThreshold=1800");
    });
    expect(screen.queryByRole("dialog", { name: "Doctor options" })).toBeNull();
  });

  it("never sends a window the server would refuse, even from the URL", async () => {
    // `parseGoDuration("0")` is 0 and `withQuery` keeps a 0, so the old
    // `validateSearch` let `?stuckThreshold=0` through to a handler that
    // 400s it ("must be a positive number of seconds"). The same held for a
    // window longer than the year `window()` caps at.
    mockApi({ "/api/v1/doctor": jsonResponse(report) });
    mountApp("/doctor?stuckThreshold=0&failureLookback=99999h");
    await report_();
    expect(calledPaths().filter((p) => p.includes("stuckThreshold"))).toHaveLength(0);
    expect(calledPaths().filter((p) => p.includes("failureLookback"))).toHaveLength(0);
    const options = await openOptions(userEvent.setup({ advanceTimers: vi.advanceTimersByTime }));
    expect(within(options).getByRole("textbox", { name: "Stuck threshold" })).toHaveAttribute(
      "aria-invalid",
      "true",
    );
    expect(within(options).getByText(/more than zero seconds/)).toBeInTheDocument();
    expect(within(options).getByText(/at most a year/)).toBeInTheDocument();
  });

  it("shows a window a shared link asked for that it could not use, rather than dropping it", async () => {
    // `/doctor?stuckThreshold=1d` used to be discarded in silence: the
    // control rendered empty and the report answered about the default, so a
    // bookmarked link reported on a window its reader never chose.
    mockApi({ "/api/v1/doctor": jsonResponse(report) });
    mountApp("/doctor?stuckThreshold=1d");
    await report_();
    const options = await openOptions(userEvent.setup({ advanceTimers: vi.advanceTimersByTime }));
    const stuck = within(options).getByRole("textbox", { name: "Stuck threshold" });
    expect(stuck).toHaveValue("1d");
    expect(stuck).toHaveAttribute("aria-invalid", "true");
    expect(within(options).getByText(/like 90s, 30m or 1h/)).toBeInTheDocument();
    // And the page says which window actually ran.
    expect(screen.getByText(/ran with the default/)).toHaveTextContent("1h");
    expect(calledPaths().filter((p) => p.includes("stuckThreshold"))).toHaveLength(0);
  });

  it("renders the not-permitted state for a 403", async () => {
    mockApi({
      "/api/v1/doctor": problemResponse(forbiddenProblem("Doctor was refused.", "/api/v1/doctor")),
    });
    mountApp("/doctor");
    const region = await screen.findByRole("region", { name: "Doctor checks" });
    expect(await within(region).findByRole("alert")).toHaveTextContent("kopiur-ui-viewer");
    expect(region.querySelector('[data-state="not-permitted"]')).not.toBeNull();
    expect(within(region).queryByRole("button", { name: "Retry" })).toBeNull();
  });

  it("renders the error state with a retry for any other failure", async () => {
    mockApi({
      "/api/v1/doctor": new Response("<html>gateway</html>", {
        status: 502,
        headers: { "content-type": "text/html" },
      }),
    });
    mountApp("/doctor");
    const region = await screen.findByRole("region", { name: "Doctor checks" });
    expect(await within(region).findByRole("alert")).toHaveTextContent("answered 502");
    expect(within(region).getByRole("button", { name: "Retry" })).toBeInTheDocument();
  });

  it("renders the empty state when no check ran", async () => {
    mockApi({ "/api/v1/doctor": jsonResponse({ ranAt: NOW, exitCode: 0, checks: [] }) });
    mountApp("/doctor");
    const region = await screen.findByRole("region", { name: "Doctor checks" });
    const title = await within(region).findByText("No checks ran");
    expect(title.closest('[role="status"]')).toHaveTextContent("not that all passed");
  });

  it("shows a skeleton while the report is running", async () => {
    fetchMock.resetMocks();
    fetchMock.mockResponse(() => new Promise<Response>(() => undefined));
    mountApp("/doctor");
    const region = await screen.findByRole("region", { name: "Doctor checks" });
    expect(within(region).getByRole("status", { busy: true })).toHaveTextContent(
      "Loading the doctor report",
    );
    // The one button says a run is under way and will not start another.
    const running = screen.getByRole("button", { name: "Running…" });
    expect(running).toHaveAttribute("aria-disabled", "true");
  });
});
