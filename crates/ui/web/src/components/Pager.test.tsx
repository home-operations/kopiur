import { render, screen, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { Pager } from "./Pager";

const step = (offset: number, children: React.ReactNode) => (
  <a href={`?offset=${String(offset)}`}>{children}</a>
);

describe("Pager", () => {
  it("is a named nav landmark with a live window line and the steps that exist", () => {
    render(
      <Pager
        label="Snapshot pages"
        window={{ first: 21, last: 40, total: 137, previousOffset: 0, nextOffset: 40 }}
        step={step}
      />,
    );
    const nav = screen.getByRole("navigation", { name: "Snapshot pages" });
    const line = within(nav).getByText("Showing 21–40 of 137");
    expect(line).toHaveAttribute("aria-live", "polite");
    expect(within(nav).getByRole("link", { name: "Previous" })).toHaveAttribute(
      "href",
      "?offset=0",
    );
    expect(within(nav).getByRole("link", { name: "Next" })).toHaveAttribute("href", "?offset=40");
  });

  it("draws no step that does not exist, and says Loading while pending", () => {
    render(
      <Pager
        label="Directory pages"
        window={{ first: 1, last: 3, total: 3, previousOffset: null, nextOffset: null }}
        pending
        step={step}
      />,
    );
    const nav = screen.getByRole("navigation", { name: "Directory pages" });
    expect(nav).toHaveTextContent("Loading…");
    expect(within(nav).queryByRole("link")).toBeNull();
  });
});
