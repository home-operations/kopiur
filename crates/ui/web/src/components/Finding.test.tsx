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
    const fix = finding.querySelector(".fix-plate");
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
    expect(finding?.querySelector(".fix-plate")).toBeNull();
    expect(finding?.querySelector("h3")).toBeNull();
  });
});

describe("Finding — the look the design system fixes", () => {
  it("sets the fix on a neutral plate and marks the state on the icon and the whole border", async () => {
    const { cssRules, readStyles } = await import("../testing/css");
    const rules = cssRules(readStyles());
    const body = (selector: string) => rules.find((r) => r.selector === selector)?.body ?? "";
    // The fix is set apart, on the neutral inset — the accent is not spent on it.
    expect(body(".fix-plate")).toMatch(/background:\s*var\(--bg-inset\)/);
    // The state is the leading icon's colour and the box's whole border,
    // never one edge of it.
    expect(body('.finding[data-health="failed"] .finding__icon')).toMatch(
      /color:\s*var\(--health-failed-fg\)/,
    );
    expect(body('.finding[data-health="failed"]')).toMatch(/border-color:/);
    expect(body('.finding[data-health="failed"]')).not.toMatch(/border-left/);
  });
});
