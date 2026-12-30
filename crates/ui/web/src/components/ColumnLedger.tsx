import { useRouter, useRouterState } from "@tanstack/react-router";
import { type ReactNode, useId, useLayoutEffect, useState } from "react";
import { createPortal } from "react-dom";

import { EMPTY_CELL } from "../util/format";
import { ColumnHeader } from "./ColumnHeader";
import { ColumnPicker } from "./ColumnPicker";
import { useColumnPrefs } from "./columnPrefs";
import { ROW_LINK_ROW, followRowLink } from "./rowLink";
import {
  type ColumnSpec,
  type SortValue,
  type TableSort,
  columnWidth,
  foldColumns,
  fitWidths,
  nextSort,
  parseSort,
  sortDirectionWords,
  sortParam,
  sortRows,
  tableMinWidth,
  visibleColumns,
} from "./tableColumns";

/**
 * Attributes a row may carry: its kind, a state for styling, and
 * its own classes (merged with the whole-row link class, never replaced by it).
 */
type RowAttributes = Record<`data-${string}`, string | undefined> & {
  className?: string | undefined;
};

export interface ColumnLedgerProps<Row, Id extends string> {
  /** Names the table's stored layout; stable across releases. */
  id: string;
  /** The table's accessible name. */
  label: string;
  /** The table's own class, beside `ledger`. */
  className?: string | undefined;
  columns: readonly ColumnSpec<Id>[];
  rows: readonly Row[];
  rowKey: (row: Row) => string;
  rowProps?: ((row: Row) => RowAttributes) | undefined;
  /**
   * Every row carries an `a.row-link` to its object, and a click anywhere
   * else in the row follows it (`rowLink.ts`). Required wherever a cell
   * renders a `row-link` — the stylesheet no longer stretches the link.
   */
  rowLinks?: boolean | undefined;
  /** One cell's content. A `switch` over `Id`, so a new column cannot go undrawn. */
  cell: (row: Row, id: Id) => ReactNode;
  /**
   * What a sortable column (`ColumnSpec.sort`) orders by in one row — a
   * `switch` over `Id` like `cell`; `null` for none. Without it (or
   * `serverSorted`) no column sorts.
   */
  sortValue?: ((row: Row, id: Id) => SortValue) | undefined;
  /**
   * The rows arrive already in `?sort=` order (the server pages them): the
   * headers show the sort, and the rows are drawn as they came.
   */
  serverSorted?: boolean | undefined;
  /**
   * Where the table's own tools (the Columns menu) are drawn, for a page
   * whose toolbar already holds its filters: the element they are portalled
   * into, `null` until it has mounted. Left out, the tools take a row of
   * their own above the table.
   */
  toolsSlot?: HTMLElement | null | undefined;
}

/**
 * A list table whose columns a person can resize, hide and reorder — the
 * layout remembered per table, per browser (`columnPrefs.ts`).
 *
 * The table is laid out fixed: the `colgroup` says how wide each column is
 * and the last one takes what is left. Dragging a
 * column's edge changes that column and nothing else; the ones after it move
 * along, and the last gives or takes the difference. Text
 * in a cell still wraps (names break at `/` and `-`); nothing is cut off.
 *
 * It never scrolls sideways. In a card too narrow for every column at its
 * floor, the columns that fit stay columns and the rest fold into a line of
 * labelled values under each row (`foldColumns`) — on a phone, the name and
 * the row's state stay and everything else folds. It is still one table, with
 * the same row link, sorting and Columns menu.
 *
 * A column that declares a `sort` has its header as a button: the order is
 * the page's `?sort=` (one table per page), so it can be shared and Back
 * undoes it. Changing it drops `offset` — a new order starts at its top.
 */
export function ColumnLedger<Row, Id extends string>({
  id,
  label,
  className,
  columns,
  rows,
  rowKey,
  rowProps,
  rowLinks = false,
  cell,
  sortValue,
  serverSorted = false,
  toolsSlot,
}: ColumnLedgerProps<Row, Id>) {
  const prefs = useColumnPrefs(id);
  const sorts = sortValue !== undefined || serverSorted;
  const sortable = sorts ? columns : [];
  const [sort, setSort] = useTableSort(sortable);
  const shown =
    serverSorted || sortValue === undefined
      ? rows
      : sortRows(rows, sort, (row, column) => sortValue(row, column as Id));
  const visible = visibleColumns(columns, prefs);
  const [card, setCard] = useState<HTMLDivElement | null>(null);
  const cardWidth = useCardWidth(card);
  // The columns the card can hold; the rest fold under each row.
  const { kept, folded } = foldColumns(visible, prefs, cardWidth);
  const folds = folded.length > 0;
  const widths = fitWidths(kept, prefs, cardWidth);
  const floor = tableMinWidth(kept, widths);
  const classes = ["ledger", "ledger--fixed", folds ? "ledger--folded" : null, className]
    .filter(Boolean)
    .join(" ");
  const tools = <ColumnPicker table={id} label={label} columns={columns} />;
  // The name's header, which a row's folded values are announced under.
  const nameHeader = `${useId()}-name`;
  // A sort on a column that folded has no header left to show its arrow or
  // to click it off, so it is said — and cleared — above the table.
  const foldedSort = folded.find((spec) => spec.id === sort?.id && spec.sort !== undefined);
  const rowAttributes = (row: Row) => {
    const props = rowProps?.(row);
    return { ...props, className: props?.className };
  };
  // A row opens its object from anywhere in it; folded, "the row" is the pair
  // of table rows, so the group carries the link.
  const linked = rowLinks
    ? { className: ROW_LINK_ROW, onClick: followRowLink, onAuxClick: followRowLink }
    : {};
  const cells = (row: Row) =>
    kept.map((spec) => {
      const value = cell(row, spec.id);
      return (
        <td key={spec.id} className={cellClass(spec)}>
          {/* "Does not apply" is drawn one way in every table: the muted dash. */}
          {value === EMPTY_CELL ? <span className="absent">{EMPTY_CELL}</span> : value}
        </td>
      );
    });
  return (
    <div className="ledger-frame">
      {toolsSlot === undefined ? (
        <div className="ledger-tools">{tools}</div>
      ) : toolsSlot !== null ? (
        createPortal(tools, toolsSlot)
      ) : null}
      {foldedSort?.sort !== undefined && sort !== null ? (
        <p className="ledger-sort">
          <span>
            Sorted by {foldedSort.label}, {sortDirectionWords(foldedSort.sort, sort.descending)}
          </span>
          <button
            type="button"
            className="button button--quiet"
            aria-label="Clear the sort"
            onClick={() => {
              setSort(null);
            }}
          >
            Clear
          </button>
        </p>
      ) : null}
      <div ref={setCard} className="ledger-scroll">
        <table
          className={classes}
          aria-label={label}
          // Folded, the table is exactly as wide as its card and never scrolls.
          style={{ width: "100%", minWidth: folds ? undefined : `${String(floor)}px` }}
        >
          <colgroup>
            {kept.map((spec, i) => {
              // One column has no width of its own and takes the room the
              // others leave, so the table always meets the card's edge and a
              // drag never pulls on a column it was not made on: the last
              // one — or, folded, the name, with the others at their floors.
              const flexible = folds ? i === 0 : i === kept.length - 1;
              const width = folds ? needWidth(spec, prefs) : (widths[i] ?? spec.width);
              return (
                <col key={spec.id} style={flexible ? undefined : { width: `${String(width)}px` }} />
              );
            })}
          </colgroup>
          <thead>
            <tr>
              {kept.map((spec, i) => (
                <ColumnHeader
                  key={spec.id}
                  id={i === 0 ? nameHeader : undefined}
                  table={id}
                  spec={spec}
                  width={widths[i] ?? spec.width}
                  // Nothing is dragged in a card with no room to give.
                  last={folds || i === kept.length - 1}
                  sort={sorts ? (sort?.id === spec.id ? sort : null) : undefined}
                  onSort={() => {
                    setSort(nextSort(sort, spec));
                  }}
                />
              ))}
            </tr>
          </thead>
          {folds ? (
            shown.map((row) => (
              <tbody
                key={rowKey(row)}
                {...linked}
                className={["ledger__group", linked.className].filter(Boolean).join(" ")}
              >
                <tr {...rowAttributes(row)}>{cells(row)}</tr>
                <FoldedRow
                  span={kept.length}
                  headers={nameHeader}
                  columns={folded}
                  row={row}
                  cell={cell}
                />
              </tbody>
            ))
          ) : (
            <tbody>
              {shown.map((row) => {
                const props = rowAttributes(row);
                return (
                  <tr
                    key={rowKey(row)}
                    {...props}
                    {...linked}
                    className={
                      [props.className, linked.className].filter(Boolean).join(" ") || undefined
                    }
                  >
                    {cells(row)}
                  </tr>
                );
              })}
            </tbody>
          )}
        </table>
      </div>
    </div>
  );
}

/** The width a column is held at when the table is folded: someone's own, or its floor. */
function needWidth(spec: ColumnSpec, prefs: { width?: Readonly<Record<string, number>> }): number {
  return prefs.width?.[spec.id] !== undefined ? columnWidth(spec, prefs) : spec.min;
}

/**
 * The columns that did not fit, as a line of labelled values under their row
 * — still a row of the table, spanning it.
 */
function FoldedRow<Row, Id extends string>({
  span,
  headers,
  columns,
  row,
  cell,
}: {
  span: number;
  /** The name column's header: the one header these values belong under. */
  headers: string;
  columns: readonly ColumnSpec<Id>[];
  row: Row;
  cell: (row: Row, id: Id) => ReactNode;
}) {
  const pairs = columns
    .map((spec) => ({ spec, value: cell(row, spec.id) }))
    // "Does not apply" is a dash in a column; as a line of text it is a
    // label with nothing after it.
    .filter(({ value }) => value !== null && value !== EMPTY_CELL);
  if (pairs.length === 0) return null;
  return (
    <tr className="ledger__fold">
      {/* It spans every column so it has the row's width, but it is not a
          value of each of them: each pair carries its own label, and the
          cell is announced under the name alone. */}
      <td colSpan={span} headers={headers}>
        <dl className="ledger__rest">
          {pairs.map(({ spec, value }) => (
            <div key={spec.id} className="ledger__pair">
              {/* A column of buttons needs no caption beside its button. */}
              <dt className={spec.resizable === false ? "visually-hidden" : undefined}>
                {spec.label}
              </dt>
              <dd className={spec.className}>{value}</dd>
            </div>
          ))}
        </dl>
      </td>
    </tr>
  );
}

/**
 * The page's `?sort=`, read against this table's columns, and how to change
 * it. Each change is a history entry, so Back steps through the sorts; the
 * page keeps its place.
 */
function useTableSort(
  columns: readonly ColumnSpec[],
): [TableSort | null, (next: TableSort | null) => void] {
  const router = useRouter();
  const location = useRouterState({ select: (s) => s.location });
  const search = location.search as Record<string, unknown>;
  const sort = parseSort(search.sort, columns);
  const set = (next: TableSort | null) => {
    const rest = Object.fromEntries(
      Object.entries(search).filter(([key]) => key !== "sort" && key !== "offset"),
    );
    const param = sortParam(next);
    void router.navigate({
      to: location.pathname,
      search: (param === undefined ? rest : { ...rest, sort: param }) as never,
      resetScroll: false,
    });
  };
  return [sort, set];
}

/**
 * How wide the card is inside its border, kept current as the window or the
 * sidebar changes it; `null` until it is laid out (or where nothing can
 * measure it, as under test).
 */
function useCardWidth(node: HTMLDivElement | null): number | null {
  const [width, setWidth] = useState<number | null>(null);
  // Measured before the first paint: a phone must not see the wide table
  // flash by before it is stacked.
  useLayoutEffect(() => {
    if (node === null || typeof ResizeObserver === "undefined") return undefined;
    const measure = () => {
      const next = node.clientWidth;
      setWidth(next > 0 ? next : null);
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(node);
    return () => {
      observer.disconnect();
    };
  }, [node]);
  return width;
}

function cellClass(spec: ColumnSpec): string | undefined {
  const classes = [spec.numeric === true ? "num" : null, spec.className ?? null].filter(
    (c): c is string => c !== null,
  );
  return classes.length > 0 ? classes.join(" ") : undefined;
}
