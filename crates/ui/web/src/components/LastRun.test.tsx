import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import type { MaintenanceRow, PolicyRow, ScheduleRow } from "../api/types";
import { cssRules, readStyles } from "../testing/css";
import { bodyRows, nth, renderWithRouter, unletteredLamps } from "../test-utils";
import { LastRunCell, LastRunFinding } from "./LastRun";
import { MaintenanceTable } from "./MaintenanceTable";
import { PolicyTable } from "./PolicyTable";
import type { RunOutcomeRow } from "./runOutcome";
import { ScheduleTable } from "./ScheduleTable";

const NOW = new Date("2026-10-08T12:00:00Z");

const row = (over: Partial<RunOutcomeRow> = {}): RunOutcomeRow => ({
  readinessMode: "reconciled",
  ...over,
});

const policy = (name: string, over: Partial<PolicyRow> = {}): PolicyRow => ({
  readinessMode: "reconciled",
  namespace: "media",
  name,
  repositories: ["Repository/media/nas"],
  missingRepositories: [],
  notVisibleRepositories: [],
  health: "healthy",
  multiRepo: false,
  suspended: false,
  lastSuccessfulSnapshot: "2026-10-08T02:00:00Z",
  lastVerified: "2026-10-07T02:00:00Z",
  ...over,
});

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

const maintenance = (name: string, over: Partial<MaintenanceRow> = {}): MaintenanceRow => ({
  readinessMode: "reconciled",
  namespace: "media",
  name,
  repository: "Repository/media/nas",
  managedByRepository: true,
  quick: { consecutiveFailures: 0 },
  full: { consecutiveFailures: 0 },
  ...over,
});

describe("LastRunCell", () => {
  it("shows a succeeded run as the healthy pill, icon and word", () => {
    const { container } = render(<LastRunCell row={row({ lastRunSucceeded: true })} />);
    expect(container.querySelector('.health[data-health="healthy"]')).toHaveTextContent(
      "Succeeded",
    );
    expect(unletteredLamps(container)).toEqual([]);
  });

  it("shows a failed run as the failed pill with the operator's message beneath", () => {
    const { container } = render(
      <LastRunCell
        row={row({ lastRunSucceeded: false, lastRunFailure: "Snapshot nightly-3 failed" })}
      />,
    );
    expect(container.querySelector('.health[data-health="failed"]')).toHaveTextContent("Failed");
    const why = screen.getByText("Snapshot nightly-3 failed");
    // Clipped to three lines in the cell, so the whole message is its title.
    expect(why).toHaveAttribute("title", "Snapshot nightly-3 failed");
    expect(unletteredLamps(container)).toEqual([]);
  });

  it("says a failed run had no message rather than leaving the pill unexplained", () => {
    render(<LastRunCell row={row({ lastRunSucceeded: false })} />);
    expect(
      screen.getByText("The last run failed; the operator did not say why."),
    ).toBeInTheDocument();
  });

  it("words the absence quietly, with no pill, before any run completes", () => {
    const { container } = render(<LastRunCell row={row({ lastRunSucceeded: null })} />);
    expect(screen.getByText("no completed run yet")).toBeInTheDocument();
    expect(container.querySelector(".health")).toBeNull();
  });

  it("says Ready is gated only under runOutcome", () => {
    const { rerender } = render(<LastRunCell row={row({ readinessMode: "runOutcome" })} />);
    expect(screen.getByText("Ready gated on backup health")).toBeInTheDocument();
    rerender(<LastRunCell row={row()} />);
    expect(screen.queryByText("Ready gated on backup health")).toBeNull();
  });

  it("beside another pill, demotes a success to a clause but never a failure", () => {
    const { container, rerender } = render(
      <LastRunCell row={row({ lastRunSucceeded: true })} verdict="note" />,
    );
    expect(screen.getByText("last run succeeded")).toBeInTheDocument();
    expect(container.querySelector(".health")).toBeNull();

    rerender(<LastRunCell row={row({ lastRunSucceeded: false })} verdict="note" />);
    expect(container.querySelector('.health[data-health="failed"]')).toHaveTextContent(
      "Last run failed",
    );

    // The state pill above already says it: only the message remains.
    rerender(
      <LastRunCell
        row={row({ lastRunSucceeded: false, lastRunFailure: "boom" })}
        verdict="note"
        failureShown
      />,
    );
    expect(container.querySelector(".health")).toBeNull();
    expect(screen.getByText("boom")).toBeInTheDocument();
  });

  it("styles the quiet absence and the notes from tokens, never a health colour", () => {
    const rules = cssRules(readStyles()).filter((r) => r.selector.startsWith(".run-outcome"));
    expect(rules.length).toBeGreaterThan(0);
    for (const rule of rules) {
      expect(rule.body, rule.selector).not.toMatch(/--health-|#[0-9a-f]{3,8}\b|rgb\(|oklch\(/i);
    }
  });
});

describe("LastRunFinding", () => {
  it("renders nothing unless the last run failed", () => {
    const { container, rerender } = render(
      <LastRunFinding row={row({ lastRunSucceeded: true })} />,
    );
    expect(container).toBeEmptyDOMElement();
    rerender(<LastRunFinding row={row({ lastRunSucceeded: null })} />);
    expect(container).toBeEmptyDOMElement();
  });

  it("gives the failure as a finding, the operator's Fix on the plate", () => {
    render(
      <LastRunFinding
        row={row({
          lastRunSucceeded: false,
          lastRunFailure: "source PVC missing. Fix: recreate the PVC",
        })}
      />,
    );
    const finding = screen.getByRole("article", { name: "Last run failed" });
    expect(finding).toHaveAttribute("data-health", "failed");
    expect(finding).toHaveTextContent("source PVC missing.");
    expect(finding.querySelector(".fix-plate")).toHaveTextContent("recreate the PVC");
    expect(finding).not.toHaveTextContent("RunOutcome");
  });

  it("says a gated object is not Ready because of it", () => {
    render(
      <LastRunFinding
        row={row({ readinessMode: "runOutcome", lastRunSucceeded: false, lastRunFailure: "x" })}
      />,
    );
    expect(screen.getByRole("article", { name: "Last run failed" })).toHaveTextContent(
      "spec.readiness.mode is RunOutcome, so this object is not Ready until a run succeeds.",
    );
  });
});

describe("the ledgers' last run", () => {
  it("gives the policy ledger a Last run column with each verdict", async () => {
    renderWithRouter(
      <PolicyTable
        policies={[
          policy("ok", { lastRunSucceeded: true }),
          policy("bad", {
            readinessMode: "runOutcome",
            lastRunSucceeded: false,
            lastRunFailure: "cell nas: snapshot failed",
          }),
          policy("new"),
        ]}
        now={NOW}
      />,
    );
    const table = await screen.findByRole("table", { name: "Policies" });
    expect(screen.getByRole("columnheader", { name: /Last run/ })).toBeInTheDocument();
    const rows = bodyRows(table);
    const named = (name: string) => rows.find((r) => r.textContent.includes(name));
    expect(named("ok")?.querySelector('.health[data-health="healthy"]')).toHaveTextContent(
      "Succeeded",
    );
    // One failed pill for one fact: the State cell's, with the message beside.
    const failed = named("bad")?.querySelectorAll('.health[data-health="failed"]') ?? [];
    expect(failed).toHaveLength(1);
    expect(failed[0]).toHaveTextContent("Run failed");
    expect(named("bad")).toHaveTextContent("cell nas: snapshot failed");
    expect(named("bad")).toHaveTextContent("Ready gated on backup health");
    expect(named("new")).toHaveTextContent("no completed run yet");
    expect(named("new")).not.toHaveTextContent("Ready gated on backup health");
  });

  it("gives the maintenance ledger the same column", async () => {
    renderWithRouter(
      <MaintenanceTable
        rows={[
          maintenance("nas-maintenance", {
            lastRunSucceeded: false,
            lastRunFailure: "full maintenance failed: lock held",
            quick: { consecutiveFailures: 0, lastOutcome: "succeeded" },
            full: { consecutiveFailures: 1, lastOutcome: "failed" },
          }),
          maintenance("fresh"),
        ]}
        now={NOW}
      />,
    );
    const rows = bodyRows(await screen.findByRole("table", { name: "Maintenance" }));
    expect(nth(rows, 0)).toHaveTextContent("full maintenance failed: lock held");
    expect(nth(rows, 1)).toHaveTextContent("no completed run yet");
  });

  it("puts a schedule's failed last run under its state pill, without lighting it twice", async () => {
    renderWithRouter(
      <ScheduleTable
        schedules={[
          schedule("broken", {
            readinessMode: "runOutcome",
            consecutiveFailures: 2,
            lastRunSucceeded: false,
            lastRunFailure: "Snapshot nightly-3 failed",
          }),
          schedule("fine", { lastRunSucceeded: true }),
          schedule("fresh"),
        ]}
        now={NOW}
      />,
    );
    const rows = bodyRows(await screen.findByRole("table", { name: "Schedules" }));
    const named = (name: string) => rows.find((r) => r.textContent.includes(name));
    const broken = named("broken");
    expect(broken?.querySelectorAll('.health[data-health="failed"]')).toHaveLength(1);
    expect(broken).toHaveTextContent("2 failed runs");
    expect(broken).toHaveTextContent("Snapshot nightly-3 failed");
    expect(broken).toHaveTextContent("Ready gated on backup health");
    // A run that succeeded is what "Active" already means, and a schedule
    // that has never fired says so under Last fire: neither is said again.
    expect(named("fine")).not.toHaveTextContent("last run succeeded");
    expect(named("fine")?.querySelectorAll(".health")).toHaveLength(1);
    expect(named("fresh")).not.toHaveTextContent("no completed run yet");
    expect(named("fresh")).toHaveTextContent("never fired");
  });
});
