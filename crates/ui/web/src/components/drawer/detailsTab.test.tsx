import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { detailsTab } from "./detailsTab";

describe("detailsTab", () => {
  it("uses the noun in the empty note", () => {
    const tab = detailsTab([], new Date("2026-09-10T08:00:00Z"), "repository");
    expect(tab.id).toBe("details");
    expect(tab.label).toBe("Details");
    render(<>{tab.render()}</>);
    expect(
      screen.getByText("No conditions yet: the operator has not reconciled this repository."),
    ).toBeInTheDocument();
  });

  it("renders the conditions table when there are conditions", () => {
    const tab = detailsTab(
      [
        {
          type: "Ready",
          status: "True",
          reason: "Reconciled",
          message: "all good",
          lastTransitionTime: "2026-09-10T07:00:00Z",
        },
      ],
      new Date("2026-09-10T08:00:00Z"),
      "policy",
    );
    render(<>{tab.render()}</>);
    const table = screen.getByRole("table", { name: "Conditions" });
    expect(table).toHaveTextContent("Reconciled");
    // Its identifiers are kept whole (`.conditions-table`): `RepositoriesReady`
    // is never broken mid-word to fit a column.
    expect(table).toHaveClass("conditions-table");
  });

  it("puts what the kind adds above the conditions, in the same tab", () => {
    const tab = detailsTab([], new Date("2026-09-10T08:00:00Z"), "snapshot", <p>lineage here</p>);
    const { container } = render(<>{tab.render()}</>);
    expect(container.firstElementChild).toHaveTextContent("lineage here");
    expect(screen.getByRole("region", { name: "Conditions" })).toBeInTheDocument();
  });
});
