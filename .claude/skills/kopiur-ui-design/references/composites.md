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

Title and scope, then at most one line of context, then the **toolbar**
(filters, Columns), then the table — high on the page, no explanatory paragraph
above it. Filters and sort live in the URL; a filter value the server would
refuse is kept, named and not sent. An over-cap answer is "narrow the filter",
not an error.

## Resource drawer

A resource's details, in the side panel, over whatever page you are on.
`components/drawer/`; `views.tsx` picks the view per kind, exhaustively.

1. **Panel head** — kind, name, and the state, **once**.
2. **Drawer head** (`DrawerHead`) — one sentence explaining that state (and,
   muted under it, what the kind is); the **stat strip** of three or four
   headline facts; **relations** (`Chain`): labelled rows — "Fired by", "Writes
   into" — of plain references with each target's own state. The resource itself
   is not a step; there is no "this policy →". Then any **findings**: a failed
   last run, a gate holding it, a dangling reference.
3. **Tabs** — everything else; the panel is the scroller. A region in a tab is a
   small semibold heading over `Facts` rows or a plain table. A kind with one
   tab draws no tab list.
4. **Foot** — the actions, neutral buttons; a question opens upward in a
   popover; answers are toasts.

For the kinds on the topology board the drawer also carries a **Relationships**
tab and loud findings for "nothing copies X anywhere" and references to things
that do not exist. Opened on a ghost, it explains the ghost and what refers to it.

## Finding (what / why / fix)

`Finding`: a problem in the server's own words — a failing doctor check, a fired
gate, a snapshot's failure. A leading icon in the state's colour, an optional
title, _what_ (semibold; regular under a title), _why_ (muted), the **fix on a
neutral inset plate** led by "Fix", and a small meta line. One hairline box, its
whole border mixed toward the state's colour when failed or degraded — never one
edge. Inside a table row it has no box. `ProblemBody` (request errors, toasts)
uses the same plate; the page-level problem banner is the one tinted container.

## Action → confirm → toast

1. **Trigger** — a neutral button in the drawer's foot or a table cell.
2. **Confirm** — a popover anchored to the trigger (`ActionPanel`), never a
   modal: prose saying exactly what will be created or changed and where, any
   choices, then the committing button and a quiet Cancel. Upward from a
   drawer's foot; `strategy="fixed"` from a table cell; a long form (creating a
   restore) opens inline. One question open at a time.
3. **Choice** — for a field whose wrong value costs data (`pin`, `overwrite`): a
   fieldset of bordered radio rows, each the consequence in prose naming the
   wire field. **None starts selected**; confirm is blocked with the reason
   until one is. The chosen row takes the accent border; the destructive answer
   is outlined in the failed colour.
4. **Toast** — the answer. Actions that answer 202 say **requested**, never done.

## Page states

Compact and left-aligned, where the content would be, with no box: a 16px
leading icon, a semibold title, a muted explanation, an optional action.

| State         | Says                                                                           | Action                   |
| ------------- | ------------------------------------------------------------------------------ | ------------------------ |
| Empty         | what would appear here and how it comes to exist                               | how to make one, or none |
| Loading       | skeleton rows + visually-hidden "Loading X…" — never a spinner                 | —                        |
| Error         | "Could not load X" + the problem's what / why / fix; icon in the failed colour | Retry                    |
| Not permitted | what RBAC refused; icon in the degraded colour                                 | **none**                 |

## Charts

One series per chart. A caption row (title; the latest value and anything
excluded), the SVG, then a `<details>` with the same numbers as a table — its
spoken twin. The line is the accent at 2.2px (a single data series, not a
status), three recessive gridlines, zero-based y. The readout sits in the
caption row, never floating. A value never recorded is excluded and counted,
never plotted at zero.

## Not yet reworked

Repositories, Policies, Schedules, Restores, Maintenance, Replications, Doctor,
Gates, Browse, Topology and the non-policy drawers already use these primitives
and tokens, but still carry their old page structure (an intro paragraph, a
tools row of their own, two-line cells). When one is reworked, bring it to the
List page and Resource drawer patterns above.
