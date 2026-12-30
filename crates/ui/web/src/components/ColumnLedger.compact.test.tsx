import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { bodyRows, nth } from "../test-utils";
import { forgetColumnPrefs, setHidden } from "./columnPrefs";
import { COLUMNS, type Id, headers, mount } from "./ColumnLedger.test-utils";
import { type ColumnSpec, compactColumns } from "./tableColumns";

/** The test ledger with its Phase column marked as the row's state. */
const WITH_STATE: readonly ColumnSpec<Id>[] = COLUMNS.map((c) =>
  c.id === "phase" ? { ...c, primary: true, sort: "text" as const } : c,
);

/** A card `width` pixels wide: jsdom lays nothing out, so the ledger is told. */
function cardWidth(width: number) {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe = vi.fn();
      disconnect = vi.fn();
    },
  );
  vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockReturnValue(width);
}

beforeEach(() => {
  window.localStorage.clear();
  forgetColumnPrefs();
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("compactColumns", () => {
  it("keeps the name and the state as columns and folds the rest, in order", () => {
    const layout = compactColumns(WITH_STATE);
    expect(layout?.identity.id).toBe("name");
    expect(layout?.primary?.id).toBe("phase");
    expect(layout?.rest.map((c) => c.id)).toEqual(["size", "run"]);
  });

  it("folds every other column when the table marks no state, or its state is hidden", () => {
    expect(compactColumns(COLUMNS)?.primary).toBeUndefined();
    expect(compactColumns(COLUMNS)?.rest.map((c) => c.id)).toEqual(["phase", "size", "run"]);
    expect(compactColumns([])).toBeNull();
  });
});

describe("ColumnLedger on a phone", () => {
  it("stacks each row: name and state first, every other column a labelled value under the name", async () => {
    cardWidth(382);
    const table = await mount(WITH_STATE);
    expect(table).toHaveClass("ledger--stacked");
    // Two columns left to head; nothing is off to the side to scroll to.
    expect(headers(table)).toEqual(["Snapshot", "Phase"]);
    expect(table.style.minWidth).toBe("");
    const row = nth(bodyRows(table), 0);
    expect(row.querySelectorAll("td")).toHaveLength(1);
    expect(row.querySelector(".ledger__lead-name")).toHaveTextContent("photos-1");
    expect(row.querySelector(".ledger__lead-state")).toHaveTextContent("Succeeded");
    const pairs = Array.from(row.querySelectorAll<HTMLElement>(".ledger__pair"));
    expect(pairs.map((p) => p.querySelector("dt")?.textContent)).toEqual(["Size", "Run"]);
    expect(nth(pairs, 0).querySelector("dd")).toHaveTextContent("2 KiB");
    // The row's button is still there, and needs no caption beside it.
    expect(within(nth(pairs, 1)).getByRole("button", { name: "Run" })).toBeInTheDocument();
    expect(nth(pairs, 1).querySelector("dt")).toHaveClass("visually-hidden");
    expect(row).toHaveAttribute("data-kind", "snapshot");
  });

  it("still sorts by the name and the state, and offers no resize handle", async () => {
    cardWidth(382);
    const table = await mount(WITH_STATE);
    expect(within(table).queryByRole("separator")).toBeNull();
    await userEvent.click(within(table).getByRole("button", { name: "Sort by Phase" }));
    expect(bodyRows(table).map((r) => r.querySelector(".ledger__lead-name")?.textContent)).toEqual([
      "photos-2",
      "photos-1",
    ]);
  });

  it("leaves a column a person hid out of the stack too", async () => {
    cardWidth(382);
    setHidden("test", "size", true);
    const table = await mount(WITH_STATE);
    const row = nth(bodyRows(table), 0);
    expect(
      Array.from(row.querySelectorAll(".ledger__pair dt")).map((dt) => dt.textContent),
    ).toEqual(["Run"]);
    expect(screen.getByRole("button", { name: "Columns, 1 hidden" })).toBeInTheDocument();
  });

  it("stays a table of columns on a card wide enough for one", async () => {
    cardWidth(760);
    const table = await mount(WITH_STATE);
    expect(table).not.toHaveClass("ledger--stacked");
    expect(headers(table)).toEqual(["Snapshot", "Phase", "Size", "Run"]);
  });
});
