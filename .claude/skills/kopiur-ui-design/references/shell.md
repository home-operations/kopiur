# Shell

Sidebar only. **There is no top bar**: the page title opens the content.

## Sidebar

`--sidebar-width` (240px) on `--bg-inset` with a hairline right edge, sticky,
full height (`components/shell/Sidebar.tsx`). Top to bottom:

1. **Brand** — the mark in the ink and "Kopiur". No coloured tile.
2. **Namespace switcher** — one bordered button: "Namespace" (muted) and the
   scope in mono, a chevron. Opens the picker list: a filter field, "all
   namespaces", every namespace with its object count. Choosing sets the shared
   `?namespace=`; capabilities (`/me`) are re-fetched per namespace.
3. **Object search** — "Find an object…" with a `/` key hint. Results are
   references with their kind's word shown.
4. **Navigation** — Overview, Topology; **Storage**: Repositories, Maintenance,
   Replications; **Data**: Snapshots, Browse, Restores; **Protection**:
   Policies, Schedules; a hairline; Doctor. Group labels are muted sentence
   case. An item is 28px: one monochrome glyph, its label, and at the right a
   quiet count. The current item is a neutral fill and the full ink
   (`aria-current="page"`). Gates is off-nav, reached from Doctor.
   - **Count.** A section that lists a kind shows how many are in scope, muted,
     tabular. Repositories counts both repository kinds, Replications both
     replication kinds. **Snapshots says the window it really covers — "12 in
     24h"** (`OverviewView.snapshotWindowHours`), not every snapshot ever taken.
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
   Loading is a skeleton; a failed `/me` reads "identity unavailable".

## Content

`--bg-canvas`, 24px gutters, full width. Every page starts with the **page
title** (20px semibold) and the scope beside it in muted mono, then its content.
A resource's details are never a page: they open in the side panel.

## Responsive

Below 900px the sidebar is an off-canvas drawer (the one time it has a shadow)
opened from a compact bar at the top. Type never scales with the viewport. Stat
strips go 4 → 2 columns and the overview's rows become blocks below 700px; wide
tables scroll inside themselves; the side panel fills the screen below 560px.
No page scrolls sideways.

## Skip link

The first focusable element is "Skip to content", moving focus to `#main`. It is
parked above the viewport and carries **no shadow until focused** — an elevation
there leaks into the corner of the page.
