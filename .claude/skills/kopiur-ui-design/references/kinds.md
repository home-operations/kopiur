# The nine kinds

A kind is drawn as **one monochrome glyph and its word**, both in `--fg-muted`
(`KindGlyph`, `KindName`). No kind has a colour, a stripe or a tile. Never invent
a mark for a non-CRD thing (a PVC, a namespace, a Job, a backend): those are
plain mono identifiers.

| Kind (CRD)            | Glyph (lucide-react) | Nav section            | Drawer (any page)                           |
| --------------------- | -------------------- | ---------------------- | ------------------------------------------- |
| Repository            | `Database`           | Storage › Repositories | `?inspect=repository/$ns/$name`             |
| ClusterRepository     | `Server`             | Storage › Repositories | `?inspect=cluster-repository/$name`         |
| Maintenance           | `Wrench`             | Storage › Maintenance  | `?inspect=maintenance/$ns/$name`            |
| RepositoryReplication | `Copy`               | Storage › Replications | `?inspect=repository-replication/$ns/$name` |
| SnapshotReplication   | `ArrowLeftRight`     | Storage › Replications | `?inspect=snapshot-replication/$ns/$name`   |
| SnapshotPolicy        | `ScrollText`         | Protection › Policies  | `?inspect=snapshot-policy/$ns/$name`        |
| SnapshotSchedule      | `CalendarClock`      | Protection › Schedules | `?inspect=snapshot-schedule/$ns/$name`      |
| Snapshot              | `Camera`             | Data › Snapshots       | `?inspect=snapshot/$ns/$name`               |
| Restore               | `ArchiveRestore`     | Data › Restores        | `?inspect=restore/$ns/$name`                |

`components/kind.ts` (`KIND_META`) is the code's copy; a kind the server adds
fails to compile there until it has a glyph. The slug stays on rows and links as
`data-kind`, a hook for tests — never for CSS.

The word is the CRD kind exactly (`SnapshotPolicy`, not "Policy"): it is what an
operator types into `kubectl get`. Navigation and page titles use the short
plural ("Policies").

**Where the word shows.** A table of one kind says it once, in its column
header, and its rows carry no mark. A table of mixed kinds (repositories,
replications) and the overview's lists lead each row with glyph + word. A
reference shows the glyph, and the word only where kinds are mixed
(`ObjectRef showKind`); otherwise the word is kept for assistive technology.

## Where the state comes from

Only some kinds publish a health. On every other kind the state is built from a
**fact**, worded as the fact, never as an invented verdict.

| Kind                                       | State comes from                             | Words                                                                                   |
| ------------------------------------------ | -------------------------------------------- | --------------------------------------------------------------------------------------- |
| Repository, ClusterRepository              | `RepositorySummary.health`                   | Healthy · Degraded · Failed · Pending · Suspended · Unknown                             |
| Snapshot                                   | `SnapshotRow.phase`                          | Pending · Running · Succeeded · Failed · Deleting · Discovered · Unchanged · _raw word_ |
| Restore                                    | `RestoreRow.phase`                           | Pending · Resolving · Restoring · Completed · Failed · _raw word_                       |
| RepositoryReplication, SnapshotReplication | `phase`                                      | Pending · Replicating · Succeeded · Failed · Suspended · _raw word_                     |
| SnapshotPolicy                             | `suspended`, gates, `lastSuccessfulSnapshot` | Suspended · the worst gate's reason (failed) · **Never succeeded** (degraded) · Active  |
| SnapshotSchedule                           | `suspended`, `consecutiveFailures`           | Active · Suspended · "N failed runs" (failed)                                           |
| Maintenance                                | `quick/full.consecutiveFailures`             | OK · "N failed runs" (failed)                                                           |

| Drawn as                  | States                                                                                                                                                      |
| ------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- |
| quiet (muted icon + word) | Succeeded, Completed, Unchanged, Active, OK, Healthy; every in-flight phase; Suspended; Unknown, Discovered, **any `{unknown: {raw}}` — show the raw word** |
| tinted degraded           | Degraded, Never succeeded, a warning gate                                                                                                                   |
| tinted failed             | Failed, "N failed runs", an error gate, Stuck                                                                                                               |

Icons: healthy `CircleCheck` · failed `OctagonX` · degraded `TriangleAlert` ·
pending `Clock` (in flight `CirclePlay`) · suspended `CirclePause` · unknown
`CircleHelp`.

"never run" and "never verified" are **loud absences** in a stat or a cell, not
states. SnapshotPolicy, SnapshotSchedule and Maintenance also carry the
operator's verdict on their last completed run (`lastRunSucceeded`,
`components/runOutcome.ts`): `true` → quiet "Succeeded"; `false` → failed badge
plus `lastRunFailure` in the operator's words, and a finding in the drawer;
absent → muted _no completed run yet_, never a badge.

`ClusterRepository.allowedNamespaceCount` is a count only when the repository
lists namespaces; otherwise say **"admits all namespaces"** — never render the
`-1` sentinel.

## Relationships

Shown in the drawer as labelled rows (`composites.md` → Resource drawer).

| Kind                          | Fed by                                                  | Feeds                                               |
| ----------------------------- | ------------------------------------------------------- | --------------------------------------------------- |
| Repository, ClusterRepository | schedules and policies writing here                     | replications out, maintenance                       |
| SnapshotPolicy                | schedules that fire it (`PolicyDetail.schedules`)       | repositories (`PolicyRow.repositories`)             |
| SnapshotSchedule              | —                                                       | its policy, or "policies matching `policySelector`" |
| Snapshot                      | its policy and repository; the copy it came from        | copies, restores that read it                       |
| Restore                       | the snapshot (or policy/identity source) and repository | the target PVC (plain mono)                         |
| Maintenance                   | —                                                       | its repository                                      |
| RepositoryReplication         | source repository                                       | destination backend (plain mono)                    |
| SnapshotReplication           | source repository                                       | destination repository                              |
