import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { Finding } from "./Finding";

describe("Finding", () => {
  it("renders what, why and fix with the fix on its own labelled plate", () => {
    render(
      <Finding
        title="no blocked or stuck work"
        what="Snapshot media/nightly-1 is parked on MoverPermitted=False"
        why="namespace media has not opted in to privileged movers"
        fix="annotate namespace media with kopiur.home-operations.com/allow-privileged-mover=true"
      />,
    );
    const finding = screen.getByRole("article", { name: "no blocked or stuck work" });
    expect(finding.querySelector(".finding__what")).toHaveTextContent("is parked on");
    expect(finding.querySelector(".finding__why")).toHaveTextContent("has not opted in");
    const fix = finding.querySelector(".finding__fix");
    expect(fix).toHaveTextContent("Fix");
    expect(fix).toHaveTextContent("annotate namespace media");
  });

  it("omits the lines it does not have rather than rendering empty plates", () => {
    const { container } = render(
      <Finding what="cannot list secrets: 500 InternalError" why={null} fix={undefined} />,
    );
    // Untitled — the row it sits in already names the check — so it is not an
    // `article`: an article with no accessible name is a landmark-shaped
    // wrapper a screen-reader user cannot tell apart from any other.
    expect(screen.queryByRole("article")).toBeNull();
    const finding = container.querySelector(".finding");
    expect(finding).not.toBeNull();
    expect(finding?.querySelector(".finding__what")).toHaveTextContent("cannot list secrets");
    expect(finding?.querySelector(".finding__why")).toBeNull();
    expect(finding?.querySelector(".finding__fix")).toBeNull();
    expect(finding?.querySelector("h3")).toBeNull();
  });
});

describe("Finding — the look the design system fixes", () => {
  it("sets the fix on the accent plate and edges the finding in its state's colour", async () => {
    const { cssRules, readStyles } = await import("../testing/css");
    const rules = cssRules(readStyles());
    const body = (selector: string) => rules.find((r) => r.selector === selector)?.body ?? "";
    expect(body(".finding__fix")).toMatch(/background:\s*var\(--accent-soft\)/);
    expect(body('.finding[data-health="failed"]')).toMatch(
      /border-left-color:\s*var\(--health-failed-fg\)/,
    );
  });
});
