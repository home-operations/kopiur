import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { nth } from "../test-utils";
import { forgetColumnPrefs, setHidden } from "./columnPrefs";
import { COLUMNS, type Id, headers, mount } from "./ColumnLedger.test-utils";
import { type ColumnSpec, foldColumns } from "./tableColumns";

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

describe("foldColumns", () => {
  const ids = (columns: readonly ColumnSpec[]) => columns.map((c) => c.id);

  it("keeps every column while the card holds them at their floors", () => {
    // 200 + 90 + 70 + 90.
    expect(foldColumns(WITH_STATE, {}, 450)).toEqual({ kept: [...WITH_STATE], folded: [] });
    // Not laid out yet: nothing is known, so nothing folds.
    expect(foldColumns(WITH_STATE, {}, null).folded).toEqual([]);
  });

  it("folds from the right, keeping the name, the state and the row's button first", () => {
    const { kept, folded } = foldColumns(WITH_STATE, {}, 445);
    expect(ids(kept)).toEqual(["name", "phase", "run"]);
    expect(ids(folded)).toEqual(["size"]);
  });

  it("keeps only the name and the state on a phone, and never fewer", () => {
    expect(ids(foldColumns(WITH_STATE, {}, 300).kept)).toEqual(["name", "phase"]);
    expect(ids(foldColumns(WITH_STATE, {}, 120).kept)).toEqual(["name", "phase"]);
    // A table that marks no state keeps its name.
    expect(ids(foldColumns(COLUMNS, {}, 120).kept)).toEqual(["name"]);
  });

  it("gives the name room for one line before it keeps another column", () => {
    // At its 200px floor the name and all three columns would fit 449 but for
    // a pixel; once something folds the name is held at its declared 260, so
    // a second column folds rather than the name wrapping.
    expect(ids(foldColumns(WITH_STATE, {}, 430).kept)).toEqual(["name", "phase"]);
  });

  it("counts a width someone dragged a column to", () => {
    // With Phase dragged to 200 the floors no longer fit 555, and Size folds.
    const { folded } = foldColumns(WITH_STATE, { width: { phase: 200 } }, 555);
    expect(ids(folded)).toEqual(["size"]);
  });
});

describe("ColumnLedger in a card too narrow for its columns", () => {
  it("folds what does not fit into labelled values under each row, on a phone the name and state stay", async () => {
    cardWidth(300);
    const table = await mount(WITH_STATE);
    expect(table).toHaveClass("ledger--folded");
    // Two columns left to head; nothing is off to the side to scroll to.
    expect(headers(table)).toEqual(["Snapshot", "Phase"]);
    expect(table.style.minWidth).toBe("");
    const group = nth(Array.from(table.querySelectorAll<HTMLElement>("tbody")), 0);
    const [main, fold] = Array.from(group.querySelectorAll<HTMLElement>("tr"));
    expect(Array.from(main?.querySelectorAll("td") ?? []).map((td) => td.textContent)).toEqual([
      "photos-1",
      "Succeeded",
    ]);
    expect(main).toHaveAttribute("data-kind", "snapshot");
    const pairs = Array.from(fold?.querySelectorAll<HTMLElement>(".ledger__pair") ?? []);
    expect(pairs.map((p) => p.querySelector("dt")?.textContent)).toEqual(["Size", "Run"]);
    expect(nth(pairs, 0).querySelector("dd")).toHaveTextContent("2 KiB");
    // The row's button is still there, and needs no caption beside it.
    expect(within(nth(pairs, 1)).getByRole("button", { name: "Run" })).toBeInTheDocument();
    expect(nth(pairs, 1).querySelector("dt")).toHaveClass("visually-hidden");
    // A value that does not apply is not a label with a dash after it.
    const second = nth(Array.from(table.querySelectorAll<HTMLElement>("tbody")), 1);
    expect(
      Array.from(second.querySelectorAll(".ledger__pair dt")).map((dt) => dt.textContent),
    ).toEqual(["Run"]);
  });

  it("keeps as many columns as fit on a card in between", async () => {
    cardWidth(445);
    const table = await mount(WITH_STATE);
    expect(headers(table)).toEqual(["Snapshot", "Phase", "Run"]);
    expect(
      Array.from(table.querySelectorAll(".ledger__pair dt")).map((dt) => dt.textContent),
    ).toEqual(["Size"]);
  });

  it("still sorts by the columns it kept, and offers no resize handle", async () => {
    cardWidth(300);
    const table = await mount(WITH_STATE);
    expect(within(table).queryByRole("separator")).toBeNull();
    await userEvent.click(within(table).getByRole("button", { name: "Sort by Phase" }));
    expect(
      Array.from(table.querySelectorAll("tbody")).map((g) => g.querySelector("td")?.textContent),
    ).toEqual(["photos-2", "photos-1"]);
  });

  it("says a sort on a folded column above the table, and lets it be cleared", async () => {
    cardWidth(300);
    const sized: readonly ColumnSpec<Id>[] = WITH_STATE.map((c) =>
      c.id === "size" ? { ...c, sort: "number" as const } : c,
    );
    const table = await mount(sized, { path: "/?sort=-size" });
    // Size has no header here to carry the arrow, so the order is said in words.
    expect(headers(table)).toEqual(["Snapshot", "Phase"]);
    const note = screen.getByText(/^Sorted by/);
    expect(note).toHaveTextContent("Sorted by Size, largest first");
    await userEvent.click(screen.getByRole("button", { name: "Clear the sort" }));
    expect(screen.queryByText(/^Sorted by/)).toBeNull();
    expect(table.router.state.location.search).toEqual({});
  });

  it("says nothing extra about a sort on a column that still has its header", async () => {
    cardWidth(300);
    await mount(WITH_STATE, { path: "/?sort=phase" });
    expect(screen.queryByText(/^Sorted by/)).toBeNull();
  });

  it("announces the folded values under the row's name only, not under every header", async () => {
    cardWidth(300);
    const table = await mount(WITH_STATE);
    const name = within(table).getByRole("columnheader", { name: /Snapshot/ });
    const fold = table.querySelector(".ledger__fold > td");
    expect(name.id).not.toBe("");
    expect(fold).toHaveAttribute("headers", name.id);
  });

  it("leaves a column a person hid out of the fold too", async () => {
    cardWidth(300);
    setHidden("test", "size", true);
    const table = await mount(WITH_STATE);
    expect(
      Array.from(
        nth(Array.from(table.querySelectorAll("tbody")), 0).querySelectorAll(".ledger__pair dt"),
      ).map((dt) => dt.textContent),
    ).toEqual(["Run"]);
    expect(screen.getByRole("button", { name: "Columns, 1 hidden" })).toBeInTheDocument();
  });

  it("is an ordinary table of columns on a card wide enough for one", async () => {
    cardWidth(760);
    const table = await mount(WITH_STATE);
    expect(table).not.toHaveClass("ledger--folded");
    expect(headers(table)).toEqual(["Snapshot", "Phase", "Size", "Run"]);
    expect(table.querySelectorAll("tbody")).toHaveLength(1);
  });
});
