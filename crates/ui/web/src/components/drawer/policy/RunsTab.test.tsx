import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import type { PolicyDetail, PolicyRow, TriggerView } from "../../../api/types";
import {
  jsonResponse,
  mockApi,
  mountApp,
  renderWithRouter,
  unletteredLamps,
} from "../../../test-utils";
import { RunsSections, TriggerFinding } from "./RunsTab";

const NOW = new Date("2026-10-08T12:00:00Z");

const row = (over: Partial<PolicyRow> = {}): PolicyRow => ({
  readinessMode: "reconciled",
  namespace: "media",
  name: "nightly",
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

const trigger = (over: Partial<TriggerView> = {}): TriggerView => ({
  requested: "deploy-42",
  observed: "deploy-42",
  inForce: true,
  phase: "succeeded",
  snapshots: [],
  ...over,
});

async function runs(policy: PolicyRow) {
  renderWithRouter(<RunsSections row={policy} now={NOW} />);
  return {
    last: await screen.findByRole("region", { name: "Last run" }),
    manual: screen.getByRole("region", { name: "Manual trigger" }),
  };
}

describe("RunsSections — last run", () => {
  it("shows a succeeded run as a pill and the reconciled readiness in words", async () => {
    const { last } = await runs(row({ lastRunSucceeded: true }));
    expect(last.querySelector('.health[data-health="healthy"]')).toHaveTextContent("Succeeded");
    expect(last).toHaveTextContent("Ready once reconciled");
    expect(within(last).queryByText("Failure")).toBeNull();
    expect(unletteredLamps(last)).toEqual([]);
  });

  it("shows a failed run with the operator's message and the gate on Ready", async () => {
    const { last } = await runs(
      row({
        readinessMode: "runOutcome",
        lastRunSucceeded: false,
        lastRunFailure: "cell nas: snapshot failed",
      }),
    );
    expect(last.querySelector('.health[data-health="failed"]')).toHaveTextContent("Failed");
    expect(last).toHaveTextContent("cell nas: snapshot failed");
    expect(last).toHaveTextContent("Ready gated on backup health");
  });

  it("says no run has completed, with no pill", async () => {
    const { last } = await runs(row({ lastRunSucceeded: null }));
    expect(last).toHaveTextContent("no completed run yet");
    expect(last.querySelector(".health")).toBeNull();
  });
});

describe("RunsSections — manual trigger", () => {
  it("says there is none and how to ask for one", async () => {
    const { manual } = await runs(row());
    expect(manual).toHaveTextContent("No manual trigger.");
    expect(manual).toHaveTextContent("spec.trigger.manual");
  });

  it("shows the token, its phase, that it is in force, and the snapshots it made", async () => {
    const { manual } = await runs(
      row({
        trigger: trigger({
          snapshots: ["nightly-manual-1"],
          requestedAt: "2026-10-08T10:00:00Z",
          completedAt: "2026-10-08T10:05:00Z",
        }),
      }),
    );
    expect(within(manual).getByText("deploy-42")).toHaveClass("mono");
    expect(manual.querySelector('.health[data-health="healthy"]')).toHaveTextContent("Succeeded");
    expect(manual).toHaveTextContent("yes — the spec still asks for this token");
    expect(within(manual).getByRole("link", { name: /nightly-manual-1/ })).toBeInTheDocument();
    expect(manual).toHaveTextContent("Observed");
    expect(manual).toHaveTextContent("Completed");
    expect(within(manual).queryByText("Recorded token")).toBeNull();
    expect(manual).not.toHaveTextContent("to retry");
  });

  it("tells a failed trigger's reader to change the token", async () => {
    const { manual } = await runs(
      row({ trigger: trigger({ phase: "failed", reason: "SnapshotFailed" }) }),
    );
    expect(manual.querySelector('.health[data-health="failed"]')).toHaveTextContent("Failed");
    expect(manual).toHaveTextContent("SnapshotFailed");
    expect(manual).toHaveTextContent("Change spec.trigger.manual to retry.");
    expect(manual).not.toHaveTextContent("superseded it");
  });

  it("shows a running trigger as in flight", async () => {
    const { manual } = await runs(row({ trigger: trigger({ phase: "running" }) }));
    expect(manual.querySelector('.health[data-health="pending"]')).toHaveTextContent("Running");
  });

  it("shows a phase it cannot read as unknown with its raw word", async () => {
    const { manual } = await runs(
      row({ trigger: trigger({ phase: { unknown: { raw: "Queued" } } }) }),
    );
    expect(manual.querySelector('.health[data-health="unknown"]')).toHaveTextContent("Queued");
  });

  it("names both tokens when the spec asks for one the operator has not recorded", async () => {
    const { manual } = await runs(
      row({ trigger: trigger({ requested: "deploy-43", inForce: false, phase: "failed" }) }),
    );
    expect(within(manual).getByText("deploy-43")).toBeInTheDocument();
    expect(within(manual).getByText("Recorded token")).toBeInTheDocument();
    expect(within(manual).getByText("deploy-42")).toBeInTheDocument();
    expect(manual).toHaveTextContent("no — the spec asks for a newer token");
    // A superseded failure is history: no advice to act on it.
    expect(manual).toHaveTextContent(
      "This token failed; a newer token or removing the trigger superseded it.",
    );
    expect(manual).not.toHaveTextContent("to retry");
  });

  it("keeps a removed token's run as history", async () => {
    const { manual } = await runs(row({ trigger: trigger({ requested: null, inForce: false }) }));
    expect(manual).toHaveTextContent("none — spec.trigger.manual is not set");
    expect(manual).toHaveTextContent("this run is history");
    expect(manual).not.toHaveTextContent("superseded it");
  });

  it("gives a removed token's failed run the neutral note, never the retry advice", async () => {
    const { manual } = await runs(
      row({ trigger: trigger({ requested: null, inForce: false, phase: "failed" }) }),
    );
    expect(manual).toHaveTextContent(
      "This token failed; a newer token or removing the trigger superseded it.",
    );
    expect(manual).not.toHaveTextContent("to retry");
  });
});

describe("TriggerFinding", () => {
  it("is a finding with the retry on the fix plate when a failed trigger is in force", () => {
    render(<TriggerFinding trigger={trigger({ phase: "failed", reason: "SnapshotFailed" })} />);
    const finding = screen.getByRole("article", { name: "Manual trigger failed" });
    expect(finding).toHaveAttribute("data-health", "failed");
    expect(finding).toHaveTextContent("Manual trigger deploy-42 failed: SnapshotFailed");
    expect(finding.querySelector(".fix-plate")).toHaveTextContent(
      "Change spec.trigger.manual to retry.",
    );
  });

  it("is nothing for a failed trigger no longer in force, any other phase, or no trigger", () => {
    const { container, rerender } = render(
      <TriggerFinding trigger={trigger({ phase: "failed", inForce: false })} />,
    );
    expect(container).toBeEmptyDOMElement();
    rerender(<TriggerFinding trigger={trigger()} />);
    expect(container).toBeEmptyDOMElement();
    rerender(<TriggerFinding trigger={null} />);
    expect(container).toBeEmptyDOMElement();
  });
});

describe("Policy drawer — run outcomes", () => {
  const detail = (policy: PolicyRow): PolicyDetail => ({
    row: policy,
    identity: "kopiur@media:/data",
    sources: ["/data"],
    retention: null,
    verification: [],
    schedules: [],
    recentSnapshots: [],
    gates: [],
    conditions: [],
  });

  it("leads with a failed run and a failed trigger, and keeps the rest in the Runs tab", async () => {
    mockApi({
      "/api/v1/policies/media/nightly": jsonResponse(
        detail(
          row({
            readinessMode: "runOutcome",
            lastRunSucceeded: false,
            lastRunFailure: "cell nas: snapshot failed",
            trigger: trigger({ phase: "failed", reason: "SnapshotFailed" }),
          }),
        ),
      ),
    });
    mountApp("/doctor?inspect=snapshot-policy/media/nightly");
    const panel = await screen.findByRole("dialog");
    expect(await screen.findByRole("status", { name: "Policy verdict" })).toHaveTextContent(
      "its last run failed",
    );
    const head = panel.querySelector<HTMLElement>(".drawer__head");
    if (head === null) throw new Error("no drawer head");
    expect(within(head).getByRole("article", { name: "Last run failed" })).toHaveTextContent(
      "cell nas: snapshot failed",
    );
    expect(within(head).getByRole("article", { name: "Manual trigger failed" })).toHaveTextContent(
      "Change spec.trigger.manual to retry.",
    );

    await userEvent.click(within(panel).getByRole("tab", { name: /^Snapshots/ }));
    const tab = within(panel).getByRole("tabpanel");
    expect(within(tab).getByRole("region", { name: "Manual trigger" })).toHaveTextContent(
      "deploy-42",
    );
  });

  it("draws neither finding for a healthy policy", async () => {
    mockApi({
      "/api/v1/policies/media/nightly": jsonResponse(
        detail(row({ lastRunSucceeded: true, trigger: trigger() })),
      ),
    });
    mountApp("/doctor?inspect=snapshot-policy/media/nightly");
    const panel = await screen.findByRole("dialog");
    await within(panel).findByRole("tab", { name: /^Snapshots/ });
    expect(within(panel).queryByRole("article", { name: "Last run failed" })).toBeNull();
    expect(within(panel).queryByRole("article", { name: "Manual trigger failed" })).toBeNull();
  });
});
