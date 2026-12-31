import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { DrawerHead } from "./DrawerHead";

describe("DrawerHead", () => {
  it("leads with the verdict sentence, then the facts — and leaves the state to the panel's title", () => {
    const { container } = render(
      <DrawerHead
        verdict={{
          label: "Snapshot verdict",
          text: "Failed: the mover exited 1.",
        }}
        stats={[
          { label: "Size", value: "2.0 MiB" },
          { label: "Files", value: "10" },
        ]}
        statsLabel="Snapshot nightly at a glance"
        findings={<p>a gate</p>}
      />,
    );
    const verdict = screen.getByRole("status", { name: "Snapshot verdict" });
    expect(verdict).toHaveTextContent("Failed: the mover exited 1.");
    // The state is drawn once, beside the name in the panel's title
    // (`ResourceDrawer`); the head explains it and does not repeat it.
    expect(container.querySelector(".health, .verdict__lamp")).toBeNull();
    expect(container.querySelector('dl[aria-label="Snapshot nightly at a glance"]')).not.toBeNull();
    expect(screen.getByText("a gate")).toBeInTheDocument();
    expect(container.querySelector("h1, h2")).toBeNull();
  });

  it("lays four headline facts in one row, three as a card's", () => {
    const four = [1, 2, 3, 4].map((n) => ({ label: `F${String(n)}`, value: String(n) }));
    const { container, rerender } = render(<DrawerHead stats={four} statsLabel="facts" />);
    expect(container.querySelector("dl.stats")).toHaveClass("stats--page");
    rerender(<DrawerHead stats={four.slice(0, 3)} statsLabel="facts" />);
    expect(container.querySelector("dl.stats")).toHaveClass("stats--card");
  });
});
