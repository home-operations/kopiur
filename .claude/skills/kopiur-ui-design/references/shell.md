# Shell

Sidebar only. **There is no top bar**: the page title opens the content.

## Sidebar

`--sidebar-width` (240px) on `--bg-inset` with a hairline right edge, sticky,
full height (`components/shell/Sidebar.tsx`). Top to bottom:

1. **Brand** — the mark in the ink and "Kopiur". No coloured tile.
2. **Namespace switcher** — one bordered button: "Namespace" (muted) and the
   scope in mono, a chevron; "all namespaces" stands alone, without the label.
   Opens the picker list: a filter field, "all namespaces", every namespace
   with its object count. The list scrolls when long, says when it is loading
   or could not be read, and takes a typed name when the list is refused. Choosing sets the shared
   `?namespace=`; capabilities (`/me`) are re-fetched per namespace.
3. **Object search** — "Find an object…" with a `/` key hint. Results are
   references with their kind's word shown: the exact name first, then names
   that start with what was typed, across every kind (`rankHits`), and a last
   line saying how many more matched.
4. **Navigation** — Overview, Topology; **Storage**: Repositories, Maintenance,
   Replications; **Data**: Snapshots, Browse, Restores; **Protection**:
   Policies, Schedules; a hairline; Doctor. Group labels are muted sentence
   case. An item is 28px: one monochrome glyph, its label, and at the right a
   quiet count. The current item is a neutral fill and the full ink
   (`aria-current="page"`). Gates is off-nav, reached from Doctor.
   - **Count.** A section that lists a kind shows how many are in scope, muted,
     tabular. Repositories counts both repository kinds, Replications both
     replication kinds. **Snapshots says the window it really covers — "12 in
     24h"** (`OverviewView.snapshotWindowHours`), not every snapshot ever taken,
     and Restores "3 recent" (that window plus every unfinished one; said in
     full in the description, the zero case included).
   - **Failed count, only when something failed**: a small failed badge (icon +
     number) before the total. No health bar, no other colour.
   - **Browse** lists no kind: it says "live" while a browse session runs on the
     snapshot it is on, and shows the failed badge when the last one failed.
   - **Spoken as a description.** The figures are `aria-hidden`; the same in
     words ("28 in the last 24h: 2 failed, 14 ok") is the link's
     `aria-describedby`, so the section keeps its name.
   - A failing Repositories section links to `?health=failed`. When `/overview`
     is refused, no counts are drawn.
5. **User chip** (bottom) — an initial in a small outlined square, the username
   over the identity source, a chevron. Opens upward: user, groups, email,
   source, scope; one collapsed muted line when the proxy's groups were dropped
   (`Me.droppedGroups`, #571); "N of 13 actions permitted" and the capability
   list (check or cross, each with visually-hidden "permitted" / "not
   permitted"); the **Theme** switch (System / Light / Dark, `aria-pressed`).
   Loading is a skeleton; a failed `/me` reads "identity unavailable". It
   closes on its button, on Escape and on a click outside.

## Content

`--bg-canvas`, 24px gutters, full width. Every page starts with the **page
title** (20px semibold) and the scope beside it in muted mono, then its content.
The tab's title is the same pair: "Snapshots · media · Kopiur".
A resource's details are never a page: they open in the side panel.

## Responsive

Below 900px the sidebar is an off-canvas drawer (the one time it has a shadow)
opened from a compact bar at the top. Closed, it is `visibility: hidden` — out
of the tab order, not merely off screen. It closes on Escape, on any
navigation (and on a link to the page it is on), on a tap outside it, and
does not reopen on Back. Type never scales with the viewport. Stat
strips go 4 → 2 columns and the overview's and Doctor's rows become blocks
below 700px; a table folds the columns that do not fit under each row and never
scrolls sideways (primitives, "Columns a person can change"); the topology
board is the one thing that scrolls sideways, and says so; the side panel fills
the screen below 560px. No page scrolls sideways.

## Skip link

The first focusable element is "Skip to content", moving focus to `#main`. It is
parked above the viewport and carries **no shadow until focused** — an elevation
there leaks into the corner of the page.
