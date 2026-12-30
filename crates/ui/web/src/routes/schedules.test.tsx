import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import type { ActionReceipt, ScheduleRow, SuspendBody } from "../api/types";
import {
  bodyRows,
  calledPaths,
  fetchMock,
  forbiddenProblem,
  jsonResponse,
  meWith,
  mockApi,
  mountApp,
  notifications,
  nth,
  problemResponse,
  sentBody,
  unletteredLamps,
} from "../test-utils";

const SUSPEND = "/api/v1/actions/suspend";

const rows: ScheduleRow[] = [
  {
    readinessMode: "reconciled",
    namespace: "media",
    name: "nightly-cron",
    policy: "nightly",
    policySelector: null,
    cron: "H 2 * * *",
    timezone: "Europe/Berlin",
    suspended: false,
    lastFire: "2026-09-09T02:17:00Z",
    nextFire: "2026-09-10T02:17:00Z",
    lastSnapshot: "nightly-20260909",
    gates: [],
    consecutiveFailures: 0,
  },
  {
    readinessMode: "reconciled",
    namespace: "prod",
    name: "gold-cron",
    policy: null,
    policySelector: "tier=gold",
    cron: "0 3 * * *",
    timezone: null,
    suspended: false,
    lastFire: null,
    nextFire: null,
    lastSnapshot: null,
    gates: [],
    consecutiveFailures: 3,
  },
];

const receipt: ActionReceipt = {
  kind: "SnapshotSchedule",
  created: [],
  requestedAt: null,
  note: "SnapshotSchedule/nightly-cron in namespace media is now suspended",
};

function table() {
  return screen.findByRole("table", { name: "Schedules" });
}

describe("Schedules", () => {
  it("shows the cron as written, jitter token and timezone included", async () => {
    mockApi({ "/api/v1/schedules": jsonResponse(rows) });
    mountApp("/schedules");
    const body = bodyRows(await table());
    expect(nth(body, 0)).toHaveTextContent("H 2 * * * (Europe/Berlin)");
    expect(nth(body, 1)).toHaveTextContent("0 3 * * *");
  });

  it("links a named policy and marks a selector as one", async () => {
    mockApi({ "/api/v1/schedules": jsonResponse(rows) });
    mountApp("/schedules");
    const body = bodyRows(await table());
    const policy = within(nth(body, 0)).getByRole("link", { name: /SnapshotPolicy.*nightly/ });
    expect(policy.getAttribute("href")).toMatch(/inspect=snapshot-policy%2Fmedia%2Fnightly$/);
    expect(policy).toHaveAttribute("data-kind", "snapshot-policy");
    expect(nth(body, 0)).toHaveAttribute("data-kind", "snapshot-schedule");
    expect(nth(body, 1)).toHaveTextContent("tier=gold");
    // A word, not a sentence under every selector; the sentence is its title.
    expect(within(nth(body, 1)).getByText("selector")).toHaveAttribute(
      "title",
      expect.stringContaining("membership follows the policies' labels"),
    );
  });

  it("says a schedule has never fired, and lamps a failure run under its own count", async () => {
    mockApi({ "/api/v1/schedules": jsonResponse(rows) });
    mountApp("/schedules");
    const body = bodyRows(await table());
    expect(within(nth(body, 1)).getByText("never fired")).toBeInTheDocument();
    // The State column is a column of lamps — the row beside this one shows
    // the suspended lamp — so the loudest value in it is a lamp too. It was
    // the failed ink on bare text, which said "this schedule is failing" by
    // hue and nothing else.
    const lamp = within(nth(body, 1)).getByText("3 failed runs").closest(".health");
    expect(lamp).toHaveAttribute("data-health", "failed");
    expect(lamp?.querySelector("svg")).not.toBeNull();
    // The count keeps its own wording: a schedule publishes no health, so
    // nothing here announces a verdict the operator never wrote.
    expect(lamp).not.toHaveTextContent("(Failed)");
  });

  it("leaves no health colour on this screen carried by hue alone", async () => {
    mockApi({ "/api/v1/schedules": jsonResponse(rows) });
    mountApp("/schedules");
    await table();
    expect(unletteredLamps(document.body)).toEqual([]);
  });

  it("lights the suspended lamp only for a suspended schedule", async () => {
    mockApi({
      "/api/v1/schedules": jsonResponse([{ ...nth(rows, 0), suspended: true }]),
    });
    mountApp("/schedules");
    const body = bodyRows(await table());
    expect(nth(body, 0).querySelector(".health")).toHaveAttribute("data-health", "suspended");
  });

  it("suspends the row it was pressed on, with the schedule kind token", async () => {
    mockApi({ "/api/v1/schedules": jsonResponse(rows), [SUSPEND]: jsonResponse(receipt) });
    mountApp("/schedules");
    const user = userEvent.setup();
    const body = bodyRows(await table());
    const trigger = within(nth(body, 1)).getByRole("button", { name: "Suspend" });
    await waitFor(() => {
      expect(trigger).not.toHaveAttribute("aria-disabled");
    });
    await user.click(trigger);
    await user.click(await screen.findByRole("button", { name: "Suspend gold-cron" }));
    const expected: SuspendBody = {
      kind: "schedule",
      name: "gold-cron",
      namespace: "prod",
      suspend: true,
    };
    expect(sentBody(SUSPEND)).toEqual(expected);
    // The answer is a toast naming the row, and nothing is added to the page.
    const answer = await within(await notifications()).findByRole("status");
    expect(answer).toHaveTextContent("Suspend schedule prod/gold-cron requested");
    expect(answer).toHaveTextContent("is now suspended");
    expect(document.querySelector("main")?.textContent).not.toContain("requested");
  });

  it("toasts a resume as a resume", async () => {
    mockApi({
      "/api/v1/schedules": jsonResponse([{ ...nth(rows, 0), suspended: true }]),
      [SUSPEND]: jsonResponse({ ...receipt, note: null }),
    });
    mountApp("/schedules");
    const user = userEvent.setup();
    const trigger = within(nth(bodyRows(await table()), 0)).getByRole("button", { name: "Resume" });
    await waitFor(() => {
      expect(trigger).not.toHaveAttribute("aria-disabled");
    });
    await user.click(trigger);
    await user.click(await screen.findByRole("button", { name: /^Resume / }));
    expect(await within(await notifications()).findByRole("status")).toHaveTextContent(
      /^Resume schedule media\/.* requested/,
    );
  });

  it("toasts a refusal with its fix, and raises no page banner", async () => {
    mockApi({
      "/api/v1/schedules": jsonResponse(rows),
      [SUSPEND]: problemResponse(forbiddenProblem("Suspending was refused.", SUSPEND)),
    });
    mountApp("/schedules");
    const user = userEvent.setup();
    const trigger = within(nth(bodyRows(await table()), 1)).getByRole("button", {
      name: "Suspend",
    });
    await waitFor(() => {
      expect(trigger).not.toHaveAttribute("aria-disabled");
    });
    await user.click(trigger);
    await user.click(await screen.findByRole("button", { name: "Suspend gold-cron" }));
    const alert = await within(await notifications()).findByRole("alert");
    expect(alert).toHaveTextContent("Suspend schedule prod/gold-cron");
    expect(alert.querySelector(".fix-plate")).not.toBeNull();
    expect(alert.querySelector(".toast__timer")).toBeNull();
    expect(document.querySelector(".problem--banner")).toBeNull();
  });

  it("judges each row's control in the row's own namespace, not the page's scope", async () => {
    mockApi({
      "/api/v1/schedules": jsonResponse(rows),
      "/api/v1/me": (url) =>
        url.searchParams.get("namespace") === "media"
          ? meWith({ patchSchedules: true })
          : meWith({}),
    });
    mountApp("/schedules");
    const body = bodyRows(await table());
    const allowed = within(nth(body, 0)).getByRole("button", { name: "Suspend" });
    const refused = within(nth(body, 1)).getByRole("button", { name: "Suspend" });
    await waitFor(() => {
      expect(refused).toHaveAttribute("aria-disabled", "true");
    });
    expect(allowed).not.toHaveAttribute("aria-disabled");
    expect(refused).toHaveAttribute("data-reason", expect.stringContaining("in namespace prod"));
    expect(calledPaths()).toContain("/api/v1/me?namespace=media");
    expect(calledPaths()).toContain("/api/v1/me?namespace=prod");
  });

  it("shows the refusal in the cell, because a ledger suppresses the tooltip", async () => {
    // `.ledger-scroll .button[data-reason]::after { content: none }` — a
    // scroll container clips a floating tooltip, and the hidden one still
    // drags phantom scrollbars onto a table that fits. So a refused control
    // in a ledger says it twice: a short word visible in the cell, and the
    // whole sentence on aria-describedby and title.
    mockApi({ "/api/v1/schedules": jsonResponse(rows), "/api/v1/me": meWith({}) });
    mountApp("/schedules");
    const body = bodyRows(await table());
    const refused = within(nth(body, 0)).getByRole("button", { name: "Suspend" });
    await waitFor(() => {
      expect(refused).toHaveAttribute("aria-disabled", "true");
    });
    expect(within(nth(body, 0)).getByText("not permitted")).toBeInTheDocument();
    const describedBy = refused.getAttribute("aria-describedby");
    expect(describedBy).not.toBeNull();
    expect(document.getElementById(describedBy ?? "")).toHaveTextContent(
      "Suspend / resume schedules is not permitted",
    );
  });

  it("says 'cannot tell' rather than 'not permitted' when /me itself failed", async () => {
    mockApi({
      "/api/v1/schedules": jsonResponse(rows),
      "/api/v1/me": new Response("<html>gateway</html>", {
        status: 502,
        headers: { "content-type": "text/html" },
      }),
    });
    mountApp("/schedules");
    const body = bodyRows(await table());
    const refused = within(nth(body, 0)).getByRole("button", { name: "Suspend" });
    await waitFor(() => {
      expect(refused).toHaveAttribute("aria-disabled", "true");
    });
    // A failed /me is "nobody can say", never an RBAC verdict the console
    // never received.
    expect(within(nth(body, 0)).getByText("cannot tell")).toBeInTheDocument();
    expect(refused).toHaveAttribute(
      "data-reason",
      expect.stringContaining("Your permissions could not be read"),
    );
  });

  it("keeps one confirmation open at a time across the whole ledger", async () => {
    mockApi({ "/api/v1/schedules": jsonResponse(rows), [SUSPEND]: jsonResponse(receipt) });
    mountApp("/schedules");
    const user = userEvent.setup();
    const body = bodyRows(await table());
    const first = within(nth(body, 0)).getByRole("button", { name: "Suspend" });
    await waitFor(() => {
      expect(first).not.toHaveAttribute("aria-disabled");
    });
    await user.click(first);
    expect(await screen.findByRole("button", { name: "Suspend nightly-cron" })).toBeInTheDocument();
    await user.click(within(nth(body, 1)).getByRole("button", { name: "Suspend" }));
    expect(screen.queryByRole("button", { name: "Suspend nightly-cron" })).toBeNull();
    expect(screen.getByRole("button", { name: "Suspend gold-cron" })).toBeInTheDocument();
  });

  it("names the field a schedule really suspends at, in the confirmation and not under the table", async () => {
    mockApi({ "/api/v1/schedules": jsonResponse(rows) });
    mountApp("/schedules");
    await table();
    // No paragraph above or below the table: the confirmation says it for the
    // row being changed — spec.schedule.suspend, not spec.suspend.
    expect(screen.queryByText(/spec\.schedule\.suspend/)).toBeNull();
    expect(document.querySelector(".page__prose")).toBeNull();
    const buttons = await screen.findAllByRole("button", { name: /^Suspend/ });
    await waitFor(() => {
      expect(nth(buttons, 0)).not.toHaveAttribute("aria-disabled");
    });
    await userEvent.click(nth(buttons, 0));
    expect(await screen.findByText(/spec\.schedule\.suspend/)).toBeInTheDocument();
  });

  it("teaches what a schedule is when there are none", async () => {
    mockApi({ "/api/v1/schedules": jsonResponse([]) });
    mountApp("/schedules?namespace=prod");
    const region = await screen.findByRole("region", { name: "Schedules" });
    const title = await within(region).findByText("No schedules in prod");
    expect(title.closest('[role="status"]')).toHaveTextContent(
      "runs a SnapshotPolicy on a cron, in a timezone",
    );
  });

  it("renders the not-permitted state for a 403 and offers no retry", async () => {
    mockApi({
      "/api/v1/schedules": problemResponse(
        forbiddenProblem("Schedules were refused.", "/api/v1/schedules"),
      ),
    });
    mountApp("/schedules");
    const region = await screen.findByRole("region", { name: "Schedules" });
    expect(await within(region).findByRole("alert")).toHaveTextContent("Schedules were refused");
    expect(region.querySelector('[data-state="not-permitted"]')).not.toBeNull();
    expect(within(region).queryByRole("button", { name: "Retry" })).toBeNull();
  });

  it("renders the error state with a retry for any other failure", async () => {
    mockApi({
      "/api/v1/schedules": new Response("<html>gateway</html>", {
        status: 502,
        headers: { "content-type": "text/html" },
      }),
    });
    mountApp("/schedules");
    const region = await screen.findByRole("region", { name: "Schedules" });
    expect(await within(region).findByRole("alert")).toHaveTextContent("answered 502");
    expect(within(region).getByRole("button", { name: "Retry" })).toBeInTheDocument();
  });

  it("shows a skeleton while the schedules load", async () => {
    fetchMock.resetMocks();
    fetchMock.mockResponse(() => new Promise<Response>(() => undefined));
    mountApp("/schedules");
    const region = await screen.findByRole("region", { name: "Schedules" });
    expect(within(region).getByRole("status", { busy: true })).toBeInTheDocument();
  });
});

describe("Schedules — whole-row link", () => {
  it("opens the schedule itself in the drawer — it has no page of its own", async () => {
    mockApi({ "/api/v1/schedules": jsonResponse(rows) });
    mountApp("/schedules");
    const link = nth(bodyRows(await table()), 0).querySelector<HTMLElement>("a.row-link");
    expect(link?.getAttribute("href")).toMatch(/inspect=snapshot-schedule%2Fmedia%2Fnightly-cron$/);
    if (link === null) throw new Error("no row link");
    await userEvent.click(link);
    const dialog = await screen.findByRole("dialog", { name: /nightly-cron/ });
    expect(
      dialog.querySelector('a.ref[data-kind="snapshot-policy"]')?.getAttribute("href"),
    ).toMatch(/inspect=[^&]+%2Csnapshot-policy%2Fmedia%2Fnightly$/);
  });

  it("links a selector schedule's row too: the drawer names the selector", async () => {
    mockApi({ "/api/v1/schedules": jsonResponse(rows) });
    mountApp("/schedules");
    expect(nth(bodyRows(await table()), 1).querySelector("a.row-link")).not.toBeNull();
  });
});
