import { describe, expect, it } from "vitest";

import { POLICY_COLUMNS, SCHEDULE_COLUMNS_WITH_ACTION } from "./listColumns";
import { fitWidths, tableMinWidth } from "./tableColumns";

/**
 * A ledger card at a 1440px viewport: the 240px sidebar and the page's
 * gutters leave about 1150px. A table whose floors add up to more scrolls
 * inside its card, and the column it cuts is the last one — the row's action.
 */
const DESKTOP_CARD = 1150;

describe("list column floors", () => {
  it("the schedule ledger with its Suspend column fits a desktop card unscrolled", () => {
    const widths = fitWidths(SCHEDULE_COLUMNS_WITH_ACTION, {}, DESKTOP_CARD);
    expect(tableMinWidth(SCHEDULE_COLUMNS_WITH_ACTION, widths)).toBeLessThanOrEqual(DESKTOP_CARD);
  });

  it("the policy ledger with its Last run column fits a desktop card unscrolled", () => {
    const widths = fitWidths(POLICY_COLUMNS, {}, DESKTOP_CARD);
    expect(tableMinWidth(POLICY_COLUMNS, widths)).toBeLessThanOrEqual(DESKTOP_CARD);
  });

  it("never adds up to more than a card it fits in, whatever the card's width", () => {
    const floors = SCHEDULE_COLUMNS_WITH_ACTION.reduce((sum, c) => sum + c.min, 0);
    for (let card = floors; card <= 1400; card += 7) {
      const widths = fitWidths(SCHEDULE_COLUMNS_WITH_ACTION, {}, card);
      expect(
        tableMinWidth(SCHEDULE_COLUMNS_WITH_ACTION, widths),
        `card ${String(card)}`,
      ).toBeLessThanOrEqual(card);
    }
  });
});
