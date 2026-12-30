# Primitives

The atoms every screen is built from. Class names are the SPA's own
(`crates/ui/web/src/styles/primitives/`). Values come from `tokens.md`; none is
repeated here unless it is the point.

## Status

`HealthBadge` (a wire `Health`) / `LampBadge` (any `Lamp` from
`components/health.ts`): **an icon and a word, always together.**

```html
<span class="health" data-health="healthy"><svg aria-hidden="true" /><span>Succeeded</span></span>
<span class="health" data-health="failed"><svg aria-hidden="true" /><span>Failed</span></span>
```

- `healthy`, `pending`, `unknown`, `suspended`: icon and word in `--fg-muted`,
  no field. A page of healthy rows is grey.
- `failed`, `degraded`: the tinted badge — `-fg` on `-bg`, `--radius-sm`,
  medium weight. The only tinted thing in a table.
- A custom `label` ("3 failed") replaces the visible word; the lamp's word stays
  for screen readers.
- In a table cell the badge's padding hangs into the cell's, so every state's
  icon lines up under the column header.
- Never reach for a `--health-*` colour directly: `loudLamp(word)` keeps a
  fact's own wording and adds the icon. Text that may wear a status colour is
  listed, with its reason, in `styles.health.test.ts`.
- The overview and doctor verdict use `.verdict__lamp`: the same rule, a size
  up, and the one place a healthy icon is green.

## Kind mark

`KindGlyph` (16px box, 14px stroke icon, `--fg-muted`, `aria-hidden`) and
`KindName` (the CRD kind, 12px, `--fg-muted`). See `kinds.md` for when the word
shows. No colour, no tile, no stripe.

## Object reference

`ObjectRef` / `WireRef` (a wire string such as `Repository/media/nas`): one
object naming another, as a **plain link** that opens the target in the drawer.

```html
<a class="ref" data-kind="repository" href="?inspect=repository/media/nas">
  <span class="kind-glyph" aria-hidden="true"><svg /></span>
  <span class="visually-hidden">Repository </span>
  <code class="ref__name">nas</code>
  <span class="health" data-health="failed">…</span>
</a>
```

Glyph, mono name in the ink (underlined on hover), the namespace as a muted
prefix only when it differs from the surrounding one, and the target's own state
when it is known — never guessed. `showKind` makes the word visible where kinds
are mixed (search results, the Relationships section). A string that is not a kopiur
kind stays plain mono text. Long names wrap.

## Button

`ActionButton`. 28px tall, 13px medium, `--radius-md`.

| Variant   | Look                                                                                             | Use                                                                   |
| --------- | ------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------- |
| default   | `--line-strong` border, surface fill, ink                                                        | almost everything, Suspend and Delete triggers included               |
| `primary` | accent fill                                                                                      | **at most one per view**: the action the view exists for (Run doctor) |
| `quiet`   | no border, muted ink                                                                             | Cancel, Close, Columns, Clear all                                     |
| `danger`  | as default on a trigger; **solid failed colour only inside a confirmation** (`.action__actions`) | the button that commits a destruction                                 |

A destructive action's trigger is not red: what it destroys is said in the
confirmation it opens, and only the committing button there is. Suspending is
not destruction.

**Refused or blocked:** never hidden, never `disabled`. `aria-disabled="true"`,
still focusable, a dashed border, and the reason beside it on screen and on
`aria-describedby` — "not permitted" (`disabledReason`, with a lock) and "answer
first" (`blockedReason`) are different. In a table cell the sentence is the
button's description and `title`, with a short word beside it.

## Stat strip

`StatStrip`: a few named values about one object — label (12px muted) over
value (14px medium), four across (two below 700px), **no box and no dividers**.
A relative time carries its absolute instant beneath (`.stats__abs`).

**The three absences** (never a blank, never a bare `0`):

| Absence      | Means                                                                                                                                     | Drawn                                                                  |
| ------------ | ----------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------- |
| `loud`       | a real problem nothing else on the view says: "never run", "never fired"                                                                  | failed ink, medium, `OctagonX` icon                                    |
| `quiet`      | a worded absence that is not known to be a problem, or one the view's pill already says ("never", "never verified", "start not recorded") | the words, muted                                                       |
| `unreported` | the CRD declares it, no controller writes it (`components/unwired.ts`)                                                                    | _not reported_, muted italic, reason on `title` and for screen readers |
| `na`         | does not apply                                                                                                                            | `—` muted (`EMPTY_CELL` is the same dash: a cell never uses a hyphen)  |

`Facts` (`.facts__row`) is the tab-body form: label left, value right, one
column below 900px. An identifier is a value, never a label.

## Time

Relative first ("58m ago", "in 39m"), tabular figures. The absolute local
instant is the `<time>`'s `title` in a table or list, and sits beneath in a stat.

## Stale notice

`StaleNotice` (`.refresh-notice`): a refresh that failed over data still on
screen — one quiet line above the data (an icon, "Could not refresh; showing
data from 16:14:59", the problem's _what_, Retry), `role="status"`, never
tinted. Every read goes through `readState` / `visibleData`: a 503 keeps the
answer under this line; a **403 or 404 removes it at once**, everywhere it was
drawn — rows, counts, a verdict, a picker's options, search results. A section
fed by several reads draws one line, not one per read.

## Message

`Message`: a server's sentence with its `` `backticked` `` spans drawn as
`<code class="message__code">`. The text is split and rendered as text nodes —
never as markup. Use it wherever the operator's own words are shown (attention
rows, findings, problem bodies, a last run's failure).

## Table (list pages)

`ColumnLedger` (`components/ColumnLedger.tsx`) with one `ColumnSpec` list per
table (`components/listColumns.ts`). No card: a header row of muted
sentence-case labels, rows divided by hairlines, hover tint. Cells pad 12px, and
the table hangs 12px outside the column so a row's text starts on the page's
left edge. Numbers are right-aligned tabular figures.

**Identity cell** (`ObjectCell`): the name — mono, 13px, medium, the row's link —
with its namespace after it in muted 12px, then (`.table__meta`) the kind's word
in a mixed table and one short note the table adds ("pinned", "managed") — all
one run of text, so each part follows the last on the same line or moves whole
to the next. In a mixed table the kind's glyph leads the cell. The name
**wraps** at `/` and `-`; it is never ellipsised, and it can be selected and
copied.

**Density.** A row is 7px + one line + 7px. Give the identity column the slack
(declare it wide, the others near their floors) so most names fit one line. A
cell says what differs between rows: no sentence repeated under every name (a
word, with the sentence in its `title` and in the drawer), no value that is the
same on every row (hide the column by default instead), and a count that is
usually `0` rides beside the fact it qualifies only when it is not.

**Absent in a cell.** `—` (`EMPTY_CELL`) is not-applicable and is always the
muted dash (`ColumnLedger` draws it); a worded absence that is not a problem
("never", "never fired", "no completed run yet") is `.absent`; a loud one is a
lamp (`loudLamp`); _not reported_ is `NotReported`. Times are `RelativeTime`
("22m ago") in every table.

### Whole-row link

A row opens its object from anywhere in it. The name is the one real link
(`a.row-link`, an `InspectLink`) — the keyboard and screen-reader path. A
pointer click on a plain part of the row is forwarded to it by `followRowLink`
(`components/rowLink.ts`); the `<tr>` opts in with `class="row--link"`. A
`ColumnLedger` does this when given `rowLinks`.

- A click inside another link, button or control keeps its own meaning; a click
  that ends a text selection does nothing; modifier and middle clicks open a
  new tab as on the name itself.
- Never give the `<tr>` a `tabindex` or a `role`.
- **Never stretch the link's `::after` over a table row.** Safari does not make
  a `<tr>` a containing block (WebKit 240961) and Firefox ESR 115 has no
  `:has()`: every row opened the last object (#583). `rowLink.test.ts` guards
  it. The overview's rows are grid blocks, not table rows, so they do stretch
  the cover, with their other links lifted above it.

### Sorting

A column sorts only where an order means something: `sort` on its `ColumnSpec`
(`text` A–Z natural, `number` largest first, `time` newest first, `state` worst
first) and a `sortValue` switch on the table. First click sorts, second
reverses, third lets go. Rows with no value sit last. The header's words become
a quiet button with `aria-sort` on the `th`; the arrow sits in the header's
leading padding. The order is the page's `?sort=` (shareable; a change drops
`offset`). Snapshots is paged by the server, so the server sorts it
(`serverSorted`). `tableSorting.test.ts` pins each table's set. While another page, order or
filter is on its way the rows stay on screen (`keepPrevious`, dimmed,
`aria-busy`) — within one namespace only — so the pager and focus stay put.

### Columns a person can change

Columns can be resized, hidden and reordered; the layout is remembered per
table under `kopiur-ui.columns` (only what someone changed).

- The identity column is `locked`; a column of buttons is locked at the right
  and not resizable.
- Layout is fixed (`.ledger--fixed`, widths in a `colgroup`). The last visible
  column takes the room left over. Columns nobody resized give up their slack
  toward their `min` as the page narrows (`fitWidths`). `min` is what the column
  holds, not just its header word. A header is cut only when someone narrows it,
  with the full word in its title. Every table's default columns fit a desktop
  card (`listColumns.test.ts`).
- **A table never scrolls sideways.** Past the floors the columns that still
  fit stay columns and the rest **fold** into a line of labelled values under
  each row (`foldColumns`, `.ledger--folded`): the name always stays, then the
  table's one `primary` column (the row's state), then a column of buttons, then
  the others left to right. On a phone that is the name and the state; the
  folded line wraps like text, a button column has no caption, and a `—` is
  left out. The name is held at up to 280px before another column is kept.
  Folded, each row is a `<tbody>` of two rows that carries the row link; the
  folded cell names only the name's header (`headers`), and a sort on a column
  that folded is said above the table with a Clear button.
- **Resize** is a focusable `role="separator"` on the header's right edge: its
  hairline shows while the header row is pointed at and takes the accent when
  held or focused. Drag, or arrow keys ±16px; Home or a double click resets.
- **The Columns menu** (`ColumnPicker`) is a quiet button, portalled into the
  end of the page's toolbar (`toolsSlot`, see Toolbar); only a table with no
  page toolbar keeps it on a row of its own (`.ledger-tools`). Checkbox to hide,
  grip or arrows to reorder, Reset. Each change is announced.

### Toolbar

`.toolbar` (`ListToolbar`): one row above a table, in this order — the **name
filter**, the page's other filters, how many rows are left, then (pushed to the
end) the page's one action and the table's Columns menu. The row stays mounted
while the table under it loads, so an open list stays open.

- **Name filter** (`NameFilter`, `nameFilter.ts`): a search field whose value
  is the page's `?q=`, matched literally and case-insensitively against name
  and namespace (and `namespace/name`). A list read whole is filtered in the
  browser as it is typed; Snapshots is paged, so its `q` goes to the server
  once typing pauses, from the first page — applied to the URL as it is when
  it fires, never as it was when typed, and dropped by Clear all or on leaving
  the page. A change replaces the history entry.
  The field has its own clear button and Escape empties it. Over a list with
  nothing in scope it is not drawn.
- **Count** (`.toolbar__count`, `role="status"`): "3 of 8" when the filters hid
  rows, nothing when they did not.
- **No match** (`NoMatches`): "No policies match", how many are in scope, and
  **Clear filters** — never an empty table.
- Other filters are `PickerField`s with their label **beside** the field
  ("Policy [any]"), applied to the URL as they change. Repositories' health
  chips (`StatusCards`) are a filter on the same row: a health with no
  repositories draws no chip, except the one the list is filtered to.
- The page's action (Restores' create) is an `ActionPanel` whose trigger sits
  before Columns and whose inline form opens as a full row under the toolbar.

## Popover

`components/Popover.tsx`: a small panel anchored to the button that opened it —
action confirmations, the Columns menu, Doctor's options, every picker. Surface,
hairline border, `--radius-md`, `--shadow-float`.

- **Not modal.** Focus moves to its first control (or `initialFocus`); Escape, a
  click elsewhere or a second click on the trigger closes it and returns focus.
  Escape is taken on the popover, so one inside a drawer closes without closing
  the drawer.
- The trigger gets `aria-expanded`, `aria-haspopup="dialog"`, `aria-controls`.
- `side="top"` opens upward (a drawer's foot does this); `strategy="fixed"` pins
  it on screen for a trigger inside a box that clips (a table cell).
- A resource's details go in the side panel; a long form opens inline.

### Picker field

A form never takes a choice as free text or a native `<select>`.
`PickerField` is a field-shaped button (value in mono, the empty meaning muted,
a chevron) opening `PickerOptions` — the list the namespace switcher shows.

- Choosing nothing is a **Clear** button in the list; there is no "any" row. A
  field without `emptyLabel` must hold a value.
- `multiple` (every filter): a pick toggles, the list stays open, the button
  shows the first choice and "+N"; the accessible name lists them all. Sent
  comma-separated, matching any.
- `search` adds a filter field; `ResourceFields` wraps the object lists
  (`NamespaceField`, `PolicyField`, `RepositoryField` — a repository is chosen
  by its qualified key, so no separate kind field). `freeform` takes typed text.
- The chosen option is the accent's soft tint — selection.
- Inside a popover or drawer foot pass `strategy="fixed"`.
- Tests pick with `pickOption` / `typeOption` from `test-utils`.

## Toast

`components/toast/`: every mutation's answer, bottom right, from one source —
the query client's `MutationCache`. No component renders an action's answer
itself.

- **Accepted** (`role="status"`): a check, "{action} requested." (or the
  action's own `done` sentence when it is complete on return), the receipt's
  note, created objects as references. Decays in 6s (10s with a note) along a
  thin line at its foot.
- **Refused** (`role="alert"`): failed border and icon, the problem's what / why
  / Fix (`ProblemBody`). No timer — it stays until closed.
- The clock pauses under the pointer, with focus inside, and while the tab is
  hidden. It never takes focus. At most five; a refusal is never evicted.
- While a drawer is open the toaster portals into it (`toastHost.ts`).

## Side panel

`components/SidePanel.tsx`: a resource's details, **docked to the right edge**,
full height — a pane of the console, not a card on it. A native modal `<dialog>`
(top layer, `::backdrop` on `--scrim`, the page inert). A hairline left border
and `--shadow-float`; full-screen below 560px.

- **Head:** the kind's glyph and word on one line, then the name in mono
  (namespace muted) with its **state beside it** — the one place the state is
  drawn — and Close.
- **Body** scrolls; **foot** holds the action buttons and never scrolls away.
- **Resizable:** a `role="separator"` strip straddling the left edge with a
  short bar, always shown, accent when pointed at or focused. Drag, or ←/→
  (24px), Home/End. Opens at 50% of the window, 360px to 85%; remembered in
  `kopiur-ui.drawer-width`.
- Slides in and out over `--dur-base` (`useExiting`); reduced motion collapses it.
- **Drawers stack, and the stack lives in the URL**: `?inspect=` holds each open
  resource as `<kind-slug>/<namespace>/<name>`, bottom first, comma-separated. A
  covered drawer sits a step further left; only the bottom one darkens the page.
- Focus moves in on open and returns to what opened it. Escape, Close, a click
  outside and Back each close the **top** drawer only.

## Tabs

`components/Tabs.tsx`: a row of names over one panel. One tab stop; ←/→ move and
select, Home/End jump. Only the selected panel is mounted. 36px, 13px medium in
`--fg-muted`; the selected tab is ink with a 2px accent underline on the bar's
hairline. The list scrolls sideways; an edge with tabs beyond it fades
(`data-overflow`), and the selected tab is scrolled into view. A count sits
beside a name as a plain muted figure.

## Disclosure

`components/Disclosure.tsx`: a section that starts closed — a quiet button with
a chevron naming what is behind it (`aria-expanded`), and the content under it
once opened. The content is **mounted only while open**, so whatever it reads is
read when asked for. An optional muted `summary` beside the label says what the
closed section holds ("2 set"). The owner may hold it open (`open`), which is
how a form keeps a field with an error in sight.

For what is rarely needed (a form's Advanced fields) or costs a read (a chart's
history) or only matters when debugging (a browse session's Job and pod).
**Never** for something the reader must see to act safely: a consequence for
data, or a question that must be answered, stays in the open.
