import { describe, expect, it } from "vitest";

import { POPOVER_GAP, POPOVER_MARGIN, placeFixed, shiftIntoView } from "./popoverPlace";

const viewport = { width: 1000, height: 800 };
const trigger = (left: number, top: number, width = 100, height = 34) => ({
  left,
  top,
  right: left + width,
  bottom: top + height,
});

describe("placeFixed", () => {
  it("hangs below the trigger, on its start edge, when there is room", () => {
    const place = placeFixed({
      trigger: trigger(200, 100),
      panel: { width: 300, height: 200 },
      viewport,
      side: "bottom",
      align: "start",
    });
    expect(place).toMatchObject({ top: 134 + POPOVER_GAP, left: 200 });
    expect(place.bottom).toBeUndefined();
  });

  it("lines its end edge up with the trigger's when asked", () => {
    const place = placeFixed({
      trigger: trigger(700, 100),
      panel: { width: 300, height: 200 },
      viewport,
      side: "bottom",
      align: "end",
    });
    expect(place.right).toBe(1000 - 800);
    expect(place.left).toBeUndefined();
  });

  it("opens upward when there is no room below and more above", () => {
    const place = placeFixed({
      trigger: trigger(200, 700),
      panel: { width: 300, height: 300 },
      viewport,
      side: "bottom",
      align: "start",
    });
    expect(place.top).toBeUndefined();
    expect(place.bottom).toBe(800 - 700 + POPOVER_GAP);
    expect(place.side).toBe("top");
  });

  it("opens downward when asked to open up at the top of the screen", () => {
    const place = placeFixed({
      trigger: trigger(200, 20),
      panel: { width: 300, height: 300 },
      viewport,
      side: "top",
      align: "start",
    });
    expect(place.top).toBe(54 + POPOVER_GAP);
    expect(place.side).toBe("bottom");
  });

  it("takes the roomier side when it fits on neither, capped to the room there", () => {
    const place = placeFixed({
      trigger: trigger(200, 380),
      panel: { width: 300, height: 900 },
      viewport,
      side: "top",
      align: "start",
    });
    // 372px below against 366px above.
    expect(place.side).toBe("bottom");
    expect(place.maxHeight).toBe(800 - 414 - POPOVER_GAP - POPOVER_MARGIN);
  });

  it("is not capped when it fits", () => {
    const place = placeFixed({
      trigger: trigger(200, 100),
      panel: { width: 300, height: 200 },
      viewport,
      side: "bottom",
      align: "start",
    });
    expect(place.maxHeight).toBeUndefined();
  });

  it("is pulled back from the right edge rather than hanging off it", () => {
    const place = placeFixed({
      trigger: trigger(850, 100),
      panel: { width: 300, height: 200 },
      viewport,
      side: "bottom",
      align: "start",
    });
    expect(place.left).toBe(1000 - 300 - POPOVER_MARGIN);
  });

  it("is pushed back from the left edge when it hangs from the trigger's end", () => {
    const place = placeFixed({
      trigger: trigger(20, 100),
      panel: { width: 300, height: 200 },
      viewport,
      side: "bottom",
      align: "end",
    });
    // Its start edge would be at 120 - 300 = -180; it sits at the margin instead.
    expect(place.right).toBe(1000 - POPOVER_MARGIN - 300);
  });

  it("never squeezes a panel to nothing on a screen with no room either way", () => {
    const place = placeFixed({
      trigger: trigger(200, 40),
      panel: { width: 300, height: 400 },
      viewport: { width: 1000, height: 100 },
      side: "bottom",
      align: "start",
    });
    expect(place.maxHeight).toBeGreaterThan(0);
  });
});

describe("shiftIntoView", () => {
  it("leaves a panel that is already on screen where it is", () => {
    expect(shiftIntoView({ left: 100, right: 400 }, 1000)).toBe(0);
  });

  it("moves a panel hanging off the right edge back by the overhang", () => {
    expect(shiftIntoView({ left: 800, right: 1100 }, 1000)).toBe(-(100 + POPOVER_MARGIN));
    expect(shiftIntoView({ left: 800, right: 1100 }, 1000)).toBe(-108);
  });

  it("moves a panel hanging off the left edge forward", () => {
    expect(shiftIntoView({ left: -50, right: 250 }, 1000)).toBe(50 + POPOVER_MARGIN);
  });

  it("keeps the start of a panel wider than the screen in view", () => {
    expect(shiftIntoView({ left: 10, right: 1400 }, 1000)).toBe(POPOVER_MARGIN - 10);
  });
});
