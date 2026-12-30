# Composites

Patterns built from the primitives. Each is one surface: rows and hairlines, no
cards.

## Overview

The first screen, read top to bottom (`routes/index.tsx`):

1. **Verdict** (`VerdictLine`, `components/verdict.ts`) — the worst state
   (`.verdict__lamp`) and a short semibold headline on **one line** ("Needs
   attention", "All 8 repositories healthy"), "as of …" at its end; under it
   what the headline counts as a row of short facts, a figure and what it
   counts ("**1** policy failed"), wrapping between facts. It is spoken as one
   sentence. Never healthy while a source is loading or refused, or the scope
   is empty. Objects whose state the caller's rights hide
   (`KindTally.notVisible`) are not "unknown" and not "mostly healthy": at most
   one quiet line under the facts. Restores are counted over the last 24h plus
   the unfinished, and the sentence and the sidebar say so.
2. **Needs attention · N** — every object that needs someone, exactly once,
   whichever read noticed it (`components/attention.ts`): the doctor's account
   wins, then the stalled message, then what the list row says. Most recent
   first, then the undated, worst first. One row each: kind (glyph + word) ·
   name and namespace · state badge · how long ago; under the name the problem
   in the operator's words (muted, at a reading measure) and the fix on its
   plate. Failing doctor checks about no object follow in the same shape.
   **The verdict is never red without a row that says why**: a policy with a
   missing repository, a gated schedule and every failed snapshot or restore
   the overview counts each get a row, and failed objects no read on the page
   can name are one line per kind ("2 more failed snapshots") linking to their
   list. A healthy fleet shows one line: "Nothing needs you".
3. **Recent activity** — every run, newest first (`components/activity.ts`):
   **one line per run** — kind · name and namespace · what ran ("photos → nas ·
   2.0 KiB · took 30s", the one thing a narrow row ellipsises, full text in its
   title) · outcome · when.

Both lists share their columns (`subgrid`), so states and times line up down the
page. The whole row is the object's link; the ring is drawn on the row. Below
700px each row becomes a block: kind and when, the object, its state, the rest.
A refused read is named in place, never silently missing. The fleet's counts by
kind are in the sidebar, not here.

## List page

Title and scope, then the **toolbar** (name filter, filters, count, action,
Columns — `ListToolbar`), then the table — high on the page, **no explanatory
paragraph above it**. What a kind is belongs in its empty state; a line of
context that must stay (the gate registry's definition, Doctor's "checks run
as you") is one muted `page__section-note` **under** the content. Filters and
sort live in the URL; a filter value the server would refuse is kept, named and
not sent. An over-cap answer is "narrow the filter", not an error. Every list
route is built this way: Repositories, Policies, Schedules, Snapshots,
Restores, Maintenance, Replications, Gates (`routes/listFilter.test.tsx`).

## Doctor

`routes/doctor.tsx`, `DoctorChecks`. The verdict and the one primary button
(Run doctor), then **problems first**: "Needs attention · N" — every check
that did not pass, as rows (outcome · title · id and scope) with the finding
under the title at a reading measure — then "Passing · N", one line per check.
Rows on the page, not a table: a finding is prose, and a column of it starved
the others. Below 700px a row is a block.

A check about objects lists each one (reference, when, its message, its fix),
including objects of a kind this build does not know (`otherObjects`: named,
not linked). **A finding is said once, and never lost**: the check's own
sentence is not drawn only when every finding it counts is listed under it and
it says nothing more (`doctorRollup.ts`); then the check's _why_ follows the
objects, and its fix is drawn only for an object with none. Any doubt draws
the sentence.

## Topology board

`components/topology/`. Plates are sized to their names (`plateSize`: wider to
320px, then taller) — a name is never ellipsised — and are not draggable. An
edge's label sits beside its line, never on it, and only where no plate and no
other line touches it; a label that does not fit is left out, **but the state's
word of an edge that is not healthy is always drawn** (`edgeLabel`), giving up
the label, then clearance from other lines, before itself. The board scrolls
**sideways only** (the page scrolls down), and when it is wider than its frame
it says so: a fade and a chevron on the edge with more, a line under it,
drag-to-pan, and focus for the arrow keys (`useBoardScroll`: the pan captures
the pointer and swallows only the click that ends it). No "drawn … ago". The
visually-hidden edge list is the board's spoken twin.

## Not yet reworked

Browse and the non-policy drawers already use these primitives and tokens, but
may still carry their old structure. When one is reworked, bring it to the
patterns above.
