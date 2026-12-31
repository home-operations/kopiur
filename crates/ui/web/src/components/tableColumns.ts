/**
 * Which columns a list table shows, in what order, and how wide — the rules,
 * kept apart from storage and from React so each one can be pinned by a test.
 *
 * A table declares its columns once ({@link ColumnSpec}); a person's changes
 * are layered on top as {@link TablePrefs}. Only what someone changed is ever
 * stored, so a column added to a table later simply appears in its declared
 * place, and one removed is ignored wherever it was remembered — there is no
 * schema to migrate.
 *
 * The first column of every table is `locked`: it carries the object's name,
 * the link that makes the whole row open the object, so it can
 * neither be hidden nor moved off the left edge. Action columns are locked at
 * the other end for the same reason — a row's button stays where the hand
 * expects it.
 */

/** No column grows past this, however far it is dragged. */
export const MAX_COLUMN_WIDTH = 800;
/** One arrow-key press on a resize handle. */
export const COLUMN_STEP = 16;

export interface ColumnSpec<Id extends string = string> {
  /** Stable: stored preferences key on it. */
  id: Id;
  /** The header's words, and the column picker's. */
  label: string;
  /**
   * Its width in pixels, until someone drags it. (The last column on screen
   * takes whatever room is left instead; see `ColumnLedger`.)
   */
  width: number;
  /** The narrowest a drag may make it; enough for the header word. */
  min: number;
  /** Right-aligned tabular figures. */
  numeric?: boolean;
  /** Cannot be hidden or moved. */
  locked?: boolean;
  /** Defaults to true; false for a column of buttons. */
  resizable?: boolean;
  /** Off until someone turns it on. */
  defaultHidden?: boolean;
  /**
   * The column that stays beside the name however narrow the card — the
   * row's state. One per table; see {@link foldColumns}.
   */
  primary?: boolean;
  /** Extra classes on this column's cells. */
  className?: string;
  /**
   * Sortable, and how its values compare. Set only where an order means
   * something — never on a list of references, prose, a cron line or a button.
   */
  sort?: SortKind;
}

/**
 * How a column's values compare, and so which way its first click runs:
 * names A to Z, numbers largest first, times newest first, states worst
 * first (their index in `HEALTH_ORDER`, so ascending is worst first).
 */
export type SortKind = "text" | "number" | "time" | "state";

/** The column a table is ordered by, and which way. */
export interface TableSort {
  id: string;
  descending: boolean;
}

/** One row's value in a sortable column; `null` when it has none. */
export type SortValue = string | number | null;

/** `?sort=` read against this table: a sortable column of it, or nothing. */
export function parseSort(raw: unknown, specs: readonly ColumnSpec[]): TableSort | null {
  if (typeof raw !== "string") return null;
  const descending = raw.startsWith("-");
  const id = descending ? raw.slice(1) : raw;
  const spec = specs.find((s) => s.id === id);
  return spec?.sort !== undefined ? { id, descending } : null;
}

/** An object column's value: its name, then its namespace for a tie. */
export function nameValue(name: string, namespace?: string | null): string {
  return namespace === null || namespace === undefined ? name : `${name} ${namespace}`;
}

/** An RFC 3339 instant as a time column's value: `null` when absent or unreadable. */
export function timeValue(at: string | null | undefined): number | null {
  if (at === null || at === undefined) return null;
  const ms = Date.parse(at);
  return Number.isNaN(ms) ? null : ms;
}

/** A sort as `?sort=`: the column id, `-` in front for descending. */
export function sortParam(sort: TableSort | null): string | undefined {
  if (sort === null) return undefined;
  return sort.descending ? `-${sort.id}` : sort.id;
}

/** Which way a sorted column runs, in words: "largest first", "A to Z". */
export function sortDirectionWords(kind: SortKind, descending: boolean): string {
  switch (kind) {
    case "text":
      return descending ? "Z to A" : "A to Z";
    case "number":
      return descending ? "largest first" : "smallest first";
    case "time":
      return descending ? "newest first" : "oldest first";
    case "state":
      return descending ? "healthiest first" : "worst first";
    default:
      return kind satisfies never;
  }
}

/** Whether a column's first click sorts it descending. */
export function startsDescending(kind: SortKind): boolean {
  switch (kind) {
    case "number":
    case "time":
      return true;
    case "text":
    case "state":
      return false;
    default:
      return kind satisfies never;
  }
}

/**
 * What a click on `spec`'s header does: a new column starts the way its kind
 * reads, the same column reverses, and a click on the reversed one lets go —
 * back to the order the server sent.
 */
export function nextSort(current: TableSort | null, spec: ColumnSpec): TableSort | null {
  if (spec.sort === undefined) return current;
  const first = startsDescending(spec.sort);
  if (current?.id !== spec.id) return { id: spec.id, descending: first };
  return current.descending === first ? { id: spec.id, descending: !first } : null;
}

const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });

/**
 * `rows` ordered by `sort`, stably: ties keep the server's order, and a row
 * with no value sits last whichever way the column runs. Text compares
 * naturally (`photos-2` before `photos-10`), ignoring case.
 */
export function sortRows<R>(
  rows: readonly R[],
  sort: TableSort | null,
  value: (row: R, id: string) => SortValue,
): R[] {
  if (sort === null) return [...rows];
  const sign = sort.descending ? -1 : 1;
  return rows
    .map((row) => ({ row, v: value(row, sort.id) }))
    .sort((a, b) => {
      if (a.v === null || b.v === null) return a.v === b.v ? 0 : a.v === null ? 1 : -1;
      const order =
        typeof a.v === "number" && typeof b.v === "number"
          ? a.v - b.v
          : collator.compare(String(a.v), String(b.v));
      return sign * order;
    })
    .map(({ row }) => row);
}

/** What one person changed about one table. */
export interface TablePrefs {
  /** `true` hides a column, `false` shows one that is hidden by default. */
  hidden?: Readonly<Record<string, boolean>>;
  /** Widths someone dragged to, in pixels. */
  width?: Readonly<Record<string, number>>;
  /** The movable columns, in the order someone put them. */
  order?: readonly string[];
}

export function isVisible(spec: ColumnSpec, prefs: TablePrefs): boolean {
  if (spec.locked === true) return true;
  const stored = prefs.hidden?.[spec.id];
  return stored === undefined ? spec.defaultHidden !== true : !stored;
}

/**
 * The movable columns in their current order: the stored order with ids that
 * no longer exist (or repeat) dropped, then any column it does not mention, in
 * declaration order.
 */
export function movableOrder(specs: readonly ColumnSpec[], prefs: TablePrefs): string[] {
  const movable = specs.filter((s) => s.locked !== true).map((s) => s.id);
  const known = new Set(movable);
  const seen = new Set<string>();
  const order: string[] = [];
  for (const id of prefs.order ?? []) {
    if (known.has(id) && !seen.has(id)) {
      seen.add(id);
      order.push(id);
    }
  }
  return [...order, ...movable.filter((id) => !seen.has(id))];
}

/**
 * Every column in display order, hidden ones included (so a column shown
 * again comes back where it was). Locked columns keep their declared index;
 * the movable ones fill the other slots in their current order.
 */
export function orderedColumns<C extends ColumnSpec>(specs: readonly C[], prefs: TablePrefs): C[] {
  const byId = new Map(specs.map((s) => [s.id, s]));
  const queue = movableOrder(specs, prefs);
  return specs.map((spec) => {
    if (spec.locked === true) return spec;
    const next = queue.shift();
    return (next === undefined ? undefined : byId.get(next)) ?? spec;
  });
}

/** The columns on screen, in order. Never empty: a table always has its first column. */
export function visibleColumns<C extends ColumnSpec>(specs: readonly C[], prefs: TablePrefs): C[] {
  const shown = orderedColumns(specs, prefs).filter((s) => isVisible(s, prefs));
  const first = specs[0];
  return shown.length > 0 || first === undefined ? shown : [first];
}

/** The room a folded table holds for the name before it keeps another column. */
export const NAME_ROOM = 280;

/** How a table's visible columns are drawn in a card too narrow for all of them. */
export interface FoldedColumns<C> {
  /** The columns that stay columns, in display order; the first is the name. */
  kept: C[];
  /** The rest, in display order: labelled values on a line under the row. */
  folded: C[];
}

/**
 * Which columns a card `available` pixels wide can hold, and which fold under
 * the row instead.
 *
 * A table that scrolls sideways hides a row's state, its times and its button
 * behind a gesture nobody knows to make — on a phone, all of them. So a table
 * never scrolls: the columns that fit at their floors stay columns, and every
 * other one becomes a labelled value on a line under the row. Nothing is
 * dropped, and nothing is off to the side.
 *
 * What is kept, in order of claim: the name (always), the table's one
 * `primary` column — the row's state — (always), a column of buttons, then
 * the other columns as they stand, left to right, until one does not fit;
 * that one and everything after it fold. On a phone that is the name and the
 * state; on a desktop card it is every column, and nothing folds. A person's
 * own order, hidden columns and dragged widths all still apply.
 *
 * With the room unknown (not laid out yet), nothing folds.
 */
export function foldColumns<C extends ColumnSpec>(
  visible: readonly C[],
  prefs: TablePrefs,
  available: number | null,
): FoldedColumns<C> {
  const [identity, ...others] = visible;
  const floor = (c: ColumnSpec) =>
    prefs.width?.[c.id] !== undefined ? columnWidth(c, prefs) : c.min;
  if (
    identity === undefined ||
    available === null ||
    available <= 0 ||
    visible.reduce((sum, c) => sum + floor(c), 0) <= available
  ) {
    return { kept: [...visible], folded: [] };
  }
  // Once something has to fold, the name is given room to stay on one line
  // before another column is: a row of four columns beside a name wrapped
  // onto three lines is no easier to read than the scroll it replaced.
  const need = (c: ColumnSpec) =>
    c === identity ? Math.max(floor(c), Math.min(c.width, NAME_ROOM)) : floor(c);
  const primary = others.find((c) => c.primary === true);
  const buttons = others.filter((c) => c.resizable === false && c !== primary);
  const rest = others.filter((c) => c !== primary && !buttons.includes(c));
  const kept = new Set<C>([identity, ...(primary !== undefined ? [primary] : [])]);
  let used = need(identity) + (primary !== undefined ? need(primary) : 0);
  for (const column of [...buttons, ...rest]) {
    if (used + need(column) > available) break;
    kept.add(column);
    used += need(column);
  }
  return {
    kept: visible.filter((c) => kept.has(c)),
    folded: visible.filter((c) => !kept.has(c)),
  };
}

/** Hidden columns a person could turn back on. */
export function hiddenCount(specs: readonly ColumnSpec[], prefs: TablePrefs): number {
  return specs.filter((s) => s.locked !== true && !isVisible(s, prefs)).length;
}

/** `order` with `id` moved to position `to` (clamped to the ends). */
export function moveColumn(order: readonly string[], id: string, to: number): string[] {
  const from = order.indexOf(id);
  if (from === -1) return [...order];
  const rest = order.filter((o) => o !== id);
  const at = Math.max(0, Math.min(rest.length, to));
  return [...rest.slice(0, at), id, ...rest.slice(at)];
}

export function clampWidth(spec: ColumnSpec, px: number): number {
  if (!Number.isFinite(px)) return spec.min;
  return Math.max(spec.min, Math.min(MAX_COLUMN_WIDTH, Math.round(px)));
}

/** The width someone dragged a column to, or the one it declares. */
export function columnWidth(spec: ColumnSpec, prefs: TablePrefs): number {
  const stored = prefs.width?.[spec.id];
  return stored !== undefined ? clampWidth(spec, stored) : spec.width;
}

/**
 * The width each visible column is drawn at in a card `available` pixels
 * wide.
 *
 * A width someone chose is kept as chosen. The rest start at their declared
 * width and, when the card is too narrow for every declared width, give up
 * their slack evenly — each by the same share of the distance to its floor —
 * so the table reaches the point where it has to scroll as late as it can.
 *
 * That share is worked out from the card and the declared widths **only**,
 * never from what anyone dragged: resizing one column must not move another.
 * With the room unknown (not laid out yet), the declared widths stand.
 * Shares round DOWN, so the columns never add up to a pixel more than the
 * card — a one-pixel overflow still scrolls, and still clips the last column.
 */
export function fitWidths(
  columns: readonly ColumnSpec[],
  prefs: TablePrefs,
  available: number | null,
): number[] {
  const declared = columns.reduce((sum, c) => sum + c.width, 0);
  const floors = columns.reduce((sum, c) => sum + c.min, 0);
  const share =
    available === null || available <= 0 || available >= declared || declared === floors
      ? 1
      : Math.max(0, (available - floors) / (declared - floors));
  return columns.map((c) =>
    prefs.width?.[c.id] !== undefined
      ? columnWidth(c, prefs)
      : Math.floor(c.min + (c.width - c.min) * share),
  );
}

/**
 * The narrowest the table may be: every column at the width it is drawn at,
 * and the last — which takes the room left over — at its floor. Wider than
 * its card, it scrolls inside it.
 */
export function tableMinWidth(columns: readonly ColumnSpec[], widths: readonly number[]): number {
  return columns.reduce(
    (sum, c, i) => sum + (i === columns.length - 1 ? c.min : (widths[i] ?? c.width)),
    0,
  );
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function pick<T>(value: unknown, keep: (v: unknown) => v is T): Record<string, T> | undefined {
  if (!isRecord(value)) return undefined;
  const out: Record<string, T> = {};
  for (const [key, v] of Object.entries(value)) {
    if (keep(v)) out[key] = v;
  }
  return out;
}

const isBoolean = (v: unknown): v is boolean => typeof v === "boolean";
const isWidth = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v) && v > 0;

function parseTable(value: unknown): TablePrefs | undefined {
  if (!isRecord(value)) return undefined;
  const prefs: { -readonly [K in keyof TablePrefs]: TablePrefs[K] } = {};
  const hidden = pick(value.hidden, isBoolean);
  const width = pick(value.width, isWidth);
  if (hidden !== undefined) prefs.hidden = hidden;
  if (width !== undefined) prefs.width = width;
  if (Array.isArray(value.order)) {
    prefs.order = value.order.filter((id): id is string => typeof id === "string");
  }
  return prefs;
}

/** Every table's stored preferences; anything malformed is dropped, never thrown. */
export function parsePrefs(raw: string | null): Record<string, TablePrefs> {
  if (raw === null || raw.trim() === "") return {};
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return {};
  }
  if (!isRecord(parsed)) return {};
  const out: Record<string, TablePrefs> = {};
  for (const [table, value] of Object.entries(parsed)) {
    const prefs = parseTable(value);
    if (prefs !== undefined) out[table] = prefs;
  }
  return out;
}
