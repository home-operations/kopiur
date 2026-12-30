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

## Resource drawer

A resource's details, in the side panel, over whatever page you are on.
`components/drawer/`; `views.tsx` picks the view per kind, exhaustively.

1. **Panel head** — kind, name, and the state, **once**.
2. **Drawer head** (`DrawerHead`) — one sentence explaining that state; the
   **stat strip** of three or four headline facts; **relations** (`Chain`):
   labelled rows — "Fired by", "Writes into" — of plain references with each
   target's own state. The resource itself is not a step; there is no "this
   policy →". Then any **findings**: a failed last run, a gate holding it, a
   dangling reference. It never defines the kind ("a SnapshotPolicy is…"): the
   reader runs these objects every day.
3. **Tabs** — everything else; the panel is the scroller. **At most four**, the
   same names across kinds, in this order where they apply:

   | Tab         | Holds                                                                                                                                                                                                           |
   | ----------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
   | Overview    | what it is set up to do — a policy's sources, repositories and verification; a repository's storage, access, catalog and probe; a snapshot's run, where it lives and its sources; a restore's source and target |
   | Snapshots   | policy only: its recent snapshots (with the link to all of _that policy's_), its last run, its manual trigger                                                                                                   |
   | Retention   | a policy's rules; a snapshot's verdict and plan                                                                                                                                                                 |
   | Maintenance | repository only                                                                                                                                                                                                 |
   | Log         | snapshot and restore: the mover's log tail                                                                                                                                                                      |
   | Details     | always last (`detailsTab`): what the kind adds — browse sessions, relationships, lineage — then conditions                                                                                                      |

   A region in a tab is a small semibold heading over `Facts` rows or a plain
   table. A kind with one tab draws no tab list. Three rules:
   - **The tab list never changes under the reader.** A section that depends on
     a late or refused read (the topology graph's relationships) appears
     _inside_ Details; it is never a tab of its own.
   - **A failed snapshot or restore opens on Log** (`DrawerView.initialTab`).
     The opening tab is settled once, when the resource first shows; after that
     the reader's choice stands, whatever the state does.
   - **A tab does not repeat the head.** A fact in the stat strip or the
     relations is not a row again below it.

4. **Foot** — the actions, neutral buttons; a question opens upward in a
   popover; answers are toasts.

Something read only on demand — a snapshot's size history, which is a list
call — sits in a closed `Disclosure` and is fetched when opened. Something to
notice that is not a fault — browse sessions holding a repository's credentials
— is one quiet line in the head (`.drawer__note`), not a count on a tab. A
condition's type and reason are identifiers and are never broken mid-word; the
table scrolls instead.

Loud findings for "nothing copies X anywhere" and references to things that do
not exist ride in the head for the kinds on the topology board. Opened on a
ghost, the drawer explains the ghost and what refers to it.

### What a panel says

Short, and only what the reader cannot see for themselves. No definitions of a
kind or a feature, no notes about how the console or a CRD field works
(`bytesNew`, a kopia flag), no pointer to something that is not on screen. An
absence is said once per view: when the strip says "never verified", the tab
does not list it again per row. **Every sentence that states a consequence for
data stays** — what a pin does, what a deletion policy destroys, that a gate
holds until someone acts.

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
   choices, then the committing button and a quiet Cancel, with the reason the
   confirm is held on a line under the two. Upward from a drawer's foot;
   `strategy="fixed"` from a table cell; a long form opens inline on a page. One
   question open at a time. **At most one primary button per view**: the
   committing button is primary, or red when — and only when — it destroys
   something (deleting a snapshot, a restore that overwrites).
3. **Choice** — for a field whose wrong value costs data (`pin`, `overwrite`): a
   fieldset of bordered radio rows, each the consequence in plain words. **None
   starts selected**; confirm is blocked with the reason until one is. The
   chosen row takes the accent border; the destructive answer is outlined in
   the failed colour. A choice that costs nothing (which kind of source, an
   existing or a new claim) is a `PickerField`, not radio rows.
4. **Toast** — the answer. An action that answers 202 says **requested**, never
   done. One that is complete when the request returns (suspend, resume: a 200
   patch) says so — "Schedule media/nightly suspended" — through the mutation's
   `done` sentence; "requested" there would send the reader looking for
   something still to happen.

### A long form (creating a restore)

`components/actions/RestoreDialog.tsx`, the pattern for any form with more than
a handful of questions:

- **It ends on one sentence saying exactly what confirming does**, kept with
  the committing row (`ActionPanel.summary`, `RestoreSummary`): the source as
  `namespace/name`, the destination as `namespace/claim`, and the costly answer.
  Always there; a part not yet known is "not chosen yet", never omitted. When
  source and destination namespaces differ it says so in its own sentence. The
  sentence and the request body are built from **one draft** (`restoreDraft.ts`)
  so they cannot diverge, and every option that changes what is read or written
  is in it.
- **The costly answer is for one destination.** When the destination changes in
  any way — namespace, kind of target, claim name — the answer is forgotten and
  asked again (`applyEdit`).
- **Essentials first**, in the order they are decided: what, where, and the
  costly choice. Everything rare goes in one closed **Advanced** `Disclosure`
  that says how many of its answers are set ("2 set") — a hidden answer still
  shapes the action — and is **held open while a field inside it has an error**.
- **Pick, do not type.** An object the console can list (a snapshot, a policy,
  a repository, a namespace) is a searchable `PickerField` with `freeform`, so a
  name can still be typed when the list is refused or does not hold it. What the
  console cannot list (a `PersistentVolumeClaim`) is a text field — and the form
  then promises nothing about it (a "new" claim may already exist).
- **A reference is shown in full** (`namespace/name`), and **typed text + Enter
  takes only an exact name** (`resolveTyped`, `restorePick.ts`): never the only
  partial match, and a name listed in several namespaces is refused with the
  candidates. A filter may stay forgiving; a source or a destination may not.
- **The destination is always on the form.** A page that fixed the namespace
  names it. Otherwise it is asked for: until the reader chooses it, it is
  inherited from the picked source and follows every pick; chosen, it stays.
- **Answers belong to what the form is about.** The form is keyed by its
  namespace and the object it was opened on, and a drawer's foot and tabs are
  keyed by the resource (`ResourceDrawer`): a question opened on A is never left
  open, answers and all, over B.
- **Permission is reviewed for the destination.** The trigger is refused only
  where the page fixed the namespace; otherwise the form opens and the confirm
  is held, with the reason, for the namespace chosen.
- From a drawer's foot the form floats and scrolls inside itself; its committing
  row, summary included, stays pinned at the bottom.
- An accepted form forgets every answer; a refused one keeps them
  (`useSubmission.ts`). The costly answer is never carried into the next one.

## Page states

Compact and left-aligned, where the content would be, with no box: a 16px
leading icon, a semibold title, a muted explanation, an optional action.

| State         | Says                                                                           | Action                   |
| ------------- | ------------------------------------------------------------------------------ | ------------------------ |
| Empty         | what the kind is, what would appear here and how it comes to exist             | how to make one, or none |
| No match      | "No _things_ match", how many are in scope                                     | Clear filters            |
| Loading       | skeleton rows + visually-hidden "Loading X…" — never a spinner                 | —                        |
| Error         | "Could not load X" + the problem's what / why / fix; icon in the failed colour | Retry                    |
| Not permitted | what RBAC refused; icon in the degraded colour                                 | **none**                 |

## Charts

One series per chart. A caption row (title; the latest value and anything
excluded), the SVG, then a `<details>` with the same numbers as a table — its
spoken twin. The line is the accent at 2.2px (a single data series, not a
status), three recessive gridlines, zero-based y. The readout sits in the
caption row, never floating. A value never recorded is excluded and counted,
never plotted at zero. A chart about one object (a drawer's snapshot) calls a
point "this snapshot" only when it is that snapshot's; when the object has no
point on the line, it says so in words. The text around a chart says what was
read, never which point is shown.

## Browse

`routes/browse.tsx`, `components/browse/`. No introduction and no card: the
snapshot's head (picker, Details, its four facts in a row), then the session,
then the files, set off by a hairline. **A running session is one line**
(`SessionBar`): that it runs with the repository's credentials mounted, when it
expires, a neutral Stop, and a `Disclosure` for its Job and pod. With no session
the page states the cost on the one tinted plate, above the one primary button
that starts it.

## Not yet reworked

Every page and drawer has been brought to these patterns. The four list-only
drawers (schedule, maintenance, the two replications) have one Details tab and
need nothing more.
