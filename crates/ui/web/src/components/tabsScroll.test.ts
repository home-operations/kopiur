import { describe, expect, it } from "vitest";

import { revealScrollLeft, tabsOverflow } from "./tabsScroll";

describe("tabsOverflow", () => {
  it("names the edges that have tabs beyond them", () => {
    expect(tabsOverflow(0, 300, 300)).toBe("none");
    expect(tabsOverflow(0, 300, 420)).toBe("after");
    expect(tabsOverflow(60, 300, 420)).toBe("both");
    expect(tabsOverflow(120, 300, 420)).toBe("before");
  });

  it("does not call a sub-pixel remainder overflow", () => {
    expect(tabsOverflow(0, 300, 300.6)).toBe("none");
    expect(tabsOverflow(0.5, 300, 300.6)).toBe("none");
  });
});

describe("revealScrollLeft", () => {
  it("leaves a tab that is already in view where it is", () => {
    expect(revealScrollLeft(0, 300, 100, 60, 40)).toBeNull();
  });

  it("scrolls forward so a tab cut at the far edge clears the fade", () => {
    // The 390px drawer's "Conditions": starts at 340, 72 wide, in a 350 list.
    expect(revealScrollLeft(0, 350, 340, 72, 40)).toBe(102);
  });

  it("scrolls back to a tab before the visible part, never below zero", () => {
    expect(revealScrollLeft(200, 300, 150, 60, 40)).toBe(110);
    expect(revealScrollLeft(200, 300, 20, 60, 40)).toBe(0);
  });
});
