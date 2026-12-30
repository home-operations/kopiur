import { describe, expect, it } from "vitest";

import {
  DOCTOR_COLUMNS,
  GATE_COLUMNS,
  MAINTENANCE_COLUMNS_WITH_ACTION,
  POLICY_COLUMNS,
  REPLICATION_COLUMNS,
  REPOSITORY_COLUMNS,
  RESTORE_COLUMNS,
  SCHEDULE_COLUMNS_WITH_ACTION,
  SNAPSHOT_COLUMNS,
} from "./listColumns";
import { type ColumnSpec, fitWidths, tableMinWidth } from "./tableColumns";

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

  it("every list ledger's default columns fit a desktop card unscrolled", () => {
    // Maintenance used to be the documented scroller: its two failure-count
    // columns are now off by default (the count rides in the last-run cell
    // when there is one), so its Run button is no longer off the card's edge.
    for (const [name, columns] of Object.entries({
      repositories: REPOSITORY_COLUMNS,
      policies: POLICY_COLUMNS,
      schedules: SCHEDULE_COLUMNS_WITH_ACTION,
      restores: RESTORE_COLUMNS,
      maintenance: MAINTENANCE_COLUMNS_WITH_ACTION,
      replications: REPLICATION_COLUMNS,
      snapshots: SNAPSHOT_COLUMNS,
    })) {
      const visible = columns.filter((c: ColumnSpec) => c.defaultHidden !== true);
      const widths = fitWidths(visible, {}, DESKTOP_CARD);
      expect(tableMinWidth(visible, widths), name).toBeLessThanOrEqual(DESKTOP_CARD);
      // The identity column is first and locked: the row's name leads.
      expect(visible[0], name).toMatchObject({ locked: true });
    }
  });

  it("every list ledger marks exactly one column as the state kept beside the name on a phone", () => {
    for (const [name, columns] of Object.entries({
      repositories: REPOSITORY_COLUMNS,
      policies: POLICY_COLUMNS,
      schedules: SCHEDULE_COLUMNS_WITH_ACTION,
      restores: RESTORE_COLUMNS,
      maintenance: MAINTENANCE_COLUMNS_WITH_ACTION,
      replications: REPLICATION_COLUMNS,
      snapshots: SNAPSHOT_COLUMNS,
      doctor: DOCTOR_COLUMNS,
      gates: GATE_COLUMNS,
    })) {
      expect(
        columns.filter((c: ColumnSpec) => c.primary === true),
        name,
      ).toHaveLength(1);
    }
  });
});
