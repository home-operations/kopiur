import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { cssRules, readStyles } from "../testing/css";
import { type TabSpec, Tabs } from "./Tabs";

const TABS: TabSpec[] = [
  { id: "storage", label: "Storage", render: () => <p>storage body</p> },
  { id: "catalog", label: "Catalog", count: 3, render: () => <p>catalog body</p> },
  { id: "conditions", label: "Conditions", render: () => <p>conditions body</p> },
];

function Harness({ initial = "storage" }: { initial?: string }) {
  const [selected, setSelected] = useState(initial);
  return (
    <Tabs label="About this repository" tabs={TABS} selected={selected} onSelect={setSelected} />
  );
}

describe("Tabs", () => {
  it("is a named tablist whose selected tab labels the one panel on screen", () => {
    render(<Harness />);
    const list = screen.getByRole("tablist", { name: "About this repository" });
    expect(list).toBeInTheDocument();
    const tab = screen.getByRole("tab", { name: "Storage" });
    expect(tab).toHaveAttribute("aria-selected", "true");
    const panel = screen.getByRole("tabpanel", { name: "Storage" });
    expect(tab).toHaveAttribute("aria-controls", panel.id);
    expect(panel).toHaveTextContent("storage body");
    // Only the selected panel is mounted.
    expect(screen.queryByText("catalog body")).toBeNull();
    expect(screen.getAllByRole("tabpanel")).toHaveLength(1);
  });

  it("shows a count beside a tab's name, read with it", () => {
    render(<Harness />);
    expect(screen.getByRole("tab", { name: "Catalog 3" })).toBeInTheDocument();
  });

  it("is one tab stop: only the selected tab is in the tab order", () => {
    render(<Harness />);
    expect(screen.getByRole("tab", { name: "Storage" })).toHaveAttribute("tabindex", "0");
    expect(screen.getByRole("tab", { name: "Catalog 3" })).toHaveAttribute("tabindex", "-1");
  });

  it("selects with a click", async () => {
    render(<Harness />);
    await userEvent.click(screen.getByRole("tab", { name: "Conditions" }));
    expect(screen.getByRole("tabpanel")).toHaveTextContent("conditions body");
  });

  it("moves with the arrow keys, wrapping, and jumps with Home and End", async () => {
    render(<Harness />);
    const user = userEvent.setup();
    screen.getByRole("tab", { name: "Storage" }).focus();
    await user.keyboard("{ArrowLeft}");
    expect(screen.getByRole("tab", { name: "Conditions" })).toHaveFocus();
    expect(screen.getByRole("tabpanel")).toHaveTextContent("conditions body");
    await user.keyboard("{ArrowRight}");
    expect(screen.getByRole("tab", { name: "Storage" })).toHaveFocus();
    await user.keyboard("{End}");
    expect(screen.getByRole("tab", { name: "Conditions" })).toHaveFocus();
    await user.keyboard("{Home}");
    expect(screen.getByRole("tab", { name: "Storage" })).toHaveAttribute("aria-selected", "true");
  });

  it("falls back to the first tab when told to show one it does not have", () => {
    render(<Harness initial="sessions" />);
    expect(screen.getByRole("tab", { name: "Storage" })).toHaveAttribute("aria-selected", "true");
    expect(screen.getByRole("tabpanel")).toHaveTextContent("storage body");
  });

  it("scrolls sideways rather than wrapping when the tabs outgrow the panel", () => {
    const list = cssRules(readStyles()).find((r) => r.selector === ".tabs__list");
    expect(list?.body).toMatch(/overflow-x:\s*auto/);
  });

  it("fades the edge a cut-off tab sits at, so it reads as more rather than broken", () => {
    const rules = cssRules(readStyles());
    for (const edge of ["after", "before", "both"]) {
      const rule = rules.find((r) => r.selector === `.tabs__list[data-overflow="${edge}"]`);
      expect(rule?.body, edge).toMatch(/mask-image:/);
    }
  });

  describe("in a list narrower than its tabs", () => {
    afterEach(() => {
      vi.restoreAllMocks();
    });

    /** Lay the tabs out 100px apart, 80px wide, in a 150px list. */
    function narrowLayout() {
      vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockReturnValue(150);
      vi.spyOn(HTMLElement.prototype, "scrollWidth", "get").mockReturnValue(300);
      vi.spyOn(HTMLElement.prototype, "offsetWidth", "get").mockReturnValue(80);
      vi.spyOn(HTMLElement.prototype, "offsetLeft", "get").mockImplementation(function (
        this: HTMLElement,
      ) {
        const index = TABS.findIndex((t) => this.textContent.startsWith(t.label));
        return index < 0 ? 0 : index * 100;
      });
    }

    it("marks the far edge as having more tabs", () => {
      narrowLayout();
      render(<Harness />);
      expect(screen.getByRole("tablist")).toHaveAttribute("data-overflow", "after");
    });

    it("scrolls the selected tab fully into view", async () => {
      narrowLayout();
      const user = userEvent.setup();
      render(<Harness />);
      const list = screen.getByRole("tablist");
      expect(list.scrollLeft).toBe(0);
      await user.click(screen.getByRole("tab", { name: "Conditions" }));
      // Conditions spans 200–280; with the 40px fade margin it needs 320 − 150.
      expect(list.scrollLeft).toBe(170);
    });
  });
});
