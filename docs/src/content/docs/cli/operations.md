---
title: "Operations: status, doctor, maintenance, suspend"
sidebar:
  label: Operations (status, doctor, maintenance)
---

The day-2 commands: a one-screen health overview, an installation diagnostic, out-of-band maintenance, and the pause switch you can also set in Git. All [global flags](/cli/#global-flags) apply.

## `status`

A one-screen health overview. It shows repositories, with the `Ready` condition message inlined for anything that is not Ready; policies, with the last successful snapshot, the last verification, how the latest run went, and the state of a [manual trigger](#how-the-last-run-went); schedules, with the last and next fire, the consecutive-failure count and how the latest firing went; `Maintenance` objects, with each track's latest outcome; counts of work in flight; and anything reporting `Stalled=True`.

```console
$ kubectl kopiur status -n media
REPOSITORIES
KIND        NAME  NAMESPACE  PHASE  BACKEND  MODE       SUSPENDED  MAINTENANCE  CLUSTER  FOREIGN  DISCOVERED
Repository  nas   media      Ready  S3       ReadWrite  false      configured   -        -        0

POLICIES
NAME     NAMESPACE  REPOSITORY            SUSPENDED  LAST-SNAPSHOT  LAST-VERIFIED  LAST-RUN  TRIGGER
nightly  media      Repository/media/nas  false      9h ago         -              ok        -
…
IN FLIGHT: 0 snapshot(s), 0 restore(s)
```

`IN FLIGHT` counts every Snapshot and Restore that hasn't reached a final phase. That includes a Snapshot stuck in `Deleting`, such as one held by the deletion breaker or a wedged finalizer, and a phase this plugin version doesn't recognise. The console overview counts the same objects.

The `REPOSITORY` column, and the source and destination of a snapshot replication, name a namespaced repository as `Repository/<namespace>/<name>` and a cluster-scoped one as `ClusterRepository/<name>`. This is the same form the console and `doctor` use, so two repositories called `nas` in different namespaces stay distinguishable under `-A`.

`DISCOVERED` is the repository's `status.catalog.discoveredBackupCount`: how many `Snapshot` objects the last catalog scan materialized from snapshots already in the repository. It shows `-` when the repository has never been scanned. When the last scan's `status.catalog.coverage` isn't `Complete`, the coverage follows the count, for example `7836 (partial)`; see [The catalog → keeping the row count bounded](/repositories/#keeping-the-row-count-bounded--the-window-coverage-and-retain).

That column is plain inventory rather than a warning. A repository shared by several apps, or one re-seeded from a replica, legitimately carries a non-zero count. `CLUSTER` and `FOREIGN` are the multi-cluster pair: this cluster's identity suffix, and how many snapshots the last scan attributed to another cluster.

### How the last run went

`LAST-RUN` reads the `LastRunSucceeded` condition the operator writes on every `SnapshotSchedule`, `SnapshotPolicy` and `Maintenance`: `ok` when the latest completed run succeeded (a run that found no changes counts), `FAILED` when it did not, and `-` before any run has completed. A `FAILED` row is followed by a `!` line quoting the condition message, which names the failed Snapshots. The verdict is recorded in status, so it survives the failed Snapshot being pruned and a controller restart. It is reported whatever `spec.readiness.mode` says; that field decides only whether the failure also makes the object un-`Ready`.

`FAILURES` on a schedule is `status.consecutiveFailures`: back-to-back failed firings since the last successful one.

`TRIGGER` on a policy is the phase of the run its `spec.trigger.manual` token requested: `Pending`, `Running`, `Succeeded` or `Failed`. It reads `Failed (old token)` once the spec no longer carries that token, because the record is then history: removing the token gates nothing, and a new token starts a new run.

The `MAINTENANCE` section shows each track's latest outcome, for example `Failed (2 in a row)`, and appears only when the cluster has `Maintenance` objects.

`--repository NAME`, optionally with `--repository-kind`, narrows everything to one repository and to the policies, schedules, maintenance and work attached to it. `-o yaml` and `-o json` emit the full typed report for dashboards and scripts.

## `doctor`

Diagnoses an installation and exits 1 if anything failed. There are eleven checks: the 9 CRDs are installed and serve `v1alpha1`; the controller Deployment is ready, and the webhook Deployment too when it is installed; a **live dry-run admission probe** succeeds, using an intentionally invalid SnapshotPolicy that must be denied, and changing nothing in the cluster; every repository is `Ready` and unblocked; every repository's credential Secrets resolve; every `SnapshotReplication` is healthy; no work is **blocked or stuck**; no Snapshot or Restore failed within `--failure-lookback`, which defaults to `24h`; the [latest runs succeeded](#latest-runs-succeeded); and recent Warning events are summarized.

**Doctor reads every namespace unless you pass `-n`.** Unlike the listing commands, it does not narrow itself to your kubeconfig context's namespace: it diagnoses the installation, exactly like the web console's Doctor page, so the two always report the same thing for the same cluster. `-n media` narrows the namespaced checks to `media`, the same as the console's namespace switcher. The summary line names the scope the run read. Earlier releases took the context namespace, so a context pointed at `kopiur-system` printed `ok` for failures the console showed in every other namespace.

**Failures older than the window** are retained history, not a current problem: they warn and never change the exit code. The warning says how many there are, per namespace, and why they are still there. Each `SnapshotSchedule` keeps its newest [`failedJobsHistoryLimit`](/repository-health/#bounding-failed-snapshots) failed Snapshots, default `10`, per repository, and failed manual Snapshots keep the newest `10` per `SnapshotPolicy`. Older ones are deleted only as newer failures arrive, so a burst of failures stays until you delete the ones you have diagnosed or lower the limit. A failed run that still owns a kopia snapshot is counted separately: deleting it under the default `deletionPolicy: Delete` would delete that backup too, so the warning says to [set `Retain` first](/repository-health/#bounding-failed-snapshots). The recent-warnings check lists the five most recent warnings and counts the rest. `-o json` lists every object.

```console
$ kubectl kopiur doctor -n media
  ok    CRDs installed
  ok    controller running
  ok    webhook running
  ok    webhook admission (live dry-run probe)
  ok    repositories ready
  FAIL  credential secrets present: 1 missing credential Secret(s): Repository/media/nas: secret media/kopia-creds not found
        why: every run against that repository fails without it
        fix: create the Secret in the named namespace (or enable credentialProjection)
  ok    snapshot replications healthy
  ok    no blocked or stuck work
  ok    no recent failed snapshots/restores
  ok    latest runs succeeded
  ok    recent warning events

11 check(s): 1 failed, 0 warning(s), 0 not permitted (scope: namespace media)
```

### Checks that find many objects

A `warn` or `FAIL` line gives a count and names the first few objects. When there are more than five, an `objects:` line says how many. List every object, each with what is wrong with it and its own fix when there is one, by adding `-o wide`:

```console
$ kubectl kopiur doctor -o wide
```

`-o json` and `-o yaml` carry the same list in each check's `objects`. An object of a kind this plugin does not know, from a newer operator, is in `otherObjects` instead, and `-o wide` lists it with the rest.

### A check you are not permitted to run

Doctor runs as you, so it can only check what your Role-Based Access Control (RBAC) lets you read. A check you may not run is reported as `skip`, with the request that was refused and the grant that enables it. Doctor never crashes on a restricted kubeconfig.

```console
  skip  webhook admission (live dry-run probe): you may not create snapshotpolicies in namespace kopiur-system
        fix: grant `create` on `snapshotpolicies` in namespace kopiur-system to run this check
```

`skip` says nothing about the cluster: the check did not run. A `warn` or `FAIL` that also could not read something keeps its verdict and adds a `not checked:` line with the same words.

**Credential Secrets you may not read.** `credential secrets present` reads each repository's Secrets. If you may not read one, doctor looks at what the controller recorded instead. When the repository is `Ready` for its current spec and the controller recorded the password Secret it connected with (`status.resolvedCredentialVersion`), the check passes and says so:

```console
  ok    credential secrets present: Secret media/kopia-creds is not readable by you; the controller connected with it (Repository/media/nas Ready since 2026-06-11T11:00:00+00:00)
```

This covers a Secret only when it is the one the controller's connect loaded. That is the password Secret, and a backend-auth Secret in the namespace the connect ran in: the repository's own namespace for a `Repository`, the password Secret's namespace for a `ClusterRepository`. A `ClusterRepository` backend-auth Secret referenced in a different namespace is not covered.

When a Secret is not covered, or the repository is not `Ready`, the check is `skip` and a `note:` line names the Secret that was not checked. Run doctor as a user who may read the Secrets to check them directly.

`skip` and `warn` do **not** change the exit code: `doctor` exits `1` only when a check _failed_, and `0` otherwise — including a run that could not fully verify itself. In CI, read the `warning(s)` and `not permitted` counts in the summary line when "could not check" needs to be distinguished from "all clear".

### `-o json` and `-o yaml`

Each check carries an `outcome` and, when they apply, `denied` and `note`:

| Field     | What it holds                                                                                                                                                                        |
| --------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `outcome` | One of `pass`, `{ warn: "<sentence>" }`, `{ notPermitted: [<denial>, …] }` or `{ fail: { what, why, fix } }`.                                                                        |
| `denied`  | Every request the API server refused you while the check ran: `{ verb, resource, namespace }`, with `namespace` absent for a cluster-wide request. Absent when nothing was refused.  |
| `note`    | One sentence beside a `pass`, today only the credential-Secret case above. A `pass` with `denied` and a `note` was answered from the controller's record, not by reading the Secret. |
| `objects` | Every object the check found something wrong with, one entry each, however many the sentence in `outcome` names.                                                                     |

A `notPermitted` outcome repeats its denials in `denied`, so a script can read `denied` alone.

### Blocked is not the same as old

`no blocked or stuck work` reads **conditions**, not just phases.

Some states never fix themselves. The operator parks the object and waits for a change only you can make: a namespace opt-in annotation for a privileged mover, a missing credential `Secret` or `ServiceAccount`, an acknowledgement for the [mass-deletion breaker](/repositories/#deletionprotection--the-mass-deletion-circuit-breaker), or a `SnapshotSchedule` whose previous run sits at a phase this plugin cannot read. The object's phase stays an unremarkable `Pending`, so an age threshold would hide it.

Those are reported **immediately, whatever the object's age**, and the FAIL line quotes the operator's own condition message, which already contains the exact command to run:

```console
$ kubectl kopiur doctor -n media
  FAIL  no blocked or stuck work: 1 blocked or stuck: snapshot media/nightly-1759: blocked on MoverPermitted=False (PrivilegedMoverNotPermitted): the mover for SnapshotPolicy media/nightly needs elevated privileges; run: kubectl annotate namespace media kopiur.home-operations.com/privileged-movers=true
        why: this block never self-heals; the object waits until someone acts
        fix: run the command in the condition message above (the operator's own diagnosis); the object then continues on its own
```

A newer operator can park an object with a condition reason this plugin doesn't know yet. Doctor still reports it, naming the raw reason and telling you to upgrade the plugin, and it uses the severity of the gate whose condition and status match. So an unknown reason on a blocking gate such as `MoverPermitted=False` fails, the same as the console shows it, and an unknown reason on a warning-level gate only warns.

`--stuck-threshold`, default `1h`, governs only the **age**-based verdict, meaning an in-flight Snapshot or Restore that is not blocked but is slow. A Snapshot being deleted is measured from its `deletionTimestamp` rather than its creation, so a routine retention prune of month-old snapshots is never reported as stuck. Only a finalizer that is genuinely wedged is.

Some work is waiting on purpose, or has only just started waiting, so its age alone says nothing:

- **A populator Restore that no PVC has claimed yet** (`AwaitingClaim=True`) is not reported for its age. You can keep one in Git for months. The exception is an unclaimed Restore held by a repository that is not `Ready`: the operator does not look for claims during that wait, so an app could be waiting without it showing. Doctor treats it like any other Restore in an outage.
- **A claimed populator Restore** is measured from when a PVC first claimed it.
- **A Snapshot or Restore held by a suspended repository** (reason `RepositorySuspended`) is not reported for its age while it has not started and the repository is still suspended. It continues when you unsuspend the repository. From then on it is measured from its creation again, so an old one can be reported for a short time until it finishes.
- **A Restore waiting for a repository that is not `Ready`** is measured from the start of the current wait: when the repository last stopped being `Ready`, or when a PVC claimed the Restore if that came later. If the repository keeps recovering and failing again, each new failure restarts the clock; doctor reports the repository itself while it is down.

Doctor reads the repository to confirm the last two. If you may not read it, or doctor cannot work out which one it is, the work is measured by what its own status says and may be reported early. With `-n`, the `SnapshotPolicy` or `Snapshot` that names the repository can be in another namespace. Doctor then reads that one object, up to 50 of them in a run, so you need `get` on it there too.

A block that needs you, such as `MoverPermitted=False`, is still reported on all of these.

:::tip[Failed work is a separate check]

`no recent failed snapshots/restores` fails on a `Failed` Snapshot or Restore whose failure is inside `--failure-lookback`, default `24h`, and only **warns** for older ones. `failedJobsHistoryLimit` keeps failed objects around by design, so without that window one bad night last month would leave doctor permanently red.

A failure that a _deliberate configuration_ explains is listed but never counted red, whatever its age. A repository you flipped to `mode: ReadOnly` refuses backups by design, so a schedule still firing against it warns rather than failing for the whole migration.

:::

### Latest runs succeeded

`latest runs succeeded` fails when a `SnapshotSchedule`, `SnapshotPolicy` or `Maintenance` carries `LastRunSucceeded=False`: its newest completed run did not succeed. Unlike `no recent failed snapshots/restores`, it has no age window. The condition clears itself on the next successful run, so a red check here is always a current problem, never history.

It also reports a policy whose `spec.trigger.manual` token's run `Failed`. Under `spec.readiness.mode: RunOutcome` that run holds the policy `Stalled` until you set a new token, so it fails the check. Under the default `Reconciled` it gates nothing and only warns. A token you have since removed or replaced is history and is not reported. The finding names the token's failed `Snapshot`s, from `status.trigger.children`. Under `RunOutcome`, when those are the only failing cells, the policy's own `LastRunSucceeded=False` is the same failure, so it is not reported a second time. Under `Reconciled` both are reported: the failed run still fails the check, and the trigger adds its warning.

One failed scheduled run is reported twice, once on the `SnapshotSchedule` and once on its `SnapshotPolicy`. That is deliberate: the schedule judges each firing and the policy each (repository × source) cell, and they heal on different runs (an ad-hoc success heals the policy's cell but not the schedule), so each object's finding tells you what clears it.

```console
  FAIL  latest runs failed: snapshotpolicy media/nightly: manual trigger `deploy-v2` failed: Snapshot nightly-trigger-5f2a9c1e failed
        why: the newest backup or maintenance run did not succeed, so the data it protects is going stale; under readiness.mode: RunOutcome the object is also not Ready, holding any GitOps health check that waits on it
        fix: `kubectl describe` each named object for the failed Snapshot or Job, fix the cause, and let the next run (or a new spec.trigger.manual token) succeed
```

Every check reports what it could actually see. If one kind cannot be listed, say with a kubeconfig that lacks `list snapshotschedules`, only that kind degrades: the objects that did list are still examined, and the unreadable kind is named next to the verdict of each check that reads it, and no other. `latest runs succeeded` reads schedules, policies and maintenances, so a kubeconfig that may not list `Snapshot`s does not degrade it, and running that check alone does not list `Snapshot`s or `Restore`s at all. A green report never stands in for a cluster the plugin could not read.

If the plugin is older than the operator it says so instead of reporting green. A phase it cannot read, a gate reason it does not know, or a response it cannot decode all render as a check telling you to upgrade `kubectl-kopiur`.

## `maintenance run`

Trigger an out-of-band maintenance run, either by `Maintenance` name or by the repository it covers, since the operator manages one per repository by default.

The plugin stamps the `run-requested` and `run-mode` annotations, which you can also set with plain `kubectl annotate`; see [Maintenance](/maintenance/). The operator then runs it through the same lease and single-flight path as the cron slots, and answers in `status.manualRun`.

```console
$ kubectl kopiur maintenance run --repository nas --full -n media --wait
maintenance.kopiur.home-operations.com/nas full run requested (2026-06-11T12:00:00Z)
maintenance nas full run completed at 2026-06-11T12:01:42Z
```

`--full` selects the full pass, which compacts and reclaims. The default is the quick pass. `--wait` exits 0 on `Succeeded` and 1 on `Failed`.

A repository behind a [kopia server](/backends/kopia-server/#maintenance) has no `Maintenance`: the server maintains it. `maintenance run` is refused there and says so, and `status` shows `ManagedByServer` in the `MAINTENANCE` column.

`--repository` finds the `Maintenance` the same way the operator does, so it searches every namespace. A `Maintenance` in another namespace counts when its `spec.repository.namespace` names the repository's namespace. If your RBAC doesn't allow listing Maintenances cluster-wide, the plugin searches only `-n`, and a not-found error then warns that a `Maintenance` in another namespace may cover the repository.

## `replication run`

Trigger an out-of-band replication run, for either replication kind.

The plugin stamps the `run-requested` annotation, which you can also set with plain `kubectl annotate`; see [Repository replication](/replication/#run-it-now) and [Snapshot replication](/snapshot-replication/#run-it-now). The operator runs it through the same gates and single-flight path as the cron slots, and answers in `status.manualRun`.

```console
$ kubectl kopiur replication run nas-primary-offsite -n billing --wait
repositoryreplication.kopiur.home-operations.com/nas-primary-offsite run requested (2026-06-11T12:00:00Z)
RepositoryReplication nas-primary-offsite run completed at 2026-06-11T12:04:18Z
```

The plugin detects the kind from the name. Pass `--kind repository` or `--kind snapshot` when a namespace holds a `RepositoryReplication` **and** a `SnapshotReplication` with the same name, because the plugin refuses to guess. `--wait` exits 0 on `Succeeded` and 1 on `Failed`.

:::note[A successful run re-anchors the schedule]

The next cron slot is computed from `status.lastReplicated`, and a successful requested run stamps that field just like a scheduled one does. Running at 14:00 on an `0 5 * * *` mirror therefore moves the next automatic run to 05:00 tomorrow.

:::

:::caution[A suspended replication holds the request]

The run is recorded as `status.manualRun.phase: Pending` and starts on `kubectl kopiur resume`. That means `--wait` on a suspended object waits out its timeout instead of failing fast. Resume it first.

:::

## `suspend` / `resume`

Pause and unpause reconciliation from the command line.

Suspending a **SnapshotSchedule** stops it firing. Suspending a **SnapshotPolicy** makes schedules skip it. Suspending a **Repository** or **ClusterRepository** pauses all work against that repository. Suspending a **RepositoryReplication** pauses replication runs.

This is the same `suspend` field you can set in GitOps; the plugin just flips it for you. It is idempotent, so re-suspending prints `unchanged`.

```console
$ kubectl kopiur suspend schedule nightly -n media
snapshotschedule.kopiur.home-operations.com/nightly suspended

$ kubectl kopiur resume schedule nightly -n media
snapshotschedule.kopiur.home-operations.com/nightly resumed
```

The kind is one of `policy`, `schedule`, `repository`, `cluster-repository` (with the alias `clusterrepo`), or `replication`.

:::tip[GitOps users: this is a spec edit]
`suspend` patches `spec`, with field manager `kubectl-kopiur`, so a GitOps controller that owns the object will revert it on the next sync. For a durable pause, set `suspend: true` in Git instead. The plugin is for the interactive "stop the bleeding now" moment.

:::

## Try it end-to-end

Walk the day-2 commands against a live install: a health overview, the diagnostic, the pause switch, and an out-of-band maintenance run.

:::note[Prerequisite: the playground]

This arc runs against the shared CLI playground: the `media` namespace, repository `nas`, and the `nightly` policy and schedule. Apply it and install the plugin first, as described in [the playground setup](/cli/#try-it-end-to-end).

:::

**1. One-screen health** with `status`:

```console
$ kubectl kopiur status -n media
REPOSITORIES
KIND        NAME  NAMESPACE  PHASE  BACKEND  MODE       SUSPENDED  MAINTENANCE  CLUSTER  FOREIGN  DISCOVERED
Repository  nas   media      Ready  S3       ReadWrite  false      configured   -        -        0

POLICIES
NAME     NAMESPACE  REPOSITORY            SUSPENDED  LAST-SNAPSHOT  LAST-VERIFIED  LAST-RUN  TRIGGER
nightly  media      Repository/media/nas  false      -              -              -         -

SCHEDULES
NAME     NAMESPACE  POLICY   CRON       SUSPENDED  LAST-FIRE  NEXT-FIRE             FAILURES  LAST-RUN
nightly  media      nightly  H 2 * * *  false      -          2026-06-12T02:17:00Z  -         -

MAINTENANCE
NAME  NAMESPACE  REPOSITORY            QUICK  FULL  LAST-RUN
nas   media      Repository/media/nas  -      -     -

IN FLIGHT: 0 snapshot(s), 0 restore(s)
```

**2. Diagnose** with `doctor`. It exits 0 when everything is healthy:

```console
$ kubectl kopiur doctor -n media
  ok    CRDs installed
  ok    controller running
  ok    webhook running
  ok    webhook admission (live dry-run probe)
  ok    repositories ready
  ok    credential secrets present
  ok    snapshot replications healthy
  ok    no blocked or stuck work
  ok    no recent failed snapshots/restores
  ok    latest runs succeeded
  ok    recent warning events

11 check(s): 0 failed, 0 warning(s), 0 not permitted (scope: namespace media)
```

**3. Pause and unpause** the schedule. It is idempotent, so re-running prints `unchanged`:

```console
$ kubectl kopiur suspend schedule nightly -n media
snapshotschedule.kopiur.home-operations.com/nightly suspended

$ kubectl kopiur resume schedule nightly -n media
snapshotschedule.kopiur.home-operations.com/nightly resumed
```

**4. Run maintenance out of band (deep).** A full pass against the `nas` repository, waited to completion:

```console
$ kubectl kopiur maintenance run --repository nas --full -n media --wait
maintenance.kopiur.home-operations.com/nas full run requested (2026-06-11T12:00:00Z)
maintenance nas full run completed at 2026-06-11T12:01:42Z
```

The plugin stamps the `run-requested` and `run-mode` annotations on the operator-managed `Maintenance`, which runs it through the same lease and single-flight path as the cron slots. Confirm it landed in status:

```console
$ kubectl -n media get maintenance nas -o jsonpath='{.status.manualRun.phase}{"\n"}'
Succeeded
```

:::note[Illustrative output]

The `NEXT-FIRE` time, the maintenance timestamps, and `LAST-SNAPSHOT`, `LAST-FIRE`, `LAST-RUN` and the maintenance outcomes, which read `-` until the first run, all vary per install. What appears exactly as shown is the table headers, the `IN FLIGHT:` line, the doctor checks and footer, the suspend and resume lines, and the `requested (…)` and `completed at …` maintenance lines.

:::
