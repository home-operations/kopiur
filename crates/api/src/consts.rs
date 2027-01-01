//! Well-known wire-contract strings: the finalizer, labels, annotations, and
//! condition types that form kopiur's public Kubernetes surface (ADR §4.5,
//! ADR-0005 §2/§14(c)).
//!
//! These live in `kopiur-api` — not the controller — because they are part of
//! the API contract itself: external tooling (the `kubectl kopiur` plugin,
//! GitOps health checks, user automation) must agree on them byte-for-byte
//! with the operator. Controller-internal reasons/actions/deadlines stay in
//! `kopiur-controller`'s own `consts` module.

/// The finalizer every `Snapshot` carries so the operator can run snapshot
/// cleanup before the CR is removed (ADR §4.5 / SKILL "Snapshot lifecycle =
/// CR lifecycle").
pub const SNAPSHOT_CLEANUP_FINALIZER: &str = "kopiur.home-operations.com/snapshot-cleanup";

/// The finalizer a populator `Restore` carries once it runs centrally
/// (`ClusterRepository.spec.execution.mode: Central`). Its prime PVCs and mover
/// Jobs then live in the operator namespace, where no owner reference can reach
/// them, so the operator deletes them before the `Restore` is removed.
pub const RESTORE_CENTRAL_CLEANUP_FINALIZER: &str =
    "kopiur.home-operations.com/central-restore-cleanup";

/// Label on every object a central populator `Restore` creates in the operator
/// namespace (its prime PVCs and mover Jobs), carrying the `Restore`'s UID. It
/// stands in for the owner reference those objects cannot have, and it is how
/// `kubectl kopiur logs restore` finds the mover Job there.
pub const CENTRAL_RESTORE_UID_LABEL: &str = "kopiur.home-operations.com/restore-uid";

/// Repo-offline escape hatch: when present, the finalizer is removed *without*
/// contacting the repository, the snapshot is recorded orphaned, and a
/// `SnapshotOrphaned` event is emitted (ADR §4.5).
pub const SKIP_SNAPSHOT_CLEANUP_ANNOTATION: &str =
    "kopiur.home-operations.com/skip-snapshot-cleanup";

/// Label mirroring a `Snapshot`'s origin (`scheduled`/`manual`/`discovered`).
pub const ORIGIN_LABEL: &str = "kopiur.home-operations.com/origin";
/// Label keying a discovered `Snapshot` to its kopia snapshot id (dedup, §2.1).
pub const SNAPSHOT_ID_LABEL: &str = "kopiur.home-operations.com/snapshot-id";
/// Label keying a discovered `Snapshot` to the owning Repository UID (dedup).
pub const REPOSITORY_UID_LABEL: &str = "kopiur.home-operations.com/repository-uid";
/// Label naming the `SnapshotPolicy` a `Snapshot` was produced from.
pub const CONFIG_LABEL: &str = "kopiur.home-operations.com/config";

/// Label naming the `SnapshotSchedule` that fired a scheduled `Snapshot`
/// (selector for a schedule's own children, distinct from [`CONFIG_LABEL`]
/// under `policySelector` fan-out).
pub const SCHEDULE_LABEL: &str = "kopiur.home-operations.com/schedule";

/// Label naming the `SnapshotReplication` CR that minted an
/// `origin: replicated` dest-side copy `Snapshot` — the selector a replication
/// run (and its pruning pass) uses to find its own copies. Stamped at CREATE,
/// alongside [`ORIGIN_LABEL`]/[`SNAPSHOT_ID_LABEL`]/[`REPOSITORY_UID_LABEL`].
/// Lives in `kopiur-api` because the CLI and user automation must agree on it
/// byte-for-byte. (Nothing stamps it yet — reserved by the shared-foundations
/// milestone of #368.)
pub const SNAPSHOT_REPLICATION_LABEL: &str = "kopiur.home-operations.com/snapshot-replication";

/// Annotation on a replicated copy `Snapshot` recording the FULL name of the
/// `SnapshotReplication` that created it.
///
/// [`SNAPSHOT_REPLICATION_LABEL`] carries
/// [`label_value`](crate::naming::label_value) of that name, which is bounded
/// to 63 characters and therefore not unique: a replication with a long name
/// and a second one whose name IS the first's bounded label value stamp the
/// same label. The pruning pass deletes copies, so it selects by the label and
/// then keeps only the rows whose annotation names it. An annotation rather
/// than a label because a name can exceed a label value's length.
pub const SNAPSHOT_REPLICATION_NAME_ANNOTATION: &str =
    "kopiur.home-operations.com/snapshot-replication-name";

/// Label tying a blob-replication mover Job back to its owning
/// `RepositoryReplication` — the single-flight selector the controller uses,
/// and the selector `kubectl kopiur replication run` prints when a requested
/// run fails and the user needs the Job's logs. Lives here, next to
/// [`SNAPSHOT_REPLICATION_LABEL`], because the controller and the CLI must
/// agree on it byte-for-byte; a copy in either would drift silently.
pub const REPLICATION_LABEL: &str = "kopiur.home-operations.com/replication";

/// Label naming the shared CSI `VolumeGroupSnapshot` a fanned-out `Snapshot`
/// stages from — carried by BOTH the member `Snapshot` CRs and the
/// `VolumeGroupSnapshot` object itself.
///
/// This is the group's only join key, which makes it load-bearing rather than
/// decorative. The `VolumeGroupSnapshot` deliberately has **no**
/// ownerReferences (see `io::group_staging`): every candidate owner is either
/// absent for a manual run, long-lived enough that GC never fires, or — for a
/// "leader" member — liable to be pruned while siblings are still restoring
/// from the group's member snapshots. So one label selector answers both "who
/// are my siblings" and "does any live member still need this group", and the
/// reaper fails CLOSED when that read fails.
///
/// Lives in `kopiur-api`, not `kopiur-controller`, because the CLI (to filter a
/// fan-out) and the webhook (to stamp it on a hand-applied member) both need it
/// and neither can depend on the controller crate.
pub const GROUP_LABEL: &str = "kopiur.home-operations.com/group";

/// Label naming the operation a mover `Job` performs, for Jobs whose owning CR
/// doesn't record the Job name in status (e.g. `Restore`). Values:
/// [`OP_RESTORE`], [`OP_RESTORE_TARGET`].
pub const OP_LABEL: &str = "kopiur.home-operations.com/op";
/// [`OP_LABEL`] value for a `Restore`'s mover Job.
pub const OP_RESTORE: &str = "restore";
/// [`OP_LABEL`] value for a `Restore`'s operator-created target PVC.
pub const OP_RESTORE_TARGET: &str = "restore-target";

/// Label marking a mover `Job` as an interactive data-plane *session* pod
/// (spawned by `kubectl kopiur browse`/`ls`/`cat`/`download`, not by the
/// operator). Value: [`SESSION_BROWSE`]. Wire-visible: the CLI finds (and
/// reuses) a warm session by this selector, and `session end` deletes by it.
pub const SESSION_LABEL: &str = "kopiur.home-operations.com/session";
/// [`SESSION_LABEL`] value for a read-only browse session.
pub const SESSION_BROWSE: &str = "browse";
/// Label keying a session `Job` to the repository it holds open, as
/// `<kind>-<name>` (e.g. `Repository-nas`). One warm session per repository:
/// the CLI selects on this so two snapshots in the same repository share a pod.
pub const SESSION_REPO_LABEL: &str = "kopiur.home-operations.com/session-repo";
/// Label on a browse session `Job` that loads copies of credential Secrets
/// living in another namespace, which the operator writes for it. The
/// operator watches only Jobs carrying it, with [`SESSION_CREDS_PROJECTED`].
pub const SESSION_CREDS_LABEL: &str = "kopiur.home-operations.com/session-creds";
/// [`SESSION_CREDS_LABEL`] value: the session's credentials are projected.
pub const SESSION_CREDS_PROJECTED: &str = "projected";
/// Annotation naming the `Snapshot` (in the Job's own namespace) a browse
/// session was started for. The operator re-checks that snapshot's pinned
/// `credentialProjection` before copying anything, so a Job alone, without a
/// snapshot that opted in, never gets credentials.
pub const SESSION_SNAPSHOT_ANNOTATION: &str = "kopiur.home-operations.com/session-snapshot";
/// Annotation the operator writes on a projected browse session `Job` when it
/// will not copy the credentials, holding why and what to change; removed once
/// the copy is written. The person browsing can read a Job but not its Events,
/// so this is how the session's wait learns of a refusal and says so at once.
pub const SESSION_CREDS_REFUSED_ANNOTATION: &str =
    "kopiur.home-operations.com/session-creds-refused";
/// How often the operator re-checks a browse session it refused, in seconds.
/// Shared so a session reused after someone fixed a gate knows how long a
/// refusal still on the Job may be stale.
pub const SESSION_CREDS_RECHECK_SECS: u64 = 15;

/// Annotation requesting an out-of-band `Maintenance` run NOW (Flux-style
/// reconcile trigger). Value: an RFC3339 timestamp; a NEW timestamp requests a
/// new run (re-applying the same value is a no-op once handled). Usable from
/// bare `kubectl annotate` or `kubectl kopiur maintenance run`.
pub const RUN_REQUESTED_ANNOTATION: &str = "kopiur.home-operations.com/run-requested";
/// Companion annotation selecting the run kind: `quick` (default) or `full`
/// (see `kopiur_api::maintenance::ManualRunMode`).
pub const RUN_MODE_ANNOTATION: &str = "kopiur.home-operations.com/run-mode";

/// Acknowledges an intentional identity-affecting change on UPDATE. Two surfaces
/// share it:
/// - a `SnapshotPolicy`'s own resolved kopia identity (`username@hostname`, or a
///   source's path) — see `IdentityError::IdentityWouldFork`;
/// - a `Repository`/`ClusterRepository`'s `identityDefaults` (`cluster`,
///   `hostnameExpr`, `usernameExpr`), which every consumer policy relying on
///   those defaults re-resolves against on its next reconcile/backup — see
///   `IdentityError::RepositoryIdentityWouldFork`.
///
/// Without it, the webhook **rejects** the edit when it would re-identify
/// (a) policy/(consumer policies) with existing snapshot history, because new
/// snapshots land under a new kopia source: restore/verify/`fromPolicy` resolve
/// the new identity (old history is reachable only via
/// `Restore.spec.source.identity`), while old- and new-lineage `Snapshot` CRs
/// keep competing in the policy's one GFS retention timeline. Any
/// **non-empty** value acknowledges the re-identification for that admission
/// (presence-only, mirroring [`SKIP_SNAPSHOT_CLEANUP_ANNOTATION`]; a specific
/// value isn't required because an edit can change more than one identity
/// component at once, and the operator-resolved string is not something the
/// author can pre-compute). Lives here because the operator and any GitOps/user
/// automation must agree on it byte-for-byte.
pub const ALLOW_IDENTITY_CHANGE_ANNOTATION: &str =
    "kopiur.home-operations.com/allow-identity-change";

/// Marks a `Snapshot` the OPERATOR is deleting as part of its own lifecycle,
/// stamped immediately before the delete call. Values: `PrunedBy` annotation
/// values (`retention`, `failed-history`, `policy-cascade`,
/// `replication-retention`, `replaced-run`, `replication-missing-copy`). The
/// Snapshot finalizer uses it to
/// distinguish Kopiur's own prunes from external deletions (GC cascades,
/// kubectl, third-party controllers); external destructive deletions are
/// subject to the schedule-cascade guard and the mass-deletion breaker,
/// operator prunes are not. Any unrecognized value is treated as EXTERNAL
/// (fail-safe). Wire-visible: users and tooling may read it on terminating CRs.
pub const PRUNED_BY_ANNOTATION: &str = "kopiur.home-operations.com/pruned-by";

/// Acknowledges a mass-deletion wave on a `Repository`/`ClusterRepository`.
/// Value: an RFC3339 timestamp. A HELD external deletion is released iff its
/// Snapshot's `metadata.deletionTimestamp` <= this value — "I approve what is
/// pending NOW". Deliberately VALUED (unlike the presence-only
/// allow-identity-change ack, consumed at a single admission instant): this
/// annotation is read continuously by the controller, so a presence-only ack
/// left behind (or committed to Git) would disarm the breaker forever. With
/// the timestamp, a stale ack is inert against any LATER wave, nothing ever
/// needs to remove it, and the operator never edits user metadata. The
/// controller clamps the effective value to <= its own now (clock-skew guard);
/// an unparseable value is ignored (Warning event on the repository).
pub const ALLOW_MASS_DELETION_ANNOTATION: &str = "kopiur.home-operations.com/allow-mass-deletion";

/// Acknowledges a deliberate RE-INITIALIZATION of a `Repository`/`ClusterRepository`
/// whose backend was wiped: kopiur refuses to auto-create a fresh kopia repository
/// over a once-`Ready` one (the pinned `status.uniqueId`), and this annotation is
/// the human "yes, I know the history is gone — make a new one".
///
/// Value: the repository's CURRENT `status.uniqueId`, verbatim. Honored only while
/// it equals that pin, which is what makes it **self-expiring**: the moment the
/// re-initialize succeeds a NEW unique id is minted, the annotation no longer
/// matches, and the ack is inert — so a copy left behind in a GitOps manifest can
/// never authorize a second wipe. Contrast with
/// [`ALLOW_MASS_DELETION_ANNOTATION`] (an RFC3339 timestamp, compared against each
/// pending deletion) and with [`ALLOW_IDENTITY_CHANGE_ANNOTATION`] (presence-only,
/// consumed at a single admission instant): this one is read continuously by the
/// controller, so it needs a value that goes stale on its own. kopiur never writes
/// or removes it — there is no "honored" stamp to keep in sync.
///
/// A value that is present but does NOT match the pin is ignored (fail-safe) and
/// raises one Warning event naming the expected value.
pub const ALLOW_REINITIALIZE_ANNOTATION: &str = "kopiur.home-operations.com/allow-reinitialize";

/// Acknowledges that a new `spec.backend.kopiaServer.url` reaches the SAME kopia
/// repository as the old one. Value: the new URL. kopia servers do not reveal
/// which repository they hold, so without it a changed URL is refused on a
/// repository that has already connected.
///
/// Like [`ALLOW_REINITIALIZE_ANNOTATION`] it expires on its own: it names one
/// URL, so a copy left in a GitOps manifest cannot approve a later change. kopiur
/// never writes or removes it.
pub const ALLOW_SERVER_URL_CHANGE_ANNOTATION: &str =
    "kopiur.home-operations.com/allow-server-url-change";

/// Annotation stamped on a `Repository`/`ClusterRepository` (writer: the policy
/// reconciler, M6) to REQUEST an on-demand catalog scan — e.g. after adopting a
/// delete-then-recreated repository, so its discovered snapshots materialize
/// immediately instead of waiting for the next spec change or (opt-in) periodic
/// refresh. The RFC3339 timestamp VALUE is an opaque token: honored once via
/// `status.catalog.scanRequestHonored` (equality, never a `lastRefreshAt`
/// comparison), and rate-limited via `status.catalog.scanRequestAttemptAt` so a
/// pending token against an unreachable backend cannot recreate bootstrap Jobs on
/// every reconcile.
pub const CATALOG_SCAN_REQUESTED_ANNOTATION: &str =
    "kopiur.home-operations.com/catalog-scan-requested-at";

/// Annotation a user stamps on a `SnapshotPolicy` to REQUEST that its persistent
/// mover-cache PVCs are deleted, so the next run creates them again (at a
/// smaller `capacity`, on another StorageClass, or to drop a damaged cache).
/// It exists because a policy whose movers run in the operator namespace
/// (`execution.mode: Central`) keeps its cache PVC there, where its author
/// cannot delete it. The VALUE is an opaque token (a timestamp by convention):
/// honored once via `status.cache.resetRequestHonored` (equality). The cache is
/// rebuilt; no backup data is lost.
pub const CACHE_RESET_REQUESTED_ANNOTATION: &str =
    "kopiur.home-operations.com/cache-reset-requested-at";

/// Annotation stamped on every `Snapshot` a `SnapshotSchedule` creates: the
/// RFC3339 slot instant it fired for. Groups a firing's fan-out children so
/// the schedule can tell when a whole firing has finished and how it turned
/// out (`status.lastCompletedRun`). Children created before this annotation
/// existed fall back to the slot encoded in their deterministic name.
pub const SLOT_ANNOTATION: &str = "kopiur.home-operations.com/slot";

/// Annotation stamped on every `Snapshot` a `SnapshotPolicy`'s
/// `spec.trigger.manual` token creates: the run's hash
/// (`status.trigger.hash`, 64 lowercase hex characters). Ties each child to
/// the request that created it (the token itself is free-form and may not fit
/// a label or a name), so re-applying a token never creates its children
/// twice, and a token value used again later never reuses an earlier run's.
pub const TRIGGER_TOKEN_ANNOTATION: &str = "kopiur.home-operations.com/trigger-token";

/// The maximum length of a `spec.trigger.manual` token, in BYTES (UTF-8) — the
/// DNS-subdomain bound, long enough for any image reference tag or release
/// string. Enforced at admission and defensively by the controller.
pub const MAX_TRIGGER_TOKEN_BYTES: usize = 253;

/// The API version string for kopiur CRDs (used in mover `TargetRef`s and
/// `kubectl -o name`-style output).
pub const API_VERSION: &str = "kopiur.home-operations.com/v1alpha1";

/// Pod label opting a mover pod into the **azure-workload-identity** mutating
/// webhook: pods carrying `azure.workload.identity/use: "true"` and running as
/// a federated `ServiceAccount` get `AZURE_TENANT_ID`/`AZURE_CLIENT_ID`/
/// `AZURE_FEDERATED_TOKEN_FILE` (and the projected token volume) injected —
/// exactly the env kopia's azure backend binds its credential flags to. Stamped
/// by the operator (and the CLI's browse sessions) on every mover pod for a
/// repository whose azure backend uses `auth.workloadIdentity`. Lives here
/// because the operator and `kubectl kopiur` must agree on it byte-for-byte.
pub const AZURE_WORKLOAD_IDENTITY_LABEL: &str = "azure.workload.identity/use";
/// The [`AZURE_WORKLOAD_IDENTITY_LABEL`] value opting the pod in.
pub const AZURE_WORKLOAD_IDENTITY_LABEL_VALUE: &str = "true";

/// The standard `app.kubernetes.io/managed-by` label key. Stamped on **every**
/// operator-created object (mover Jobs, work-spec ConfigMaps, cache PVC, minted
/// mover SA/RoleBinding, projected credential Secret, CSI VolumeSnapshots) so
/// Argo/Flux recognize them as controller-owned and neither prune nor report them
/// `OutOfSync` (ADR-0005 §14(c)).
pub const MANAGED_BY_LABEL: &str = "app.kubernetes.io/managed-by";
/// The [`MANAGED_BY_LABEL`] value identifying kopiur-managed objects.
pub const MANAGED_BY_VALUE: &str = "kopiur";

/// Pool-membership label stamped on every mover `Job` that counts toward its
/// repository's `spec.concurrency.maxConcurrentJobs`: backup, restore, and the
/// SOURCE side of a `RepositoryReplication`/`SnapshotReplication`. One selector
/// therefore counts a repository's whole in-flight pool.
///
/// The value is `kopiur_controller::naming::repo_label` over the repository's
/// **normalized** ref — `<=40-char name prefix>-<hash8>`, the same value the
/// batch-delete single-flight label `kopiur.home-operations.com/delete-repo`
/// carries. Deliberately NOT the
/// `<kind>-<name>` shape of [`SESSION_REPO_LABEL`]: that spelling cannot
/// distinguish two `Repository`s of the same name in different namespaces, and
/// merging their pools would silently halve each one's cap. The hash is over
/// `repository:{ns}/{name}` / `clusterrepository:{name}`, so namespace and kind
/// both discriminate.
///
/// Maintenance, verification, pin, snapshot-delete batch, bootstrap/discovery and
/// browse-session Jobs deliberately do NOT carry it — they are operator-driven
/// housekeeping (or an interactive session), excluded from the pool so a
/// saturated backup queue can never starve them.
pub const REPO_POOL_LABEL: &str = "kopiur.home-operations.com/repo-pool";

/// Verify-pool membership label stamped on every verification mover `Job`, so
/// one selector counts a repository's in-flight verifies for
/// `spec.concurrency.maxConcurrentVerifyJobs` (issue #892) across every policy,
/// namespace and execution site.
///
/// The value is `kopiur_controller::naming::repo_label` over the repository's
/// **normalized** ref, passed through [`crate::naming::capped_name`] — the same
/// repository identity [`REPO_POOL_LABEL`] carries, for the same reason (a
/// namespace-blind spelling would merge two same-named repositories' caps).
/// A separate key, not [`REPO_POOL_LABEL`]: verification is excluded from the
/// mover pool, and sharing the key would let verifies occupy backup slots.
///
/// Verify Jobs minted by an operator that predates this label carry no value
/// and are not counted, so an upgrade can briefly over-admit once.
pub const VERIFY_POOL_LABEL: &str = "kopiur.home-operations.com/verify-pool";

mod conditions;
mod defaults;
mod gate_conditions;

pub use conditions::*;
pub use defaults::*;
pub use gate_conditions::*;

#[cfg(test)]
mod tests;
