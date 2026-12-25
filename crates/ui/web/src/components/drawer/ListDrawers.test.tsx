import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import type {
  ActionReceipt,
  MaintenanceRow,
  MaintenanceRunBody,
  ReplicationsView,
  ScheduleRow,
  SuspendBody,
} from "../../api/types";
import { cssRules, readStyles } from "../../testing/css";
import { jsonResponse, mockApi, mountApp, notifications, sentBody } from "../../test-utils";

const schedule: ScheduleRow = {
  readinessMode: "reconciled",
  namespace: "media",
  name: "nightly-cron",
  policy: "nightly",
  cron: "H 2 * * *",
  suspended: false,
  gates: [],
  consecutiveFailures: 0,
};

const maintenance: MaintenanceRow = {
  readinessMode: "reconciled",
  namespace: "media",
  name: "nas-maintenance",
  repository: "Repository/media/nas",
  managedByRepository: true,
  quick: { consecutiveFailures: 0 },
  full: { consecutiveFailures: 0 },
};

const replications: ReplicationsView = {
  repository: [],
  snapshot: [
    {
      namespace: "media",
      name: "offsite",
      source: "Repository/media/nas",
      destination: "ClusterRepository/shared",
      cron: "0 3 * * *",
      suspended: false,
    },
  ],
};

const receipt = (kind: string): ActionReceipt => ({
  kind,
  created: [],
  requestedAt: "2026-10-08T10:00:00Z",
  note: null,
});

// A page with no tables of its own, so every control found is the drawer's.
const PAGE = "/doctor";

async function drawer(name: RegExp) {
  return screen.findByRole("dialog", { name });
}

describe("the drawer for a kind with no page of its own", () => {
  it("leads with where it sits and its stats, and draws no tabs for a single panel", async () => {
    mockApi({ "/api/v1/schedules": jsonResponse([schedule]) });
    mountApp(`${PAGE}?inspect=snapshot-schedule/media/nightly-cron`);
    const panel = await drawer(/nightly-cron/);
    const chain = await within(panel).findByRole("list", { name: "Where this sits" });
    expect(
      panel.querySelector('dl[aria-label="SnapshotSchedule nightly-cron at a glance"]'),
    ).not.toBeNull();
    expect(within(chain).getByRole("listitem", { name: "Fires" })).toBeInTheDocument();
    expect(within(panel).queryByRole("tablist")).toBeNull();
    expect(within(panel).getByText("Cron")).toBeInTheDocument();
  });

  it("suspends a schedule from the drawer's action bar", async () => {
    mockApi({
      "/api/v1/schedules": jsonResponse([schedule]),
      "/api/v1/actions/suspend": jsonResponse(receipt("SnapshotSchedule")),
    });
    mountApp(`${PAGE}?inspect=snapshot-schedule/media/nightly-cron`);
    const user = userEvent.setup();
    const panel = await drawer(/nightly-cron/);
    const foot = await waitFor(() => {
      const f = panel.querySelector<HTMLElement>(".side-panel__foot");
      if (f === null) throw new Error("no action bar yet");
      return f;
    });
    const trigger = within(foot).getByRole("button", { name: "Suspend" });
    await waitFor(() => {
      expect(trigger).not.toHaveAttribute("aria-disabled");
    });
    await user.click(trigger);
    // Escape answers the open question, not the drawer.
    await user.keyboard("{Escape}");
    expect(within(foot).queryByRole("dialog", { name: "Suspend" })).toBeNull();
    expect(screen.getByRole("dialog", { name: /nightly-cron/ })).toBeInTheDocument();
    await user.click(trigger);
    await user.click(within(foot).getByRole("button", { name: "Suspend nightly-cron" }));
    const expected: SuspendBody = {
      kind: "schedule",
      name: "nightly-cron",
      namespace: "media",
      suspend: true,
    };
    expect(sentBody("/api/v1/actions/suspend")).toEqual(expected);
    expect(await within(await notifications()).findByRole("status")).toHaveTextContent(
      "Suspend schedule media/nightly-cron requested",
    );
  });

  it("asks for a maintenance run from the drawer", async () => {
    mockApi({
      "/api/v1/maintenance": jsonResponse([maintenance]),
      "/api/v1/actions/maintenance-run": jsonResponse(receipt("Maintenance")),
    });
    mountApp(`${PAGE}?inspect=maintenance/media/nas-maintenance`);
    const user = userEvent.setup();
    const panel = await drawer(/nas-maintenance/);
    const trigger = await within(panel).findByRole("button", { name: /^Run maintenance/ });
    await waitFor(() => {
      expect(trigger).not.toHaveAttribute("aria-disabled");
    });
    await user.click(trigger);
    await user.click(within(panel).getByRole("button", { name: "Request the run" }));
    const sent = sentBody("/api/v1/actions/maintenance-run") as MaintenanceRunBody;
    expect(sent).toMatchObject({ namespace: "media", name: "nas-maintenance" });
  });

  it("offers a replication both a run and a suspend, one question at a time", async () => {
    mockApi({ "/api/v1/replications": jsonResponse(replications) });
    mountApp(`${PAGE}?inspect=snapshot-replication/media/offsite`);
    const user = userEvent.setup();
    const panel = await drawer(/offsite/);
    const run = await within(panel).findByRole("button", { name: /^Run/ });
    const suspend = within(panel).getByRole("button", { name: "Suspend" });
    await waitFor(() => {
      expect(run).not.toHaveAttribute("aria-disabled");
    });
    await user.click(run);
    expect(within(panel).getAllByRole("dialog")).toHaveLength(1);
    await user.click(suspend);
    expect(within(panel).getAllByRole("dialog")).toHaveLength(1);
    expect(within(panel).getByRole("dialog", { name: "Suspend" })).toBeInTheDocument();
  });

  it("never scrolls the action buttons out of view: only a tall question scrolls", () => {
    const rules = cssRules(readStyles());
    const foot = rules
      .filter((r) => r.selector === ".side-panel__foot")
      .map((r) => r.body)
      .join("\n");
    expect(foot).not.toMatch(/overflow(-y)?:\s*(auto|scroll)/);
    expect(foot).not.toMatch(/max-height/);
    const question = rules.find(
      // Every question but one pinned to the screen, which its inline style places.
      (r) => r.selector === '.side-panel__foot .popover__panel:not([data-strategy="fixed"])',
    );
    expect(question?.body).toMatch(/max-height/);
    expect(question?.body).toMatch(/overflow-y:\s*auto/);
  });

  it("leaves no gap above the buttons for an empty slot", () => {
    const rule = cssRules(readStyles()).find((r) => r.selector === ".drawer-actions > :empty");
    expect(rule?.body).toMatch(/display:\s*none/);
  });

  it("opens a question upward from its button", () => {
    const rules = cssRules(readStyles());
    const question = rules.find(
      // Every question but one pinned to the screen, which its inline style places.
      (r) => r.selector === '.side-panel__foot .popover__panel:not([data-strategy="fixed"])',
    );
    expect(question?.body).toMatch(/bottom:\s*calc\(100%/);
  });
});

describe("a failed last run in the drawer", () => {
  it("leads a schedule's drawer with the failure and words it in the facts", async () => {
    mockApi({
      "/api/v1/schedules": jsonResponse([
        {
          ...schedule,
          readinessMode: "runOutcome",
          consecutiveFailures: 1,
          lastRunSucceeded: false,
          lastRunFailure: "Snapshot nightly-3 failed. Fix: free space on the repository",
        } satisfies ScheduleRow,
      ]),
    });
    mountApp(`${PAGE}?inspect=snapshot-schedule/media/nightly-cron`);
    const panel = await drawer(/nightly-cron/);
    const finding = await within(panel).findByRole("article", { name: "Last run failed" });
    expect(finding).toHaveTextContent("Snapshot nightly-3 failed.");
    expect(finding.querySelector(".fix-plate")).toHaveTextContent("free space on the repository");
    expect(finding).toHaveTextContent("not Ready until a run succeeds");
    const facts = within(panel).getByRole("region", { name: "Facts" });
    expect(facts).toHaveTextContent("Last runFailed");
    expect(facts).toHaveTextContent("Ready gated on backup health");
  });

  it("leads a maintenance's drawer with the failure, and draws none while no run completed", async () => {
    mockApi({
      "/api/v1/maintenance": jsonResponse([
        {
          ...maintenance,
          lastRunSucceeded: false,
          lastRunFailure: "full maintenance failed: lock held",
        } satisfies MaintenanceRow,
        { ...maintenance, name: "fresh" } satisfies MaintenanceRow,
      ]),
    });
    mountApp(`${PAGE}?inspect=maintenance/media/nas-maintenance`);
    const panel = await drawer(/nas-maintenance/);
    expect(
      await within(panel).findByRole("article", { name: "Last run failed" }),
    ).toHaveTextContent("full maintenance failed: lock held");
  });

  it("draws no finding for a maintenance whose run has not completed", async () => {
    mockApi({ "/api/v1/maintenance": jsonResponse([maintenance]) });
    mountApp(`${PAGE}?inspect=maintenance/media/nas-maintenance`);
    const panel = await drawer(/nas-maintenance/);
    const facts = await within(panel).findByRole("region", { name: "Facts" });
    expect(facts).toHaveTextContent("no completed run yet");
    expect(within(panel).queryByRole("article", { name: "Last run failed" })).toBeNull();
  });
});

describe("a gated schedule's drawer", () => {
  it("reads as failed in its title and says why, in the gate's words", async () => {
    const gate = {
      condition: "Ready",
      reason: "PolicyNotFound",
      severity: "error" as const,
      message: "SnapshotPolicy nightly does not exist.",
    };
    mockApi({ "/api/v1/schedules": jsonResponse([{ ...schedule, gates: [gate] }]) });
    mountApp(`${PAGE}?inspect=snapshot-schedule/media/nightly-cron`);
    const panel = await drawer(/nightly-cron/);
    await within(panel).findByRole("list", { name: "Where this sits" });
    const pill = panel.querySelector(".side-panel__status .health");
    expect(pill).toHaveAttribute("data-health", "failed");
    expect(pill).toHaveTextContent("Blocked");
    expect(within(panel).getByRole("article", { name: "PolicyNotFound" })).toHaveTextContent(
      "SnapshotPolicy nightly does not exist.",
    );
  });
});
