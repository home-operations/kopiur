/**
 * Shared fixtures for the ColumnLedger tests: a four-column ledger over three
 * snapshot rows, mounted under a router, and readers for its stored widths and
 * header labels.
 */

import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRouter,
} from "@tanstack/react-router";
import { render, screen, within } from "@testing-library/react";

import { ColumnLedger } from "./ColumnLedger";
import { COLUMNS_KEY } from "./columnPrefs";
import type { ColumnSpec } from "./tableColumns";

export type Id = "name" | "phase" | "size" | "run";

export const COLUMNS: readonly ColumnSpec<Id>[] = [
  { id: "name", label: "Snapshot", width: 260, min: 200, locked: true, stripe: true },
  { id: "phase", label: "Phase", width: 130, min: 90 },
  { id: "size", label: "Size", width: 100, min: 70, numeric: true },
  { id: "run", label: "Run", width: 90, min: 90, locked: true, resizable: false },
];

export interface Row {
  name: string;
  phase: string;
  size: string;
}

export const ROWS: Row[] = [
  { name: "photos-1", phase: "Succeeded", size: "2 KiB" },
  { name: "photos-2", phase: "Failed", size: "—" },
];

/** Sizes as numbers, the empty cell as none. */
export function sortValue(row: Row, id: Id) {
  switch (id) {
    case "name":
      return row.name;
    case "phase":
      return row.phase;
    case "size":
      return row.size === "—" ? null : Number.parseFloat(row.size);
    case "run":
      return null;
  }
}

export function cell(row: Row, id: Id) {
  switch (id) {
    case "name":
      return row.name;
    case "phase":
      return row.phase;
    case "size":
      return row.size;
    case "run":
      return <button type="button">Run</button>;
  }
}

export interface MountOptions {
  columns?: readonly ColumnSpec<Id>[];
  path?: string;
  serverSorted?: boolean;
}

export async function mount(
  columns: readonly ColumnSpec<Id>[] = COLUMNS,
  options: MountOptions = {},
) {
  const ledger = (
    <ColumnLedger
      id="test"
      label="Test table"
      className="test-table"
      columns={columns}
      rows={ROWS}
      rowKey={(r) => r.name}
      rowProps={() => ({ "data-kind": "snapshot" })}
      cell={cell}
      sortValue={sortValue}
      serverSorted={options.serverSorted}
    />
  );
  const root = createRootRoute({ component: () => ledger });
  const router = createRouter({
    routeTree: root,
    history: createMemoryHistory({ initialEntries: [options.path ?? "/"] }),
  });
  render(<RouterProvider router={router} />);
  const table = await screen.findByRole("table", { name: "Test table" });
  return Object.assign(table, { router });
}

export const stored = () => JSON.parse(window.localStorage.getItem(COLUMNS_KEY) ?? "{}") as unknown;
export const headers = (table: HTMLElement) =>
  within(table)
    .getAllByRole("columnheader")
    .map((th) => th.querySelector(".ledger__label")?.textContent);
