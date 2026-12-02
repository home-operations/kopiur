import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { conditionsTab } from "./conditionsTab";

describe("conditionsTab", () => {
  it("uses the noun in the empty note", () => {
    const tab = conditionsTab([], new Date("2026-09-10T08:00:00Z"), "repository");
    expect(tab.id).toBe("conditions");
    expect(tab.label).toBe("Conditions");
    render(<>{tab.render()}</>);
    expect(
      screen.getByText("No conditions yet: the operator has not reconciled this repository."),
    ).toBeInTheDocument();
  });

  it("renders the conditions table when there are conditions", () => {
    const tab = conditionsTab(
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
    expect(screen.getByRole("table", { name: "Conditions" })).toHaveTextContent("Reconciled");
  });
});
