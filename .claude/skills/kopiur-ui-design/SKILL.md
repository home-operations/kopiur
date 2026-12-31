---
name: kopiur-ui-design
description: The canonical design system for Kopiur's web console (kopiur-ui, crates/ui/web). Use for ANY visual or UI work in crates/ui/web — new or changed routes, components, styles, charts, topology, empty/loading/error states, actions and dialogs — and whenever you need to know how an object (Repository, ClusterRepository, SnapshotPolicy, SnapshotSchedule, Snapshot, Restore, Maintenance, RepositoryReplication, SnapshotReplication) should look. Encodes the "quiet operator console" direction (neutral greys, one accent for focus/selection/the primary action, colour means status only), the light-dark() token set with verified contrast, the monochrome kind mark (glyph + word), the primitives (status, object reference, button with refusal, stat strip, table with adjustable columns, popover, toast, side panel, tabs), the composites (overview, resource drawer, finding, action/confirm/toast, page states, charts), the sidebar-only shell, and the non-negotiable rules with the tests that enforce them. Backend/CRD work belongs to kopiur-design instead.
---

# Kopiur console design system

This skill **is** the design system for `crates/ui/web`. There is no other design
doc; `PRODUCT.md` says who the console is for and what each screen answers, this
says how it looks and behaves. When the SPA and this skill disagree, the SPA is
wrong (or this skill needs an explicit update in the same change).

## The direction: a quiet operator console

A tool read many times a day by someone fluent in `kubectl`. It should disappear
into the task: calm when the fleet is healthy, and the one coloured thing on the
page is the thing that is wrong. Think Linear, Grafana, Headlamp.

- **Greys, and one accent.** Neutral greys with no tint. One blue accent
  (`#2b5fc7` light, `#82a9f5` dark) for **focus, selection and the primary
  action** — never a link, a label or an icon.
- **Colour means status and nothing else.** Failed and degraded get a tinted
  badge. Healthy, pending, unknown and suspended are an icon and a word in the
  muted ink, so problems stand out. Every state is icon + word, never colour
  alone.
- **A kind is one monochrome glyph plus its word.** No kind has a colour.
- **One surface.** No cards on the page, no cards in cards: rows divided by
  hairlines. 4–6px corners, sentence-case muted labels, shadow only under what
  floats. No side stripes, no tinted icon tiles, no capitals, no pills.
- **Dense and scannable.** A table row is one line (~32px) unless a name must
  wrap; a name is never truncated — it is copied into `kubectl`.
- **Buttons** are bordered and neutral; at most one primary per view. Suspend is
  not destructive; only the button that commits a destruction is red.
- **Type:** the system stack, no web fonts. Monospace only for things you copy.
- **Shell:** sidebar only. No top bar.

## How to use this skill

1. **Read `references/rules.md` first.** Most rules are enforced by tests in
   `crates/ui/web/src`; a redesign may not break them.
2. **Find the primitive** in `references/primitives.md` or the pattern in
   `references/composites.md` or `references/shell.md`. Build from those; do not
   style one-off markup in a route.
3. **Look up the object** in `references/kinds.md` — its glyph, where its state
   comes from, what it relates to.
4. **Use tokens only** from `references/tokens.md`. Never a raw colour, size or
   radius in a component. Changing a token means changing `tokens.md`, re-running
   the contrast check, then copying the block into `src/styles/tokens.css`.
5. **Check it visually** against `references/gallery.html` (open it in a browser:
   the approved look in both themes; its class names are scaffolding, not API)
   and in the running console (`mise run ui-dev` against a backend; see
   `crates/ui/web/README.md`). Look at 1440px and 390px, light and dark.

## Where the CSS lives

`crates/ui/web/src/styles.css` only `@import`s the partials under `src/styles/`:

| Partial                                                                                                   | Holds                                                                                                               |
| --------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------- |
| `tokens.css`                                                                                              | the `references/tokens.md` block verbatim, the theme switch                                                         |
| `base.css`, `responsive.css`                                                                              | element defaults, the focus ring; the structural breakpoints                                                        |
| `primitives/` (`kind`, `row-link`, `atoms`, `table`, `popover`, `side-panel`)                             | kind mark, status, buttons, stat strip, reference, table, popover, side panel                                       |
| `composites/` (`overview`, `drawer`, `page`, `toolbar`, `findings`, `facts`, `actions`, `action-dialogs`) | overview lists, drawer head + tabs + disclosure, page states + verdict, the list toolbar, findings, facts, toasts, confirmations, the restore form |
| `shell/` (`sidebar`, `pickers`, `user-chip`)                                                              | skip link, sidebar + nav, namespace switcher + pickers + search, user chip                                          |
| `routes/`                                                                                                 | what only one route (or family of tables) styles                                                                    |

**The import order is the cascade** — a later rule of equal specificity wins (the
focus ring and the reduced-motion block depend on it). Add a rule to the partial
for its area; never reorder the imports. The text guards (`styles.*.test.ts`)
read `styles.css` with its imports inlined in order (`src/testing/css.ts`).

## Choosing quickly

| You need to show…                        | Use                                                                               |
| ---------------------------------------- | --------------------------------------------------------------------------------- |
| a state (health, phase, a failing fact)  | `HealthBadge` / `LampBadge`: icon + word; tinted only when failed or degraded     |
| which kind an object is                  | `KindGlyph` + `KindName`; in a one-kind table, the column header alone            |
| one object pointing at another           | `ObjectRef` / `WireRef`: a plain link, glyph + mono name (+ its state when known) |
| many objects of one kind                 | `ColumnLedger` + `ObjectCell`                                                     |
| objects of mixed kinds that need someone | attention row (overview)                                                          |
| what has run lately                      | activity row, one line per run                                                    |
| filters and a table's own tools          | `ListToolbar`: name filter, filters, "3 of 8", the action, Columns — one row      |
| a table on a narrow screen               | nothing to do: `ColumnLedger` folds what does not fit; mark one column `primary`  |
| a choice in a form or a filter           | `PickerField` / `ResourceFields`, never a text box or `<select>`                  |
| rare fields, or a read made on demand    | `Disclosure`: closed by default, never hiding a consequence for data              |
| a handful of facts about one object      | stat strip (label over value) or `Facts` rows                                     |
| what an object relates to                | `Chain`: labelled rows of references                                              |
| a missing value                          | the right absence: loud _never …_, faint _not reported_, or `—`                   |
| a problem and how to fix it              | `Finding` (what / why / Fix plate)                                                |
| a server's message                       | `Message` — its `` `code` `` spans drawn as code                                  |
| an action                                | button in the action row → confirm in a popover → toast                           |
| something the user may not do            | the button, `aria-disabled`, with the reason beside it                            |
| a trend                                  | one-series line chart with a table twin                                           |
| nothing / loading / failed / forbidden   | the matching page state (skeleton, never a spinner)                               |

## Checks to run

```bash
python3 .claude/skills/kopiur-ui-design/scripts/check-contrast.py   # every token pair, both themes
mise run ui-check          # tsc + eslint + format + vitest (incl. the styles.* ratchets) + types drift
mise run ui-build          # bundle budget (entry ≤ 480 kB)
mise run file-length-check # every source file ≤ 500 lines
```

## References

- `references/rules.md` — the rules and their enforcing tests
- `references/tokens.md` — the token block (single source) and what each colour is for
- `references/kinds.md` — the nine kinds: glyph, state source, relationships
- `references/primitives.md` — status, kind mark, reference, button, stat strip, time, table, popover, picker, toast, side panel, tabs, disclosure
- `references/composites.md` — overview, resource drawer (tabs, what a panel says), finding, action/confirm/toast, long forms, page states, charts, browse
- `references/shell.md` — sidebar, namespace switcher, search, nav, user chip, responsive
- `references/gallery.html` — the approved look, light and dark
- `scripts/check-contrast.py` — WCAG check over `tokens.md`
