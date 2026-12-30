import { useRouter, useRouterState } from "@tanstack/react-router";
import { type ReactNode, useLayoutEffect, useState } from "react";
import { createPortal } from "react-dom";

import { EMPTY_CELL } from "../util/format";
import { ColumnHeader } from "./ColumnHeader";
import { ColumnPicker } from "./ColumnPicker";
import { useColumnPrefs } from "./columnPrefs";
import { ROW_LINK_ROW, followRowLink } from "./rowLink";
import {
  COMPACT_BELOW,
  type ColumnSpec,
  type SortValue,
  type TableSort,
  compactColumns,
  fitWidths,
  nextSort,
  parseSort,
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
 * The table is laid out fixed: the `colgroup` says how wide each column is,
 * the last one takes what is left, and when the columns add up to more than
 * the card the table scrolls inside it rather than squeezing them. Dragging a
 * column's edge changes that column and nothing else; the ones after it move
 * along, and the last gives or takes the difference. Text
 * in a cell still wraps (names break at `/` and `-`); nothing is cut off.
 *
 * On a card too narrow for columns (a phone, `COMPACT_BELOW`) the table is
 * drawn stacked instead of scrolled: the name and the row's state stay
 * columns, and every other column is a labelled value under the name
 * (`compactColumns`). It is still a table, with the same row link.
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
  const widths = fitWidths(visible, prefs, cardWidth);
  const floor = tableMinWidth(visible, widths);
  const classes = ["ledger", "ledger--fixed", className].filter(Boolean).join(" ");
  const tools = <ColumnPicker table={id} label={label} columns={columns} />;
  const stacked = cardWidth !== null && cardWidth < COMPACT_BELOW ? compactColumns(visible) : null;
  const header = (spec: ColumnSpec<Id>, i: number, fixed: boolean) => (
    <ColumnHeader
      key={spec.id}
      table={id}
      spec={spec}
      width={widths[i] ?? spec.width}
      last={fixed || i === visible.length - 1}
      sort={sorts ? (sort?.id === spec.id ? sort : null) : undefined}
      onSort={() => {
        setSort(nextSort(sort, spec));
      }}
    />
  );
  const rowAttributes = (row: Row) => {
    const props = rowProps?.(row);
    const className =
      [props?.className, rowLinks ? ROW_LINK_ROW : null].filter(Boolean).join(" ") || undefined;
    return {
      ...props,
      className,
      ...(rowLinks ? { onClick: followRowLink, onAuxClick: followRowLink } : {}),
    };
  };
  return (
    <div className="ledger-frame">
      {toolsSlot === undefined ? (
        <div className="ledger-tools">{tools}</div>
      ) : toolsSlot !== null ? (
        createPortal(tools, toolsSlot)
      ) : null}
      <div ref={setCard} className="ledger-scroll">
        {stacked !== null ? (
          <table className={`${classes} ledger--stacked`} aria-label={label}>
            <thead>
              <tr>
                {header(stacked.identity, 0, true)}
                {stacked.primary !== undefined ? header(stacked.primary, 1, true) : null}
              </tr>
            </thead>
            <tbody>
              {shown.map((row) => (
                <tr key={rowKey(row)} {...rowAttributes(row)}>
                  <td colSpan={stacked.primary !== undefined ? 2 : 1}>
                    <div className="ledger__lead">
                      <div className="ledger__lead-name">{cell(row, stacked.identity.id)}</div>
                      {stacked.primary !== undefined ? (
                        <div className="ledger__lead-state">{cell(row, stacked.primary.id)}</div>
                      ) : null}
                    </div>
                    {stacked.rest.length > 0 ? (
                      <dl className="ledger__rest">
                        {stacked.rest.map((spec) => {
                          const value = cell(row, spec.id);
                          // "Does not apply" is a dash in a column; as a line
                          // of text it is a label with nothing after it.
                          if (value === null || value === EMPTY_CELL) return null;
                          return (
                            <div key={spec.id} className="ledger__pair">
                              {/* A column of buttons needs no caption beside its button. */}
                              <dt
                                className={spec.resizable === false ? "visually-hidden" : undefined}
                              >
                                {spec.label}
                              </dt>
                              <dd className={spec.className}>{value}</dd>
                            </div>
                          );
                        })}
                      </dl>
                    ) : null}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        ) : (
          <table
            className={classes}
            aria-label={label}
            style={{ width: "100%", minWidth: `${String(floor)}px` }}
          >
            <colgroup>
              {visible.map((spec, i) => {
                // The last column has no width of its own: it takes the room
                // the others leave, so the table always meets the card's edge
                // and a drag never pulls on a column it was not made on.
                const last = i === visible.length - 1;
                return (
                  <col
                    key={spec.id}
                    style={last ? undefined : { width: `${String(widths[i] ?? spec.width)}px` }}
                  />
                );
              })}
            </colgroup>
            <thead>
              <tr>{visible.map((spec, i) => header(spec, i, false))}</tr>
            </thead>
            <tbody>
              {shown.map((row) => (
                <tr key={rowKey(row)} {...rowAttributes(row)}>
                  {visible.map((spec) => (
                    <td key={spec.id} className={cellClass(spec)}>
                      {cell(row, spec.id)}
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
    </div>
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
