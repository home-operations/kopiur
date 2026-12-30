import type { ReactElement } from "react";
import { screen, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import type { GateDescriptor, GateSeverityView } from "../api/types";
import { bodyRows, nth, renderWithRouter } from "../test-utils";
import { GateList } from "./GateList";

/** The table sorts through the address bar, so it renders inside a router. */
async function render(element: ReactElement) {
  renderWithRouter(element);
  await screen.findByRole("table");
}

const registry: GateDescriptor[] = [
  {
    scope: "Snapshot",
    condition: "RepositoryWritable",
    blockedStatus: "False",
    reason: "RepositoryReadOnly",
    severity: "warning",
  },
  {
    scope: "Snapshot,Restore",
    condition: "MoverPermitted",
    blockedStatus: "False",
    reason: "PrivilegedMoverNotPermitted",
    severity: "error",
  },
  {
    scope: "Repository,ClusterRepository",
    condition: "MassDeletionHeld",
    blockedStatus: "True",
    reason: "MassDeletionThresholdExceeded",
    severity: "error",
  },
];

describe("GateList", () => {
  it("renders the registry errors first, one row per gate, with severity as an icon and a word", async () => {
    await render(<GateList gates={registry} />);
    const table = screen.getByRole("table", { name: "Structural gates" });
    const rows = bodyRows(table);
    expect(rows).toHaveLength(3);
    expect(
      rows.map(
        (row) =>
          within(row).getByText(/^(MassDeletionHeld|MoverPermitted|RepositoryWritable)$/)
            .textContent,
      ),
    ).toEqual(["MassDeletionHeld", "MoverPermitted", "RepositoryWritable"]);

    const mover = nth(rows, 1);
    const lamp = mover.querySelector(".health");
    // A severity is how hard a gate holds when raised, not something wrong
    // now: it is never the tinted badge, or the registry reads as 30 alarms.
    expect(lamp).not.toHaveAttribute("data-health");
    expect(lamp).toHaveAttribute("data-severity", "failed");
    expect(lamp).toHaveTextContent("Error");
    expect(lamp?.querySelector("svg")).not.toBeNull();
    // Polarity travels with the gate: this one blocks on False.
    expect(mover).toHaveTextContent("False");
    expect(mover).toHaveTextContent("PrivilegedMoverNotPermitted");
    // Both kinds it applies to, each its own item.
    expect(
      within(within(mover).getByRole("list", { name: "Kinds" }))
        .getAllByRole("listitem")
        .map((li) => li.textContent),
    ).toEqual(["Snapshot", "Restore"]);

    const held = nth(rows, 0);
    expect(held).toHaveTextContent("True");
    const writable = nth(rows, 2);
    expect(writable.querySelector(".health")).toHaveAttribute("data-severity", "degraded");
    expect(writable.querySelector(".health")).toHaveTextContent("Warning");
  });

  it("keeps a gate whose severity this bundle cannot read, lamped unknown with the raw word", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    await render(
      <GateList
        gates={[
          {
            scope: "Snapshot",
            condition: "Future",
            blockedStatus: "True",
            reason: "NewInV2",
            severity: "critical" as GateSeverityView,
          },
        ]}
      />,
    );
    const lamp = screen.getByRole("table").querySelector(".health");
    expect(lamp).toHaveAttribute("data-severity", "unknown");
    expect(lamp).toHaveTextContent("critical");
    warn.mockRestore();
  });
});
