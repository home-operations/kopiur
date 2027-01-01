---
title: Upgrading Kopiur
sidebar:
  label: Upgrading
---

This page covers upgrading the operator across releases. Most upgrades are a routine `helm upgrade`, or a Flux or Argo reconcile: bump the chart version, roll the Deployments, done. The one exception so far is **0.5.x → 0.6.0**, which moves the CustomResourceDefinitions (CRDs) between two Helm mechanisms and needs one deliberate step to avoid data loss. Read that section before you cross it.

## After 0.11.7: backing up to a kopia repository server (read before you create one)

A `Repository` or `ClusterRepository` can now use a [kopia server](/backends/kopia-server/) you already run, with `backend.kopiaServer`. If you don't use it, you don't need to do anything for it. If you do:

- **Finish the upgrade first.** Apply the new CRDs ([how](/backends/kopia-server/#upgrading-and-downgrading); `helm upgrade` does not do it) and wait until every operator pod runs the new version before you create such a repository. An older operator cannot read one, and one it cannot read can stop it from watching all the others of that kind.
- **Before a downgrade, delete them.** The snapshots on the server stay.

Some things also change for the repositories you have today:

- **A restore that [inherits the security context of a snapshot](/security-context/#snapshot--inherit-the-backups-recorded-identity-restore)** only looks at `Snapshot` objects of the repository it restores from. When a policy writes to several repositories, it could pick one from another repository before, and then fail. A restore that relied on that now waits until the right repository lists the snapshot.
- **Repointing a policy** to a repository the webhook cannot read, for example one you have not created yet, now gives a warning.
- **One unusable repository no longer stops the others** of the same policy.
- **The console API** reports `access` instead of `serverBacked`. This matters only if you read that API yourself.

## After 0.11.7: only `spec.pruning` deletes replicated copies (no action needed, read if a `SnapshotReplication` kept failing)

kopia applies the destination's own retention while it copies. On a destination with kopia's default policy, that could delete copies a `SnapshotReplication` had already made. The run then failed as incomplete, and a failed run never pruned, so copies piled up. Kopiur now turns kopia's retention off for the copied identities before each run, and prunes after an incomplete run too. A migrate-mode `spec.seed` gets the same protection. If you raised the `keep-*` values in the destination's global kopia policy by hand, you can leave them or put them back.

If your replication was affected, expect the first run after the upgrade to:

1. copy again every snapshot the source still has and the destination lost,
2. remove the old `Snapshot` objects whose kopia snapshot is gone, counted in the new `status.lastRun.staleCopiesRemoved`,
3. prune the copies that piled up, if you set `pruning`. That can be thousands of deletions, and a `retention` prune does not trip the mass-deletion breaker.

You do not need to delete those old `Snapshot` objects yourself. See [Only `spec.pruning` deletes copies](/snapshot-replication/#only-specpruning-deletes-copies).

An incomplete replication or seed now says why: the message quotes a problem kopia reported, and the mover log lists them (the first 200 at the default log level). The new `status.lastRun.damagedCopies` counts copies that lack files because kopia could not read them from the source. Earlier versions did not report those.

## After 0.11.7: a failed backup leaves no partial snapshot behind (cleanup of old ones is up to you)

A backup that failed on unreadable files left a partial snapshot in the repository for each attempt, and nothing tracked it. Kopiur now deletes it. Partial snapshots from earlier versions stay until you remove them. See [Partial snapshots left behind by failed backups](/troubleshooting/#partial-snapshots-left-behind-by-failed-backups).

## After 0.11.7: doctor no longer calls deliberately waiting work stuck, and words its findings differently (only if you script on doctor)

`kubectl kopiur doctor` could exit `1` on work that was waiting on purpose. Now a populator `Restore` that no PVC has claimed yet, and work held by a repository you suspended, are not reported for their age. Work that is really blocked is still reported. See [Blocked is not the same as old](/cli/operations/#blocked-is-not-the-same-as-old).

A finding is now a count and the first few objects instead of one long line. If you parse that text, read `objects` from `-o json` instead, or use `-o wide` to list every object with its fix.

## After 0.11.7: a restore records when it ran and which repository it read (no action needed)

`status.timing` and `status.resolved.repository` on a `Restore` were never filled in. They are now, for failed runs too. A restore that finished before the upgrade keeps its gaps, and the console says "start not recorded" for it. `kopiur_restore_duration_seconds` is published only for a restore that completed, and now includes the time spent connecting to the repository.

## After 0.11.6: a repository runs at most 4 verifications at once (read if many policies verify one repository)

Each repository now caps how many verification Jobs, quick and deep together, run against it at once across all its policies: [`spec.concurrency.maxConcurrentVerifyJobs`](/repositories/#concurrency--cap-the-mover-jobs-one-repository-runs-at-once), **default `4`**. Before, there was no limit. A repository with more than 4 verifications due at the same time now **queues** the extras instead of starting them all: they wait with `VerificationQueued=True` on the policy and run, oldest due first, as slots free. Every verify lists the whole repository, so this bounds the load that stalled 61 concurrent verifies on one NFS repository (issue #892).

Nothing is skipped; a queued verify runs late, not never. To restore the old unlimited behaviour, set `maxConcurrentVerifyJobs: 0` on the repository.

The cap costs API reads the previous version did not make: one label-selected Job LIST each time a due verify is admitted, and one more on every 30–60 second re-check of a queued verify. With `maxConcurrentVerifyJobs: 0` there are none. Verify Jobs started by the previous version carry no `kopiur.home-operations.com/verify-pool` label and are not counted, so right after the upgrade a repository can briefly run more than its cap until those finish. Schedule `jitter` values now also accept compound durations such as `2h30m`.

## After 0.11.6: long names no longer break restores, mover Jobs or the web UI (no action needed)

A name longer than Kubernetes allows used to reach the cluster as-is. The worst case was a restore of a replicated snapshot without `--name`: the default `restore-<source>-<timestamp>` came to 67 characters, the apiserver rejected the restore Job, and the `Restore` waited in `Resolving` for ever. Kopiur now shortens every such name itself. Names that already fit are unchanged.

- **Default names from the CLI and the console.** `restore-<source>-<timestamp>` and `<policy>-manual-<timestamp>` stay within 57 characters. A long source or policy name is cut short and gets an 8-character hash. The timestamp is never cut. A `--name` you pass is used as given.
- **The restore Job.** It takes the `Restore`'s name only when that fits 57 characters. A longer name is cut short and hashed. A `Restore` named 58 to 63 characters may have a Job running under its full name across the upgrade. The operator finds that Job and finishes it, so the restore never runs twice.
- **Labels.** A label that carries a resource name gets the same treatment past 63 characters. That covers the policy and schedule labels on `Snapshot`s, the instance labels on maintenance, replication and verify Jobs, a repository's discovery Job and its web-UI server, and the replication label on copied snapshots. A name that long could never be stored in a label before, so no object you have today changes. Where a tool has only such a label to go on (a `Snapshot` with no `spec.policyRef`), `kubectl kopiur snapshots list` shows the value followed by `(hashed)` in the policy column, and the console shows no policy for that row, so the hash is not mistaken for a policy's name. The policy's own page in the console still lists the row. The operator never trusts the label alone before it deletes: retention and the policy and schedule cascades also check the owner each `Snapshot` records.
- **The web-UI server** (`spec.server`). Its object names change only for a repository named over 54 characters, whose `<name>-kopia-ui` Service name was never valid. A server like that did not work in 0.11.6 and earlier. The operator now creates it under shorter names and deletes the Deployment, ConfigMap and Secrets it left under the old ones, but only if they belong to that repository. A generated password is regenerated in that case, because the old Secret is one of the objects replaced.
- **A rejected mover Job fails the `Restore`.** If the apiserver refuses a restore Job as invalid and names the field, the `Restore` now goes to `Failed` with reason `MoverJobRejected` and `Stalled=True`. In 0.11.6 and earlier it retried silently. See [`MoverJobRejected`](/troubleshooting/#restore-failed-with-moverjobrejected--the-apiserver-refused-the-mover-job).
- **Every other rejected object shows as `Stalled=True`, and is retried.** When the apiserver refuses any other object Kopiur builds with `422 Invalid` or `413`, the owning resource gets `Stalled=True` with reason `ChildRejected` or `MoverLaunchRejected` and a message with the fix. That includes a mover Job an **admission policy** (a `ValidatingAdmissionPolicy` or a webhook) denies, and a `RoleBinding` blocked by an existing one with a different `roleRef`. The resource is not failed: Kopiur retries every 5 minutes instead of every 30 to 60 seconds, and the condition clears by itself once the object is accepted. `Stalled=True` can stand beside `Ready=True`: a healthy `SnapshotPolicy` whose verify Job is denied, or a `Ready` repository whose web-UI `Deployment` is refused, keeps `Ready=True`. Tools that follow kstatus, Flux and Argo among them, read `Stalled=True` first and report the resource as failed whatever `Ready` says. So if a health check starts failing on a Kopiur resource after the upgrade, read its `Stalled` condition. See [`ChildRejected`](/troubleshooting/#stalledtrue-with-childrejected-or-moverlaunchrejected--the-apiserver-refused-an-object-kopiur-built).
- **Old web-UI server objects are cleaned up, visibly.** For a repository named 55 to 63 characters with `spec.server`, the operator deletes the objects 0.11.6 left under the old names. With `auth.generate`, that replaces the generated password once; the repository gets a `ServerPasswordRegenerated` Event. If the operator may not delete one of them, the repository shows `LegacyServerObjectsReaped=False` with the command to run, and a server teardown or a `ClusterRepository` deletion waits until they are gone. See [Server → names](/server/).
- **No more Job-name warnings.** In 0.11.6 and earlier, admission warned when a `Restore` or `Snapshot` name was over 57 characters, or a `SnapshotSchedule` name over 42, claiming the mover Job takes that exact name. Every mover Job name is now capped by the operator, so those warnings were untrue and have been removed.

## After 0.11.2: the CLI names a namespaced repository `Repository/<namespace>/<name>` (only if you parse CLI output)

`kubectl kopiur status`, `kubectl kopiur snapshots -o wide` (the `COPIED-FROM` column) and `doctor` now print a namespaced repository as `Repository/<namespace>/<name>` instead of its bare name, the same form the console uses; a cluster-scoped one stays `ClusterRepository/<name>`. See [`status`](/cli/operations/#status).

## After 0.11.2: doctor fails on an unknown reason on a blocking gate (only if you script on doctor's exit code)

When a newer operator parks an object with a condition reason this plugin doesn't know, on a blocking gate such as `MoverPermitted=False`, `doctor` now reports it as a failure and exits `1`, as the console does. Before, it only warned and exited `0`. Upgrade `kubectl-kopiur` to clear it. See [Blocked is not the same as old](/cli/operations/#blocked-is-not-the-same-as-old).

## After 0.11.2: a restore of a gone snapshot id fails instead of picking another snapshot (read if you pin snapshots)

When a restore's recorded kopia snapshot id no longer exists, and the restore can't supply a valid start time plus the full identity (path, username, hostname), it now fails with an actionable not-found. Before, it could restore a different snapshot at the same path. A pin is the usual cause, because kopia gives a pinned snapshot a new id. See [Restores → `snapshotRef`](/restores/#snapshotref--restore-a-specific-snapshot-the-default).

## After 0.11.2: a `streamExec` restore with an invalid `asOf` fails (only if your restores bypass the webhook)

A `target.streamExec` restore whose `asOf` is not a valid RFC3339 instant now fails instead of streaming the latest snapshot, the same as the other targets. Admission already rejects an invalid `asOf`, so only a `Restore` created without the webhook is affected.

## After 0.11.2: a `Maintenance` keeps its conditions when its lease owner changes (bug fix, no action needed)

Updating the `LeaseOwned` condition used to erase a `Maintenance`'s `Ready`, `Reconciling` and `Stalled` conditions. They now survive. Affects anyone who reads or waits on a `Maintenance`'s conditions.

## After 0.11.2: an out-of-scope `pvcSelector` in "snapshot now" is reported as invalid (only if you script on the console API or the CLI error text)

Running "snapshot now" (`kubectl kopiur snapshot now` or the console) on a policy whose `pvcSelector` names a namespace other than the policy's own is refused, as the operator refuses it. The refusal is a validation error with a fix line: the console returns `400` `urn:kopiur:problem:invalid`, not `422` `urn:kopiur:problem:admission`, because no webhook was involved. See [`snapshot now`](/cli/backup-restore/#snapshot-now).

## After 0.11.2: a `ClusterRepository` behaves exactly like a `Repository` (no action needed)

The two repository kinds now run one shared lifecycle, so three cluster-only differences are gone:

- **A bare-path filesystem `ClusterRepository` (no `volume`) self-heals its kopia maintenance owner and reports `IndexBlobHealth`.** It used to keep the controller pod's ephemeral identity as owner, so with `identityDefaults.cluster` set its managed `Maintenance` could yield forever with `MaintenanceYielding`. It now also gets `status.storageStats.indexBlobCount` and the too-many-index-blobs Warning.
- **`ClusterRepository` `status.storageStats.snapshotCount` updates only on catalog scans**, like a `Repository`'s, so it always pairs with `totalSizeBytes` from the same scan. Between scans it keeps the last scan's value instead of the raw count from the latest bootstrap Job. The same goes for the `kopiur_repo_snapshot_count` gauge.
- **A `Repository` bootstrap whose credential Secret is missing no longer creates the mover ServiceAccount and RoleBinding first.** It fails `MissingDependency` before minting anything, as a `ClusterRepository` always did.

## After 0.11.2: doctor reports a check you may not run as "not permitted" (only if you parse doctor output)

Before this release a doctor check that RBAC refused was a warning, and its text carried the marker `(RBAC)`. It is now its own outcome. Nothing changes for a user who may run every check, and the exit code is unchanged: `1` only when a check failed.

If a script reads doctor's output, check these:

- **Text.** A refused check prints `skip` instead of `warn`, followed by a `fix:` line. The summary line gains a count: `10 check(s): 0 failed, 0 warning(s), 1 not permitted (scope: …)`. The `(RBAC)` marker is gone.
- **`-o json` and `-o yaml`.** `outcome` has a fourth form, `{ notPermitted: [{ verb, resource, namespace }] }`. Each check may also carry `denied` (the same objects, for any outcome) and `note`. See [`doctor` → `-o json` and `-o yaml`](/cli/operations/#-o-json-and--o-yaml).
- **`credential secrets present` can pass for a Secret you may not read.** It does so only when the controller recorded the Secret it connected with; the row then carries `denied` and a `note`. See [A check you are not permitted to run](/cli/operations/#a-check-you-are-not-permitted-to-run).
- **The console's `GET /api/v1/doctor`.** `outcome` gains the value `NotPermitted`, and each check gains `denied` and `note`. A console user now sees `webhook-admits` as **Not permitted**, and `credentials-present` as a pass with a note or as **Not permitted**, rather than as warnings; see [Doctor in the console](/ui/#doctor-in-the-console).
- **A `ClusterRepository` password reference with no namespace no longer fails `credential secrets present`.** Doctor now reads it from the operator's namespace, as the controller does.

A transport or server error on a check is still a warning. Its text is now short (`cannot list secrets: 500 InternalError: …`) and no longer includes the whole API `Status` object.

**`status.resolvedCredentialVersion` is now recorded for every backend.** It used to be written only for a `filesystem` repository without a `volume`. A repository that connects in a mover Job now records it too, each time that Job connects. A repository that was already `Ready` before the upgrade records it on its first reconcile under the new controller, with no new Job and no reconnect. If that repository's last bootstrap Job is still present, this waits until Kubernetes has removed the finished Job. Until the field is set, the console shows `credentials-present` as **Not permitted** for that repository. There is nothing to apply.

## After 0.11.2: a restore caught in a repository outage retries (no action needed, read if you rely on a restore failing)

Before this release a `Restore` whose mover could not reach the repository failed for good. It now goes back to `Pending` with reason `AwaitingRepositoryRetry` and runs again once the repository is `Ready`, after a wait that starts at 30 seconds and doubles to 10 minutes. There is no limit by default. See [Restores → When the repository is unreachable](/restores/#when-the-repository-is-unreachable).

- **A populator claim that failed this way before the upgrade heals by itself.** On the first reconcile under the new controller, a claim recorded as `Failed` with reason `MoverJobFailed` whose failure was `RepositoryUnavailable` is retried, and its PVC binds once the repository is reachable. No other failed claim is touched.
- **A direct restore (`target.pvc`, `target.pvcRef`, `target.streamExec`) that failed before the upgrade stays failed.** Its target may hold newer data by now. Create a new `Restore` if you still want it.
- **If you depend on a restore failing fast during an outage** (a pipeline that reacts to `Failed`), set `policy.onRepositoryUnavailable: Fail`, or bound the retry with `policy.repositoryRetry`.
- **A new claim on a populator `Restore` is now held while the repository is not `Ready`**, instead of launching a mover that fails. The `waitTimeout` window is paused for the outage as well as for a suspension.
- **Rolling back.** An older controller does not know the reason `RepositoryRetriesExhausted`. It leaves a claim with that reason alone, including its `prime-<uid>` PVC. Delete and re-create the claiming PVC to clear it.

## After 0.11.2: a `Restore`'s projected credentials are removed when it is idle (no action needed)

With `credentialProjection.enabled: true`, the copy `<restore>-restore-creds-0` used to stay in the namespace for as long as the `Restore` existed. For a populator `Restore` kept as a PVC's `dataSourceRef`, that was forever. It is now deleted once no mover Job of that `Restore` is left, and written again when the next one starts.

- **Copies left by earlier versions are removed after the upgrade**: by the `Restore`'s next reconcile, or by the periodic sweep within a few hours.
- `status.cleanup.credsReapedAt` on the `Restore` records the last removal.
- The removal needs the operator's permission to delete Secrets, which the Helm flag `features.credentialProjection.enabled` grants. With the flag off the copies stay, exactly as a `Snapshot`'s do.

## After 0.11.2: a staged backup waits for its volume to detach (no action needed)

A backup that uses a staged PVC (`copyMethod: Snapshot` or `Clone`) used to delete that PVC the moment its mover pod was gone, while the volume was still detaching. The CSI provisioner then logged `VolumeFailedDelete` warnings on the PV until the detach finished. Kopiur now waits, for up to two minutes, until no `VolumeAttachment` names the volume. Expect the staged PVC to live a few seconds longer after each backup, and the warnings to stop. See [Troubleshooting](/troubleshooting/).

## After 0.11.1: a cache volume no longer holds repository credentials (no action needed)

kopia writes the credentials of the backend in plain text into its configuration file. Before this release the mover kept that file on the cache volume. The credential files of backends such as SFTP and GCS, and the kopia logs, were there too. A `mover.cache` with `mode: Persistent` therefore kept them on its PVC between runs.

The mover now keeps those files on a volume that belongs to the pod. A sized cache volume is mounted at `/var/cache/kopia-volume` and holds the kopia cache only. See [Backups → What a cache volume holds](/backups/#what-a-cache-volume-holds).

- Existing `Persistent` cache PVCs are cleaned on their next run. The first mover that mounts one removes the old configuration, credential and log files from it. The cache stays, so that run is not a cold one.
- A cache PVC that no mover mounts again keeps the old files. Delete such a PVC by hand. If you do not trust the storage of that PVC, rotate the backend credentials.
- Use the mover image of the same release as the controller. The chart does this. An older mover image under the new controller has one limit. A repository seed or a `SnapshotReplication` mover then keeps its extra kopia caches on the pod volume. The kopia cache budgets still limit them.
- The permission error names a new path. A cache volume that the mover cannot write now fails with `permission denied` under `/var/cache/kopia-volume`. The old path was `/var/cache/kopia/logs`.

## Group snapshots need the `v1` API: only if you use `groupBy: VolumeGroupSnapshot`

Kopiur now uses the `groupsnapshot.storage.k8s.io/v1` API for group snapshots, and no longer uses `v1beta1`. external-snapshotter serves `v1` from release 8.6. `groupBy: VolumeGroupSnapshot` is the default for a `pvcSelector` source. On a cluster with an older release, each `Snapshot` of such a policy fails with reason `NoVolumeGroupSnapshotClass`. The `SnapshotPolicy` itself can stay `Ready`. Single-PVC backups and `groupBy: None` are not affected. Per-volume snapshots already used `snapshot.storage.k8s.io/v1`.

**Action:** before you upgrade Kopiur, run `kubectl api-versions | grep groupsnapshot`. If the output does not include `groupsnapshot.storage.k8s.io/v1`, upgrade the `snapshot-controller`, its CRDs, and your CSI driver's `csi-snapshotter` sidecar to 8.6 or later. If you cannot upgrade them, set `groupBy: None`. See [Copy methods → Multi-PVC and consistency groups](/copy-methods/#multi-pvc-and-consistency-groups).

If your cluster does not already run a snapshot controller, install the `snapshot-controller` chart from the [home-operations Helm charts repository](https://github.com/home-operations/helm-charts):

```sh
helm install snapshot-controller oci://ghcr.io/home-operations/charts/snapshot-controller \
  --namespace kube-system --version 0.1.2 --wait
```

Chart `0.1.2` installs the controller and snapshot CRDs from external-snapshotter `v8.7.0`, including the group snapshot `v1` API. Your CSI driver, its `csi-snapshotter` sidecar, and matching snapshot classes are separate requirements. See [Copy methods → What it requires](/copy-methods/#what-it-requires) and [Multi-PVC and consistency groups](/copy-methods/#multi-pvc-and-consistency-groups). If a snapshot controller is already installed, upgrade that installation instead of installing another controller.

## `privilegedMode` grants capabilities to a root mover; it never changes the UID

`privilegedMode: true` now adds the capabilities a backup or restore needs (backup `DAC_OVERRIDE`; restore `CHOWN`, `DAC_OVERRIDE`, `FOWNER`, `FSETID`), but **only when the mover already runs as root** (`runAsUser: 0`). It never sets or changes the UID. A mover with `privilegedMode: true` and no `runAsUser` keeps running as `65532`, exactly as before, and gets a `PrivilegedModeInert` warning. See [Security context → What `privilegedMode` grants](/security-context/#what-privilegedmode-grants).

**Action:** to get the new capabilities, set `runAsUser: 0` and `runAsNonRoot: false` in the mover `securityContext`. Before you do, check where the repository lives. On a **filesystem repository** (NFS, hostPath) a root mover writes root-owned blobs that the other, non-root movers of that repository (maintenance, verify, snapshot delete, pin) cannot read, and an NFS export with `root_squash` refuses the root writes outright. Give root movers their own filesystem repository, or run every mover of that repository as root. Object-storage repositories are not affected.

## Mover Role names: only if your release name is long (over ~30 characters)

The three mover identities — `<release>-mover`, `<release>-stream-mover` and `<release>-snapshot-replication-mover` — are now all built from one **pre-capped stem** instead of each being truncated to 63 characters after its suffix was appended. Appending after the cap meant a long enough `fullname` cut the suffix off, and two roles that must never share an identity collapsed onto one name: the `pods/exec`-carrying stream role could land on the same object name as the generic mover role every ordinary backup Job runs as.

**If the chart's `fullname` — your release name, or `fullnameOverride` — is 36 characters or shorter, nothing changes.** That covers the default `kopiur` and essentially every normal install; `helm template` before and after renders byte-identical names.

Above 36 characters the three names change, because the stem is now capped at 36 so the longest suffix always fits. With a `fullname` of `platform-backups-production-cluster-kopiur` (42 characters), the mover role goes from `platform-backups-production-cluster-kopiur-mover` to `platform-backups-production-cluster-mover`, and the stream role from `platform-backups-production-cluster-kopiur-stream-mover` to `platform-backups-production-cluster-stream-mover` — one shared stem now backing all three names. Run `helm template` with your values and `diff` the `mover` names if you want the exact before/after.

`helm upgrade` creates the new Role/ClusterRole and removes the old one, and the controller mints the matching per-namespace ServiceAccount and RoleBinding on the next reconcile. Nothing fails in between: in-flight mover Jobs keep referencing the ServiceAccount they were created with, which still exists.

The **old** per-namespace ServiceAccounts and RoleBindings are left behind, because Kopiur never deletes minted mover RBAC (see [RBAC reference](/rbac/#the-stream-source-mover-kopiur-stream-mover)). Find and remove them per namespace:

```sh
kubectl get serviceaccount,rolebinding -A -l app.kubernetes.io/managed-by=kopiur
kubectl delete rolebinding <old-name> -n <ns>
kubectl delete serviceaccount <old-name> -n <ns>
```

Doing this matters most for an old `…-stream-mover` ServiceAccount, whose RoleBinding carries `create pods/exec`.

## Generated Job names are capped at 57 characters (Kubernetes 1.37 WorkloadWithJob)

Kubernetes 1.37's `WorkloadWithJob` derives a `<job>-pgt-0` name from every Job, and that name must fit 63 characters. So the Jobs Kopiur names itself are now capped at **57** characters, with a hash suffix when they would be longer. This needs **no action**:

- **Snapshot-delete batches (`snapdel-*`)** get shorter names. In-flight batches are found by label and by their member list, never by name, so a batch running across the upgrade is still recognized and nothing is deleted twice.
- **Pin Jobs (`<snapshot>-pin`), `runJob` hook Jobs, and repository discovery Jobs (`<repo>-discovery`)** only change for long names. The operator first looks for a Job under the old name, so one running across the upgrade is finished, not started a second time.
- **Backup Jobs** take their `Snapshot`'s name when it fits 57 characters, and a shortened, hashed form of it otherwise. That covers manual, scheduled, fanned-out and multi-repository `Snapshot`s alike. Releases after 0.11.6 also cap restore Jobs the same way; see [the note above](#after-0116-long-names-no-longer-break-restores-mover-jobs-or-the-web-ui-no-action-needed).

One generated name can still reach 63 characters and is not capped to 57 yet: populator restore Jobs (`<restore>-populate-<hash>`, when the `Restore` name is over 39 characters).

## Per-repository mover concurrency: what the first reconcile after the upgrade does

The release that adds [`concurrency.maxConcurrentJobs`](/repositories/#concurrency--cap-the-mover-jobs-one-repository-runs-at-once) needs **no action**. With no cap set anywhere, which is the default, the gate costs one branch, performs no extra API calls, and changes nothing about backups. The notes below matter only once you set a cap, and only across the upgrade itself.

### Pre-upgrade mover Jobs are invisible to the counter

The pool is counted with a single label selector on `kopiur.home-operations.com/repo-pool`, and the previous version never stamped that label. So a mover Job that was already running when you upgraded **does not count** against its repository's cap. For as long as those Jobs run, the operator can briefly over-admit: you might see four movers against a `maxConcurrentJobs: 3` repository until the pre-upgrade ones finish.

That is the deliberate choice, not an oversight. The alternative, treating an unlabeled Job as belonging to every repository, would count each one against every cap at once and park the entire fleet on upgrade. Over-admitting for one run window is strictly the better failure. It resolves itself with no intervention, because every Job created after the upgrade carries the label.

### In-flight pre-upgrade Jobs just drain — you do not have to quiesce first

A `Job`'s pod template is immutable, so a natural worry is that the operator will try to stamp the new pool label onto a mover Job that is already running, and be refused with a `422`.

It does not. Every pooled spawn path checks whether its mover Job already exists and **returns before touching it**. The operator never re-applies an existing Job's pod template, on this upgrade or any other. A Job created by the previous version therefore runs to completion exactly as it is, unlabeled and, per the note above, uncounted. Its successor is created fresh with the new template. There is no error to see, nothing to retry, and no reason to drain your schedules before upgrading.

### A leader failover has the same one-window shape

The gate counts the pool by listing Jobs, and there is a gap between deciding to admit a run and that run's Job becoming visible to the next list. Within one operator process that gap is closed exactly: the leader keeps an in-memory record of the admissions it has granted, so two runs that start at the same instant cannot both read an empty pool. Only the leader reconciles, so there is never a second replica whose record this would have to agree with.

A **leader failover** resets that record. The new leader begins from the listed Jobs alone, so for the length of one reconcile pass it can admit a run whose predecessor's Job the API has not published yet. That is the same brief over-admission as the pre-upgrade case above, bounded to the moment of the handover, and self-correcting on the next pass. As there, no cap is ever _under_-run: the record only ever adds to what the list shows, so losing it can never park a repository that has room.

## Admission-only: jitter and deadline rules (re-apply only)

Two rules now **tighten fields that already shipped**. The admission webhook enforces them, and the reconcilers deliberately do **not** re-check them:

- A `jitter` window over **24h** is rejected on `SnapshotSchedule.spec.schedule`, `SnapshotPolicy.spec.verification.{quick,deep}`, `Maintenance.spec.schedule.{quick,full}`, and both replication kinds' `spec.schedule`. Jitter is a spread _within_ a cron period, not a schedule offset. For `Maintenance` and `RepositoryReplication` the _parse_ is new too: an unparseable window used to be accepted and then silently degrade to no jitter at reconcile.
- A **negative** `startingDeadlineSeconds` on a `SnapshotSchedule` is rejected. It is not "no deadline". The miss check is `now - slot > deadline`, so a negative value marks every slot expired the instant it fires, and the schedule silently skips every run forever while reporting itself healthy. Omit the field for no deadline. `0` is legitimate.

**Nothing breaks on upgrade.** A stored object carrying either value keeps reconciling exactly as it did before. A tightened rule that ran in the reconciler would stop backups on objects nobody touched, which is precisely the failure mode this split exists to prevent. The rejection lands on the next `kubectl apply`, or Flux or Argo reconcile, that writes that object.

So the practical shape is this: **a GitOps repo containing one of these values will fail to apply after the upgrade, while the running cluster carries on**. Grep your manifests before you roll:

```console
$ grep -rn 'jitter:' path/to/manifests   # anything over 24h
$ grep -rn 'startingDeadlineSeconds: -' path/to/manifests
```

The webhook's rejection names the exact field and value, so a surprise here is a clear message rather than a mystery.

:::note[The repository-level `scheduleDefaults.jitter` is not in this bucket]

The same 24h cap applies to a `Repository` or `ClusterRepository`'s new `spec.scheduleDefaults.jitter`, but it needs none of the care above. The admission-only split exists to protect objects that were stored _before_ a rule tightened. This field is brand new, so no stored repository can be carrying a value it rejects. There is nothing to grep for.

:::

## After 0.10.10: stale discovered Snapshots expire on large repositories (no action needed, expect one cleanup burst)

Before this release, a repository holding more than 1,000 snapshots never expired a discovered `Snapshot` row whose kopia snapshot had been deleted repository-side, for example pruned by a peer cluster's GFS retention. The rows only accumulated, into the tens of thousands on a shared repository ([#476](https://github.com/home-operations/kopiur/issues/476)). Now each scan knows every snapshot ID in the repository, so stale rows expire at any realistic size, `catalog.retain` bounds existing rows as well as new ones, and `status.catalog.coverage` reports what the last scan could account for. See [The catalog → keeping the row count bounded](/repositories/#keeping-the-row-count-bounded--the-window-coverage-and-retain).

There is nothing to apply beyond the normal upgrade, but these are worth knowing:

- **The first scan after upgrading may delete a large backlog of discovered `Snapshot` CRs at once.** Deletion runs with bounded concurrency, so it is a one-time burst of API writes, not a stampede. It only removes Kubernetes objects: discovered rows are forced to `deletionPolicy: Retain`, so no kopia data is deleted and every snapshot stays restorable [by identity](/restores/#restoring-a-snapshot-kopiur-didnt-create).
- **With `catalog.periodicRefresh` off, the default, that first scan waits for a spec change or a request.** To reclaim the backlog now, request a scan: `kubectl annotate repository <name> -n <ns> kopiur.home-operations.com/catalog-scan-requested-at=$(date -u +%FT%TZ) --overwrite`, or `kubectl annotate clusterrepository <name> …` with no `-n`.
- **Upgrade the mover image together with the controller.** An older mover does not return the snapshot-ID list, so a repository over the 1,000-snapshot window reports `coverage: Partial` and its stale rows are not expired until the mover matches. This only matters if you pin `mover.image.tag` or `mover.image.digest` separately from the chart version.
- **`storageStats.totalSizeBytes` may change on large repositories.** It is now computed over the full listing, the newest snapshot of every source, rather than over the snapshots that fit in the materialization window, so sources that previously fell outside the window are now counted. Backup preflight rules that read `repository.sizeBytes` see the new, more accurate figure.

## After 0.10.5: the `NoAdoptableHistory` warning no longer exists (no action needed)

Versions after 0.10.5 remove the `NoAdoptableHistory` Warning Event outright. There is nothing to apply: no schema change, no flag, no RBAC. The operator simply stops emitting it.

**What changed.** A `SnapshotPolicy` with no history of its own, pointed at a repository that already holds `origin: discovered` snapshots belonging to something else, used to get a `NoAdoptableHistory` Warning Event on **every** reconcile, roughly every five minutes, until its own first backup landed. On a daily cron that is days. And that is the ordinary shape of a shared repository: retire one app, whose snapshots stay as discovered rows because the deletion cascade defaults to `Retain`, then add a different app against the same `ClusterRepository`. The new app's policy then warns indefinitely about history that was never meant for it.

**Why it was removed rather than tuned.** The event existed to catch one disaster-recovery case: a rebuilt policy whose identity no longer matches the history it was meant to inherit. But a kopia identity is a pure function of inputs you author in Git. Those are the policy's name and namespace, `spec.identity`, the repository's `identityDefaults` including `cluster`, labels and annotations, the PVC name, and `sourcePathOverride`. Nothing about the live cluster feeds it, so a GitOps re-apply cannot drift an identity on its own; every mismatch begins as a human edit to a manifest. The event could not tell that rare case apart from the common shared-repository one, and in practice it taught people to set `spec.adoption: Ignore` to make the noise stop, which disables the very adoption it was meant to protect.

**Where the signal went.** From "wait for a warning that it didn't work" to "check that it did":

- `status.adoption.lastScanMatched` and `status.adoption.lastScanUnmatched` on the `SnapshotPolicy` say how many discovered rows matched this policy's identity at the last adoption pass, and how many didn't. Both absent means no pass has run yet; `0`/`0` means the catalog was empty. A multi-repository policy sums across its ready targets.
- `kubectl kopiur snapshots list -n <ns> --origin discovered --repository <repo>` lists the history in that repository that no live policy has claimed. It should be empty after a complete disaster recovery.
- `status.adoption.totalAdopted` is omitted when unset, so **empty output means adoption never ran**, not `0`.

Those are the checks in [Scenario 10 → verification checklist](/scenarios/dr-with-replicated-repository/#verification-checklist) and [Troubleshooting → adoption didn't happen](/troubleshooting/#adoption-didnt-happen).

**If you set `spec.adoption: Ignore`, or `spec.catalog.adoption: Ignore` on the repository, solely to silence this warning, you can remove it now.** The warning was the defect; adoption itself was working correctly. Before you do, re-read the retention hazard in [Scenario 10](/scenarios/dr-with-replicated-repository/#hazards-to-review-before-you-apply). An adopted snapshot comes under the policy's GFS retention, and that is the one substantive reason to keep `Ignore`.

## 0.10.0: SnapshotReplication, multi-repository fan-out, new RBAC, and a new Snapshot phase

Four things to know before you cross this release.

### Apply the CRDs before rolling the operator

Three schema changes ride this release, and **Helm's `crds/` directory is install-only**. A plain `helm upgrade` never updates CRD schemas, as described in [CRD lifecycle](/install/#crd-lifecycle), so on a helm-CLI install you must apply them yourself:

```bash
kubectl apply --server-side -f deploy/crds/
helm upgrade kopiur ...
```

GitOps tooling with a `CreateReplace` CRD policy, meaning Flux or Argo, upgrades them for you. Here is what breaks, per change, if you skip this:

- **`Snapshot.status.phase` gains `Unchanged`** (see [#351](https://github.com/home-operations/kopiur/issues/351)). The mover writes the phase directly onto the status subresource. So a mover image that knows the new value, talking to an apiserver whose CRD does not, will have its status PATCH **rejected by schema validation**.
- **`SnapshotPolicy.spec.repositories`**, the multi-repository fan-out from [#368](https://github.com/home-operations/kopiur/issues/368). With the old CRD the apiserver **prunes** the unknown field from every applied object, and admission then refuses the policy: neither `repository` nor `repositories` is set, so the exactly-one-of rule fails. That is loud, not silent, but the fix is the CRD apply above, not a manifest change. `kubectl kopiur doctor` flags a live `snapshotpolicies` CRD whose schema is missing the field.
- **The new `snapshotreplications` CRD** for [snapshot replication](/snapshot-replication/) simply does not exist until applied. `kubectl apply` of a `SnapshotReplication` fails with "no matches for kind".

### The webhook now covers `snapshotreplications`

The chart's `ValidatingWebhookConfiguration` and `MutatingWebhookConfiguration` gained the `snapshotreplications` resource, and `helm upgrade` applies both. If you maintain webhook configurations out of band, add the resource to each. Otherwise `SnapshotReplication` objects are admitted with **no validation or defaulting**.

### Non-Helm installs need the new RBAC

Re-apply `deploy/rbac/*.yaml` if you apply Role-Based Access Control (RBAC) directly rather than through the chart. There are two additions:

- **`groupBy: VolumeGroupSnapshot`** ([#346](https://github.com/home-operations/kopiur/issues/346)) needs `patch` on `groupsnapshot.storage.k8s.io/volumegroupsnapshots`, because the members of one expansion converge the shared capture by server-side apply, which is a PATCH. It also needs read on the cluster-scoped `volumegroupsnapshotclasses`. Without them, group staging fails with opaque 403s. Nothing else needs these: a policy without a `pvcSelector`, or with `groupBy: None`, never touches that API group.
- **The dedicated snapshot-replication mover Role** (`kopiur-snapshot-replication-mover`, plus its ServiceAccount and binding). Replication movers create the copy `Snapshot` CRs themselves, so they run under their own narrowly-scoped Role: get, list, create, patch and delete on `snapshots`, plus status patch. That is deliberately **not** granted to the ordinary backup or restore mover. Without it, every `SnapshotReplication` run fails with 403s on `snapshots`.

## After 0.7.0: per-run work-spec ConfigMaps no longer exist (no action needed)

Versions after 0.7.0 fix a resource leak. Every mover run, whether backup, restore, verify, replication, maintenance or pin, left its `work-spec.json` ConfigMap behind forever, and clusters with hourly schedules accumulated hundreds. The fix is structural, and both halves are automatic:

- The controller now **embeds the work spec in the mover Job's pod env** as `KOPIUR_WORK_SPEC`. A run is one object, and no per-run ConfigMap is created at all. The Job still lingers to its `ttlSecondsAfterFinished`, 1h by default, so pod logs and `kubectl kopiur logs` are unaffected, and `kubectl get job <name> -o yaml` now shows the full run spec in one place. Repository bootstrap and probe keep one fixed-name result ConfigMap per repository, consumed and deleted by the controller.
- A periodic **legacy sweep**, by default every 6h over ConfigMaps older than 1h with no matching Job, deletes the work-spec ConfigMaps accumulated by earlier versions. Existing clusters converge on their own after the upgrade, with no `kubectl` cleanup required. Watch the backlog drain through the `kopiur_work_spec_cms_swept_total` counter.

If any tooling of yours read the per-run ConfigMaps, read the Job's `KOPIUR_WORK_SPEC` env instead. Details and tuning knobs: [Movers → Run artifacts & cleanup](/movers/#run-artifacts--cleanup).

## After 0.7.1: recurring consumers stop accumulating credential copies (no action needed)

Versions after 0.7.1 fix one half of the credential-projection leak on `spec.credentialProjection`. Projected Secret copies were named after each mover **run**, so recurring consumers such as a `Maintenance` cron or `SnapshotPolicy` verification left one live copy of the repository credentials behind per run, owned by the long-lived CR and never deleted. Copies now use a **stable per-CR name**, for example `<maintenance>-maint-creds-0`, refreshed in place on every run. A periodic sweep deletes the per-run copies earlier versions accumulated.

The chart's `features.credentialProjection.enabled` grant gained the `secrets` **delete** verb to back this cleanup, and `helm upgrade` applies it. If you used projection on an old version and later turned the flag **off**, the sweep cannot delete the leftovers. It logs a warning naming the flag, so either re-enable it once, or delete the copies by hand.

## After 0.7.2: **backups** stop accumulating credential copies (no action needed)

The 0.7.1 fix above did not cover the highest-frequency consumer, so you may have watched your Secret count keep climbing. The stable name is `<snapshot>-creds-0`. But a `Snapshot` **is** the per-run object, so "one copy per CR" was still one live copy of your repository password and backend keys per backup, per namespace, retained for the entire GFS window because the `Snapshot` CR owns the kopia snapshot through a finalizer. A stable name bounds copies per CR; it cannot bound them per run. The lifetime was the bug, not the name.

Versions after 0.7.2 reclaim a copy when the run that needed it finishes. Both halves are automatic and need no `kubectl`:

- Each `Snapshot` reclaims its own copies at its terminal phase, once its mover Job can no longer schedule a pod that would read them.
- The periodic sweep reclaims the copies of any already-finished `Snapshot`, which is what drains the backlog. Most of it goes within ten minutes of the rollout, because terminal Snapshots re-reconcile on that cadence. The rest goes on the next sweep pass.

Watch it land on `/metrics`. **`kopiur_projected_secrets_live`** is the live count of projected copies. It should fall to roughly the number of runs in flight and then stay flat across your backup window, instead of stepping up once per run. `deriv(kopiur_projected_secrets_live[24h]) > 0` is the alert if this ever regresses. Details: [Movers → The object sweep](/movers/#the-object-sweep).

`runJob` hooks also now get a default `ttlSecondsAfterFinished` of 1h when your `jobSpec` omits one, so a completed hook Job and its Pod no longer linger for the whole retention window. Set the field explicitly to keep them longer.

## Upgrading 0.5.x → 0.6.0 (one-time CRD migration)

:::danger[0.5.x → 0.6.0 is a breaking upgrade: read this first]

Two things change at once on this crossing, and both can bite:

- **The CRDs are pruned and re-installed.** The old release-owned CRDs are deleted and re-created, which **cascade-deletes every `kopiur.home-operations.com` object**: your `Repository`, `ClusterRepository`, `Snapshot`, `Restore`, `SnapshotPolicy`, `SnapshotSchedule`, `Maintenance`, and `RepositoryReplication` resources.
- **The Helm values were restructured** to the org operator-chart shape, so your 0.5.x values do **not** apply unchanged.

Both are **one-time**, on this specific crossing. Upgrades from 0.6.0 onward are routine. Follow the numbered steps below **before** you upgrade: the CRD pin only works while you are still on 0.5.x.

:::

### Why this happens

In **0.5.x** the 8 CRDs were rendered as ordinary Helm templates, so they were **owned by the Helm release**. In **0.6.0** they moved into Helm's special `crds/` directory, which Helm installs on `helm install` but never tracks as part of the release. See [CRD lifecycle](/install/#crd-lifecycle) for the steady-state behavior.

Because 0.6.0 no longer renders the CRDs as release-owned templates, a `helm upgrade`, or a Flux reconcile, sees them **leave the release manifest** and **prunes them**. Deleting a CRD deletes every custom resource of that kind. Helm then installs the `crds/`-directory copies, but that path only runs on a fresh install. So the net effect is the CRDs, and your custom resources, getting removed and re-installed.

:::note[Your backups themselves are safe]

Only the **Kubernetes CR objects** are affected. The **kopia snapshots in your repository are not touched**, so the backup data is intact. GitOps re-applies the CRs straight from Git, as described under [recovery](#recovery--if-you-already-upgraded). Non-GitOps users can re-adopt the existing snapshots through a discovered `Restore`.

:::

### The upgrade, step by step

Do all of this **while you are still on 0.5.x**. The CRD pin in step 2 only takes effect if it is in place before the upgrade runs.

**1. Confirm you are on 0.5.x.**

```bash
helm list -n kopiur-system            # the CHART column reads kopiur-0.5.x
# GitOps instead of the Helm CLI:
flux get helmrelease kopiur -n kopiur-system
```

**2. Pin the CRDs so the upgrade cannot delete them.** Annotating the live CRDs with `helm.sh/resource-policy: keep` makes Helm **skip the prune**, so the CRDs, and every CR they hold, survive. The new `crds/`-directory install then finds them already present and does nothing. The CRDs carry no distinguishing label, so select them by their API group:

```bash
# Run BEFORE upgrading / reconciling to 0.6.0
for crd in $(kubectl get crd -o name | grep kopiur.home-operations.com); do
  kubectl annotate "$crd" helm.sh/resource-policy=keep --overwrite
done
```

Prefer an explicit list? Annotate the eight CRDs by name. It is equivalent, and it errors loudly if one is missing rather than silently matching nothing:

```bash
for name in repositories clusterrepositories snapshotpolicies snapshots \
            snapshotschedules restores maintenances repositoryreplications; do
  kubectl annotate "crd/${name}.kopiur.home-operations.com" \
    helm.sh/resource-policy=keep --overwrite
done
```

Confirm the annotation landed before going further. Every kopiur CRD must show `keep`:

```bash
kubectl get crd -o custom-columns='NAME:.metadata.name,KEEP:.metadata.annotations.helm\.sh/resource-policy' \
  | grep -E 'NAME|kopiur.home-operations.com'
```

:::note[Flux / Argo: the pin survives reconciles]

The `keep` annotation is read from the **live** CRD at the instant Helm would prune it, and Flux's helm-controller, like Argo, runs the same Helm engine. So the pin is honored under GitOps exactly as on the CLI. Helm's three-way merge only strips fields it previously set, so a reconcile will not remove an annotation you added out of band.

- If you run helm-controller **drift detection** (`spec.driftDetection.mode: enabled`), it can revert that out-of-band annotation while you are still on 0.5.x. Leave drift detection off for the cutover, or add the annotation immediately before you trigger the reconcile.
- You do **not** need to change `spec.upgrade.crds` for safety, because the pinned CRDs persist whatever its value. Set it to `CreateReplace` if you also want the **0.6.0 CRD schema** applied on upgrade. That is safe, because replacing a CRD keeps its CRs. Otherwise apply `deploy/crds/` yourself (see [CRD lifecycle](/install/#crd-lifecycle)).

:::

**3. Migrate your Helm values to the 0.6.0 layout.** 0.6.0 **restructured the chart values**, which is the other half of the breaking change. Notably: the old `controller.*` block flattened to the top level, `grafanaDashboard` moved under `monitoring.dashboards`, the `installCRDs` toggle was removed, and new top-level keys were added (`mover`, `resources`, `replicaCount`, `podDisruptionBudget`, probes, scheduling, and more). Your 0.5.x values will **not** map one-to-one, and a key the new schema doesn't recognize is silently ignored, so an unmigrated value quietly reverts to its default. Rebuild your values against [Helm chart values](/configuration/) and the [chart README](https://github.com/home-operations/kopiur/blob/main/deploy/helm/kopiur/README.md) before upgrading.

**4. Upgrade to 0.6.0.**

With the Helm CLI, pass your migrated values file:

```bash
helm upgrade kopiur oci://ghcr.io/home-operations/charts/kopiur --version 0.6.0 -n kopiur-system -f my-values.yaml
```

With Flux or Argo, bump the chart to `0.6.0`, for example `spec.chart.spec.version: 0.6.0` on the `HelmRelease`, **together with** the migrated values. Commit, then reconcile:

```bash
flux reconcile helmrelease kopiur -n kopiur-system --with-source
```

**5. Verify nothing was lost.** The CRD count should still be 8, and every resource should still be there:

```bash
kubectl get crd | grep kopiur.home-operations.com   # expect 8 lines
kubectl get repositories,clusterrepositories,snapshots,restores,snapshotpolicies,snapshotschedules,maintenances -A
```

**6. (Optional) leave or remove the `keep` annotation.** It is harmless to leave. It only stops Helm from ever deleting the CRDs, which is exactly what the 0.6.0 `crds/` directory already guarantees. To drop it:

```bash
for crd in $(kubectl get crd -o name | grep kopiur.home-operations.com); do
  kubectl annotate "$crd" helm.sh/resource-policy-
done
```

### Recovery — if you already upgraded

If you crossed to 0.6.0 without pinning the CRDs, the CRDs were pruned and re-installed, and your CRs went with them. The backup data in kopia is untouched, as the note above explains. You only need to re-create the Kubernetes objects. **GitOps users recover cleanly, because the CRs live in Git.**

**Flux.** Force a full reinstall of the release, then reconcile the sources that own your CRs. `--force --reset` re-runs `helm install`, which re-creates the CRDs from the chart's `crds/` directory:

```bash
# Re-create the CRDs by forcing a reinstall of the HelmRelease:
flux reconcile helmrelease kopiur -n kopiur-system --force --reset

# Re-apply the Kustomization that defines your Repository / ClusterRepository
# (substitute your own Kustomization name + namespace; may need running twice):
flux reconcile kustomization <repo-kustomization> -n <ns> --with-source

# Then, per app, re-apply the Kustomization that defines its Snapshot / SnapshotPolicy
# / Restore CRs:
flux reconcile kustomization <app> -n <app-namespace> --with-source
```

:::caution[Watch the finalizers]

Each `Snapshot` CR owns its kopia snapshot through a **finalizer**, so a deleted `Snapshot` sits in `Terminating` until the finalizer clears rather than vanishing immediately. You may have to reconcile the `HelmRelease` **more than once** while the finalizers settle. Track progress with `kubectl get snapshots -A` before assuming a reconcile is complete.

:::

**Argo.** Same idea: sync the CRD application first, where a `CreateReplace` sync policy re-creates the `crds/`-shipped CRDs, then sync the applications that own the CRs. See [GitOps with Kopiur](/gitops/) for the CRD sync-wave guidance.

**Helm CLI (no GitOps).** A `helm upgrade` will **not** re-create the CRDs, because Helm never touches `crds/` on upgrade. Re-create them by hand, then re-apply your CR manifests from wherever you keep them:

```bash
kubectl apply --server-side -f deploy/crds/
kubectl apply -f <your-repository-and-snapshot-manifests>
```

CRs that only ever existed in the cluster, and were never captured in a manifest, can't be restored as objects. But the underlying kopia snapshots are still in the repository, so you can re-adopt them with a discovered `Restore`. See the discovered-restore example in [Examples](/examples/).

## See also

- [Installing Kopiur → CRD lifecycle](/install/#crd-lifecycle): the steady-state
  `crds/`-directory behavior, and how to apply schema changes on later upgrades.
- [GitOps with Kopiur](/gitops/): CRD sync waves, `CreateReplace`, and the Flux/Argo
  reconcile model.
