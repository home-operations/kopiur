import { screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import type { ScheduleRow } from "../api/types";
import { bodyRows, nth, renderWithRouter } from "../test-utils";
import { ScheduleTable } from "./ScheduleTable";

const NOW = new Date("2026-10-08T12:00:00Z");

const schedule = (name: string, over: Partial<ScheduleRow> = {}): ScheduleRow => ({
  readinessMode: "reconciled",
  namespace: "media",
  name,
  policy: "photos",
  cron: "0 2 * * *",
  suspended: false,
  gates: [],
  consecutiveFailures: 0,
  ...over,
});

describe("ScheduleTable", () => {
  it("shows an active schedule's state as the healthy pill reading Active", async () => {
    renderWithRouter(<ScheduleTable schedules={[schedule("nightly")]} now={NOW} />);
    const row = nth(bodyRows(await screen.findByRole("table", { name: "Schedules" })), 0);
    const pill = row.querySelector('.health[data-health="healthy"]');
    expect(pill).toHaveTextContent("Active");
  });

  it("shows suspended and failing schedules with their own pills", async () => {
    renderWithRouter(
      <ScheduleTable
        schedules={[
          schedule("held", { suspended: true, consecutiveFailures: 4 }),
          schedule("broken", { consecutiveFailures: 2 }),
        ]}
        now={NOW}
      />,
    );
    const rows = bodyRows(await screen.findByRole("table", { name: "Schedules" }));
    const held = rows.find((r) => r.textContent.includes("held"));
    const broken = rows.find((r) => r.textContent.includes("broken"));
    expect(held?.querySelector('.health[data-health="suspended"]')).not.toBeNull();
    expect(broken?.querySelector('.health[data-health="failed"]')).toHaveTextContent(
      "2 failed runs",
    );
  });

  it("shows a gated schedule as failed, with the gate's own message", async () => {
    const gate = {
      condition: "Ready",
      reason: "PolicyNotFound",
      severity: "warning" as const,
      message: "SnapshotPolicy `photos` does not exist.",
    };
    renderWithRouter(
      <ScheduleTable schedules={[schedule("gated", { gates: [gate] })]} now={NOW} />,
    );
    const row = nth(bodyRows(await screen.findByRole("table", { name: "Schedules" })), 0);
    expect(row.querySelector('.health[data-health="failed"]')).toHaveTextContent("Blocked");
    expect(row).toHaveTextContent("SnapshotPolicy photos does not exist.");
    expect(row).not.toHaveTextContent("Active");
  });
});
