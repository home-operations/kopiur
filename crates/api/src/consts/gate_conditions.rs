//! Structural-gate condition types and reasons: what the reconcilers stamp when
//! work is blocked on something only a human can change.

#[cfg(doc)]
use super::ALLOW_MASS_DELETION_ANNOTATION;

// --- Structural-gate conditions/reasons (shared with `kubectl kopiur doctor`) -
//
// These are the condition `type`/`reason` pairs the reconcilers stamp when work
// is BLOCKED on something only a human can change (a namespace opt-in, a Secret,
// an acknowledgement annotation). They live here — not in `kopiur-controller` —
// because the CLI's `doctor` must recognize them byte-for-byte; the typed
// registry in [`crate::gates`] is the shared enumeration built from them, and
// the controller re-exports each name so its call sites are unchanged.

/// Namespace annotation a cluster admin sets to allow elevated (root/privileged)
/// movers in that namespace (ADR §4.11/§G16). Without it, a `SnapshotPolicy` whose
/// `spec.mover` requests privilege is refused — a tenant could otherwise reuse the
/// minted mover ServiceAccount at that privilege. Mirrors VolSync's
/// `volsync.backube/privileged-movers`.
pub const PRIVILEGED_MOVERS_ANNOTATION: &str = "kopiur.home-operations.com/privileged-movers";
/// Namespace annotation a cluster admin sets to allow `stream` backup sources in
/// that namespace.
///
/// Separate from [`PRIVILEGED_MOVERS_ANNOTATION`] because it gates a different
/// capability: not an elevated container, but `pods/exec` — the ability to run
/// commands inside OTHER pods in the namespace. Kubernetes separates that verb from
/// ordinary write access deliberately, and without this gate anyone who can create a
/// `SnapshotPolicy` in a namespace would effectively acquire it.
pub const STREAM_EXEC_ANNOTATION: &str = "kopiur.home-operations.com/stream-exec-movers";
/// `Snapshot`/`Restore` condition surfaced when a privileged mover is requested in a
/// namespace that has not opted in — `False` carries the actionable message.
pub const MOVER_PERMITTED_CONDITION: &str = "MoverPermitted";
/// `reason`/Event reason for [`MOVER_PERMITTED_CONDITION`] = `False`.
pub const PRIVILEGED_MOVER_NOT_PERMITTED_REASON: &str = "PrivilegedMoverNotPermitted";

/// `reason`/Event reason for [`MOVER_PERMITTED_CONDITION`] = `False` when a
/// `stream` source is used in a namespace that has not opted in to
/// [`STREAM_EXEC_ANNOTATION`].
pub const STREAM_EXEC_NOT_PERMITTED_REASON: &str = "StreamExecNotPermitted";

/// `SnapshotSchedule` condition recording whether the schedule is able to fire
/// its next slot. Set `False` (with [`BLOCKED_ON_UNREADABLE_RUN_REASON`]) when
/// the concurrency gate is held by a `Snapshot` whose `status.phase` this build
/// cannot interpret.
pub const SCHEDULE_RUNNABLE_CONDITION: &str = "ScheduleRunnable";
/// `reason`/Event reason for [`SCHEDULE_RUNNABLE_CONDITION`] = `False`: a
/// previous run of this schedule sits at a phase string written by a NEWER
/// kopiur, so this build can never observe it reach a terminal phase. Under the
/// default `concurrencyPolicy: Forbid` that stops the schedule permanently, and
/// nothing about the `SnapshotSchedule` itself would otherwise say so — the
/// silent-wedge shape of #359, one kind removed.
pub const BLOCKED_ON_UNREADABLE_RUN_REASON: &str = "BlockedOnUnreadableRun";

/// `Snapshot` condition recording whether its repository accepts writes (§11). Set
/// `False` (with [`REPOSITORY_READ_ONLY_REASON`]) when a backup is refused because
/// the repository is `mode: ReadOnly`.
pub const REPOSITORY_WRITABLE_CONDITION: &str = "RepositoryWritable";
/// `reason`/Event reason when a backup or maintenance is refused on a `ReadOnly`
/// repository (ADR-0005 §11).
pub const REPOSITORY_READ_ONLY_REASON: &str = "RepositoryReadOnly";

/// `Snapshot`/`Restore` condition surfaced when the mover Job's credential Secret is
/// absent from the workload namespace — `False` carries the actionable message
/// (which Secret, which namespace, why, and how to fix). ADR §4.12.
pub const CREDENTIALS_AVAILABLE_CONDITION: &str = "CredentialsAvailable";
/// `reason`/Event reason for [`CREDENTIALS_AVAILABLE_CONDITION`] = `False`.
pub const MISSING_CREDENTIALS_REASON: &str = "MissingCredentialsSecret";
/// `reason`/Event reason for [`CREDENTIALS_AVAILABLE_CONDITION`] = `False` when
/// the missing dependency is the **workload-identity ServiceAccount** the
/// backend's `auth.workloadIdentity` names (the user creates it; kopiur never
/// does — its cloud annotations are the user's federation contract).
pub const MISSING_SERVICE_ACCOUNT_REASON: &str = "MissingServiceAccount";
/// `reason`/Event reason for [`CREDENTIALS_AVAILABLE_CONDITION`] = `False` when
/// the missing dependency is the backend's `tls.caBundleRef` **ConfigMap** (or
/// its key): the PEM CA bundle the mover needs to verify a private-CA S3
/// endpoint. The user creates it; a ConfigMap that never appears never
/// self-heals, so this is a structural gate
/// ([`crate::gates::MISSING_CA_BUNDLE_GATE`]), not just a transient retry.
pub const MISSING_CA_BUNDLE_REASON: &str = "MissingCaBundle";
/// Default key within a `tls.caBundleRef` ConfigMap when `key` is unset — the
/// conventional filename cert-manager and trust-manager emit CA bundles under.
/// Lives here (not in the controller) because the kubectl-plugin resolves the
/// same reference client-side and must agree on the default (centralize-config).
pub const DEFAULT_CA_BUNDLE_KEY: &str = "ca.crt";

/// `SnapshotPolicy` condition recording whether every repository the policy
/// targets is `Ready`. Set `False` (with [`REPOSITORY_NOT_READY_REASON`]) when
/// at least one referenced `Repository`/`ClusterRepository` is not `Ready`:
/// backups, retention, adoption and verification against the not-ready
/// subset are deferred (the ready subset keeps processing), and nothing about
/// the policy's phase-less surface would otherwise say so — the silent-wedge
/// shape of #359 for the recipe kind. Structural
/// ([`crate::gates::POLICY_REPOSITORY_NOT_READY_GATE`]): a repository that
/// never recovers never self-heals this condition.
pub const REPOSITORIES_READY_CONDITION: &str = "RepositoriesReady";
/// `reason` for [`REPOSITORIES_READY_CONDITION`] = `False` — the same string
/// the `Snapshot` reconciler stamps on a child parked behind a not-Ready
/// repository (one string, both surfaces; the controller re-exports it).
pub const REPOSITORY_NOT_READY_REASON: &str = "RepositoryNotReady";
/// A restore (or one populator claim) whose mover could not reach the
/// repository is waiting to run again (#813).
pub const AWAITING_REPOSITORY_RETRY_REASON: &str = "AwaitingRepositoryRetry";
/// A restore (or one populator claim) gave up retrying after a repository
/// outage: `repositoryRetry.maxAttempts` or `.within` was reached (#813).
pub const REPOSITORY_RETRIES_EXHAUSTED_REASON: &str = "RepositoryRetriesExhausted";

/// `reason` stamped on work held because its `Repository`/`ClusterRepository`
/// has `spec.suspend: true` (#689): a `Snapshot`/`Restore` parked `Pending`, a
/// `Maintenance`/`RepositoryReplication`/`SnapshotReplication` waiting, a
/// `SnapshotPolicy` whose every repository is suspended. Distinct from
/// [`REPOSITORY_NOT_READY_REASON`] on purpose: a suspended repository is a
/// deliberate pause (its `status.phase` can still read `Ready`), not a fault,
/// and the fix is "unsuspend", not "repair the backend". Held work resumes on
/// its own once the repository is unsuspended.
pub const REPOSITORY_SUSPENDED_REASON: &str = "RepositorySuspended";

/// `SnapshotSchedule` condition recording whether a fired slot minted its full
/// members × repositories fan-out. `True` (with [`FANOUT_TOO_LARGE_REASON`])
/// = the cross-product exceeded the fan-out cap and the slot was SKIPPED — and
/// it will keep skipping every slot until the selector is narrowed or the
/// repository list shrunk, which is squarely "needs a human". Structural
/// ([`crate::gates::SCHEDULE_FANOUT_CAPPED_GATE`], promoted here by the #368
/// M10 gates/doctor checklist from a controller-internal condition).
pub const SCHEDULE_FANOUT_CAPPED_CONDITION: &str = "FanoutCapped";
/// `reason` for [`SCHEDULE_FANOUT_CAPPED_CONDITION`] = `True`.
pub const FANOUT_TOO_LARGE_REASON: &str = "FanoutTooLarge";

/// `Snapshot` condition recording whether the backup's DIRECT source PVC
/// (`spec.sources[].pvc`) exists. Set `False` (with
/// [`SOURCE_PVC_MISSING_REASON`]) when the PVC named by the recipe is absent
/// at launch time: the backup parks (`phase: Pending`) and, after the
/// controller's deadline, fails terminally — a PVC that never reappears never
/// self-heals, the silent-wedge shape of #359. Structural
/// ([`crate::gates::SOURCE_PVC_MISSING_GATE`]); only the direct source PVC
/// earns this gate — a vanished operator-staged claim is a restage race and
/// stays a transient retry.
pub const SOURCE_PVC_AVAILABLE_CONDITION: &str = "SourcePvcAvailable";
/// `reason`/Event reason for [`SOURCE_PVC_AVAILABLE_CONDITION`] = `False`.
pub const SOURCE_PVC_MISSING_REASON: &str = "SourcePvcMissing";

/// `Snapshot`/`Restore` condition recording whether the mover's securityContext
/// could be RESOLVED at all — the hold, as opposed to the advisory
/// `SecurityContextInherited` report of what inheritance achieved on a run that
/// still went ahead.
///
/// Set `False` (with [`INHERIT_SOURCE_MISSING_REASON`]) when
/// `mover.inheritSecurityContextFrom` names a live-pod source that resolved
/// NOTHING — no pod matched the selector, the named container is absent, or the
/// matched pod sets neither a container nor a pod-level context — AND the recipe
/// pins no fallback identity. The run parks at `phase: Pending` on the slow
/// structural cadence rather than being backed up (or restored) as the wrong UID.
///
/// Deliberately its OWN condition rather than a reason on
/// `SecurityContextInherited`: that condition is advisory and carries five
/// unregistered reasons, and registering one of them would make
/// `kubectl kopiur doctor` classify the other four as "the operator is newer than
/// the plugin" (its `first_gate` reports a registered condition+status whose
/// reason matches no row as UNREGISTERED). A separate condition keeps the hold
/// visible to `doctor` and the advisory report advisory.
/// Structural ([`crate::gates::INHERIT_SOURCE_MISSING_GATE`]).
pub const SECURITY_CONTEXT_RESOLVED_CONDITION: &str = "SecurityContextResolved";
/// `reason`/Event reason for [`SECURITY_CONTEXT_RESOLVED_CONDITION`] = `False`:
/// a live-pod `mover.inheritSecurityContextFrom` resolved no securityContext and
/// the recipe pins no fallback `runAsUser` to proceed on. Clears when the
/// workload comes up, the selector is corrected, or an explicit
/// `mover.securityContext.runAsUser` is set.
pub const INHERIT_SOURCE_MISSING_REASON: &str = "InheritSourceMissing";
/// `reason` for [`SECURITY_CONTEXT_RESOLVED_CONDITION`] = `True`: the hold above
/// has CLEARED — the workload came back, the selector was corrected, or an
/// explicit `runAsUser` was pinned — and the run is proceeding.
///
/// Written only when a non-`True` condition is already standing, so a run that
/// was never held stays byte-identical and cannot hot-loop. Healing matters as
/// much as holding: `kubectl kopiur doctor` suppresses a stale gate only on a
/// TERMINAL phase, so a `Running` Snapshot still carrying the `False` would be
/// reported as "blocked … will wait forever" for the whole mover run — the exact
/// inverse of the false diagnosis this condition exists to prevent.
/// [`crate::gates::StructuralGate::trips`] requires the blocked status, so a
/// `True` matches no row and can never be read as an unregistered trip.
pub const INHERIT_SOURCE_RESOLVED_REASON: &str = "InheritSourceResolved";

/// Condition recording whether this run holds a slot in its repository's
/// mover-Job pool (`spec.concurrency.maxConcurrentJobs`). `False` with
/// [`WAITING_FOR_SLOT_REASON`] means the run is parked at `phase: Pending`
/// because the pool is full; `True` with [`SLOT_ACQUIRED_REASON`] means it was
/// admitted and its Job launched.
///
/// **Written by exactly three kinds — `Snapshot`, `RepositoryReplication` and
/// `SnapshotReplication` — and each carries BOTH arms.** Those are the run kinds
/// the gate can hold, so each can be parked at `False` and later healed to
/// `True`.
///
/// **A `Restore` never carries this condition at all**, in either arm. A restore
/// is a recovery in progress, so it is ALWAYS admitted — holding one behind a
/// queue of routine backups is exactly backwards. Its mover Job is still
/// labelled into the pool and still COUNTS against the cap (so a restore
/// displaces backups rather than adding to them), but the restore reconciler
/// never consults the gate and writes no slot condition of its own.
///
/// **Deliberately NOT a [`crate::gates::StructuralGate`].** The registry's
/// contract (see the `gates` module doc) is "blocked on something only a human
/// can change" — a park that never self-heals. This one always does: the pool
/// drains as in-flight Jobs finish, and the parked run is admitted on a later
/// pass with no human action at all. Registering it would make `kubectl kopiur
/// doctor` report a wedge every time a busy repository is merely doing its job,
/// which is the exact inverse of the false-green defect the registry exists to
/// prevent. A pool that never drains is a *stuck Job* problem, and doctor's
/// existing stuck/failure checks are what surface that.
pub const REPOSITORY_SLOT_AVAILABLE_CONDITION: &str = "RepositorySlotAvailable";
/// `reason` for [`REPOSITORY_SLOT_AVAILABLE_CONDITION`] = `False`: the
/// repository's mover-Job pool is at its cap and this run is queued behind it.
pub const WAITING_FOR_SLOT_REASON: &str = "WaitingForSlot";
/// `reason` for [`REPOSITORY_SLOT_AVAILABLE_CONDITION`] = `True`: this run holds
/// a slot in the repository's mover-Job pool (or the pool is uncapped).
pub const SLOT_ACQUIRED_REASON: &str = "SlotAcquired";

/// `SnapshotPolicy` condition recording that at least one of the policy's due
/// verifications is queued behind its repository's verify cap
/// (`spec.concurrency.maxConcurrentVerifyJobs`, issue #892). `True` with
/// [`WAITING_FOR_VERIFY_SLOT_REASON`] while a due verify waits; healed to
/// `False` once nothing waits, with [`VERIFY_SLOT_ACQUIRED_REASON`] when a
/// verify was admitted or [`NOT_WAITING_FOR_VERIFY_SLOT_REASON`] otherwise. A
/// policy that has never been held never grows the condition.
///
/// **A separate condition, not a reason on `Verified`.** `Verified` is written
/// by the verify mover when its run finishes, and the controller writing the
/// same condition would race it: a queued-reason write could land just after a
/// mover's `VerificationSucceeded` and hide the result.
///
/// **Deliberately NOT a [`crate::gates::StructuralGate`]**, for the reason
/// [`REPOSITORY_SLOT_AVAILABLE_CONDITION`] is not: the queue drains on its own
/// as running verifies finish, with no human action.
pub const VERIFICATION_QUEUED_CONDITION: &str = "VerificationQueued";
/// `reason` for [`VERIFICATION_QUEUED_CONDITION`] = `True`: a due verify is
/// waiting for a free slot under the repository's verify cap.
pub const WAITING_FOR_VERIFY_SLOT_REASON: &str = "WaitingForVerifySlot";
/// `reason` for [`VERIFICATION_QUEUED_CONDITION`] = `False` when the policy
/// stopped waiting because a verify of it was admitted (its Job was created).
pub const VERIFY_SLOT_ACQUIRED_REASON: &str = "VerifySlotAcquired";
/// `reason` for [`VERIFICATION_QUEUED_CONDITION`] = `False` when the policy
/// stopped waiting for any OTHER reason: its verification was removed or is no
/// longer due, the policy is suspended, or none of its repositories is ready.
/// Deliberately distinct from [`VERIFY_SLOT_ACQUIRED_REASON`], which would
/// claim a verify started when none did.
pub const NOT_WAITING_FOR_VERIFY_SLOT_REASON: &str = "NotWaitingForVerifySlot";

/// `SnapshotSchedule` condition recording that `concurrencyPolicy: Replace` is
/// holding a due slot because the run it would replace is itself parked behind
/// its repository's mover-Job concurrency cap
/// ([`REPOSITORY_SLOT_AVAILABLE_CONDITION`] = `False`). Cancelling a queued run
/// frees no capacity and the replacement would re-queue behind it, so `Replace`
/// degrades to `Forbid`-like waiting until the pool drains.
///
/// Deliberately **not** a registered structural gate
/// ([`crate::gates::STRUCTURAL_GATES`]): unlike `ScheduleRunnable=False`, this
/// state needs no human — it clears by itself the moment a slot frees up. It
/// exists so the wait is visible in `status` and so the accompanying Normal
/// event fires once on entering the hold rather than on every requeue.
pub const SCHEDULE_REPLACEMENT_HELD_CONDITION: &str = "ReplacementHeld";
/// `reason`/Event reason for [`SCHEDULE_REPLACEMENT_HELD_CONDITION`] = `True`.
pub const WAITING_FOR_REPOSITORY_SLOT_REASON: &str = "WaitingForRepositorySlot";
/// `reason` for [`SCHEDULE_REPLACEMENT_HELD_CONDITION`] = `False` (not held).
pub const REPLACEMENT_NOT_HELD_REASON: &str = "ReplacementNotHeld";

/// `SnapshotSchedule` condition recording that `concurrencyPolicy: Forbid` (or
/// `Replace`) is holding a due slot because a run this schedule did NOT start —
/// a manual `kubectl kopiur snapshot now`, another schedule's run, or a
/// hand-written `Snapshot` — is still in flight for one of the slot's target
/// policies (#584). The slot fires once that run finishes; `Replace` never
/// cancels a run it does not own.
///
/// Deliberately **not** a registered structural gate: it needs no human and
/// clears on its own. It exists so the wait is visible in `status`, and so the
/// accompanying Normal event fires once on entering the hold.
pub const SCHEDULE_HELD_BY_OTHER_RUN_CONDITION: &str = "HeldByOtherRun";
/// `reason`/Event reason for [`SCHEDULE_HELD_BY_OTHER_RUN_CONDITION`] = `True`.
pub const OTHER_RUN_ACTIVE_REASON: &str = "OtherRunActive";
/// `reason` for [`SCHEDULE_HELD_BY_OTHER_RUN_CONDITION`] = `False` (not held).
pub const NO_OTHER_RUN_ACTIVE_REASON: &str = "NoOtherRunActive";

/// `Restore` condition recording whether the object this restore's repository
/// is DERIVED from exists. Set `False` (with
/// [`RESTORE_REFERENT_MISSING_REASON`]) when the readiness gate cannot even
/// look up the repository because a referent is absent: the explicit
/// `spec.repository` object itself, or the `source.fromPolicy` `SnapshotPolicy`
/// the repository ref is read from (issue #393).
///
/// Its own condition rather than the `Ready` one: the registry's coarse
/// [`crate::gates::StructuralGate::trips`] filter keys on condition+polarity,
/// so registering a `Ready=False` row would make every unrelated `Ready=False`
/// reason on a `Snapshot`/`Restore` read as an unknown gate from a newer
/// operator. Only this gate ever writes this condition, so it cannot misfire.
///
/// Structural ([`crate::gates::RESTORE_REFERENT_MISSING_GATE`]): a referent
/// that is never created never self-heals, and while it is missing the restore
/// sits at `phase: Pending` with its `policy.waitTimeout` window deliberately
/// NOT started — the phase-invisible park shape of #359.
pub const RESTORE_REFERENT_AVAILABLE_CONDITION: &str = "ReferentAvailable";
/// `reason`/Event reason for [`RESTORE_REFERENT_AVAILABLE_CONDITION`] =
/// `False`. Distinct from [`REPOSITORY_NOT_READY_REASON`] on purpose: that one
/// means "the repository object exists and its backend is unreachable", which
/// would be a lie for a `SnapshotPolicy` that was never applied.
pub const RESTORE_REFERENT_MISSING_REASON: &str = "RestoreReferentMissing";
/// `reason` for [`RESTORE_REFERENT_AVAILABLE_CONDITION`] = `True`: the referent
/// appeared on a later pass (the clear-side counterpart of
/// [`RESTORE_REFERENT_MISSING_REASON`]; controller-internal remediation copy,
/// like the `Snapshot` gate's `SourcePvcFound`). Written ONLY when the
/// condition already exists — the healthy wire never grows the condition.
pub const RESTORE_REFERENT_FOUND_REASON: &str = "RestoreReferentFound";

/// `Snapshot` condition: this deletion is HELD by the mass-deletion breaker
/// (`Repository`/`ClusterRepository` `spec.deletionProtection.threshold`)
/// until acknowledged via [`ALLOW_MASS_DELETION_ANNOTATION`] on the
/// repository.
pub const DELETION_HELD_CONDITION: &str = "DeletionHeld";
/// `reason` for [`DELETION_HELD_CONDITION`] = `True`.
pub const MASS_DELETION_BREAKER_REASON: &str = "MassDeletionBreaker";

/// `Repository`/`ClusterRepository` condition reporting the state of
/// `spec.seed` — initializing a brand-new repository from an existing replica
/// (issue #380).
///
/// `True` means the repository holds its seeded content (reason
/// [`SEEDED_REASON`]) or never needed seeding because it was already
/// initialized (reason [`ALREADY_INITIALIZED_REASON`]). `False` means the seed
/// is in flight ([`SEEDING_REASON`]), parked on a source that is not usable yet
/// ([`WAITING_FOR_SEED_SOURCE_REASON`]) or on a workload-identity conflict
/// between the two backends ([`SEED_SOURCE_AUTH_CONFLICT_REASON`]), or failed
/// (the mover's failure class).
///
/// Wire-visible: GitOps health checks, `kubectl kopiur status`/`doctor` and
/// user automation read it, so it lives in `kopiur-api` beside the other
/// contract strings rather than controller-side.
pub const SEEDED_CONDITION: &str = "Seeded";
/// `reason` for [`SEEDED_CONDITION`] = `True` when this repository's content
/// was actually copied in from `spec.seed.from`.
pub const SEEDED_REASON: &str = "Seeded";
/// `reason` for [`SEEDED_CONDITION`] = `True` when `spec.seed` was a standing
/// no-op: the repository was already initialized, so nothing was copied. This
/// is the steady state of a seed block left in a GitOps manifest forever.
pub const ALREADY_INITIALIZED_REASON: &str = "AlreadyInitialized";
/// `reason` for [`SEEDED_CONDITION`] = `False` while the seeding bootstrap Job
/// is in flight. Bounded by `spec.seed.failurePolicy` (default 24h), but a seed
/// legitimately runs for hours, so anything reporting on a repository must be
/// able to say "seeding" rather than "stuck".
pub const SEEDING_REASON: &str = "Seeding";
/// `reason` for [`SEEDED_CONDITION`] = `False` when a migrate-mode seed is
/// parked because its source `Repository`/`ClusterRepository` is not `Ready`
/// (or does not exist). The repository stays `Pending` and re-checks until the
/// source comes up — an out-of-band change nothing in kopiur can make.
pub const WAITING_FOR_SEED_SOURCE_REASON: &str = "WaitingForSeedSource";
/// `reason` for [`SEEDED_CONDITION`] = `False` when a migrate-mode seed's
/// LOCAL backend and its resolved SOURCE repository disagree on workload
/// identity: one seeding pod runs as exactly one ServiceAccount, so one of the
/// two backends would authenticate as the wrong identity (or not at all).
///
/// The blob arm of this rule is an admission rejection
/// (`validate_replication_auth`, reached through `validate_seed_blob_source`),
/// but admission cannot follow a `seed.from.repository` reference to the source
/// CR's backend — so the migrate arm is a controller-side park instead, and it
/// needs its own reason for `kubectl kopiur doctor` to explain rather than
/// misreport it.
pub const SEED_SOURCE_AUTH_CONFLICT_REASON: &str = "SeedSourceAuthConflict";

// The FAILURE reasons for [`SEEDED_CONDITION`] = `False`. Each is byte-identical
// to the sentinel `kopia_error_class` the seeding mover writes
// (`kopiur_mover::bootstrap::SEED_*_CLASS`) — one vocabulary across the mover's
// result, the condition, the Warning Event and the CLI. They live HERE, not in
// the mover, because `gates/rows.rs` registers them and `kopiur-api` cannot depend on
// `kopiur-mover`; the equality is pinned by the controller's
// `io::tests::every_seed_class_maps_to_a_typed_failure_and_routes_by_retryability`,
// which is the one crate that sees both sides.
//
// Registering ALL of them matters: a `Seeded=False` reason with no registry row
// trips `StructuralGate::trips` but matches no row, and `kubectl kopiur doctor`
// then reports it as "the operator is newer than the plugin" — a false diagnosis
// in exactly the disaster-recovery flow these reasons exist for.

/// `reason` for [`SEEDED_CONDITION`] = `False` when the seed SOURCE answered but
/// holds no kopia repository (a mis-pointed bucket/prefix, or a mirror that was
/// never written). Retried automatically.
pub const SEED_SOURCE_NOT_FOUND_REASON: &str = "SeedSourceNotFound";
/// `reason` for [`SEEDED_CONDITION`] = `False` when the seed source IS a kopia
/// repository but holds zero snapshots and `spec.seed.allowEmptySource` is
/// `false`. Retried automatically, so a mirror that fills up later seeds itself.
pub const SEED_SOURCE_EMPTY_REASON: &str = "SeedSourceEmpty";
/// `reason` for [`SEEDED_CONDITION`] = `False` when a migrate-mode seed's
/// post-verify found snapshots missing at the destination (`kopia snapshot
/// migrate` exits 0 on a per-source failure, so the destination listing is the
/// only honest success signal). The next attempt resumes the copy.
pub const SEED_INCOMPLETE_REASON: &str = "SeedIncomplete";
/// `reason` for [`SEEDED_CONDITION`] = `False` when a seed was armed and the
/// repository ended the bootstrap holding ZERO snapshots — an attempt that
/// initialized the backend and then died. The next attempt resumes the copy;
/// nothing at the backend should be deleted.
pub const SEED_LEFT_EMPTY_REASON: &str = "SeedLeftEmpty";
/// `reason` for [`SEEDED_CONDITION`] = `False` when the running mover image
/// predates `spec.seed`: it dropped the unknown field, fell into the create
/// fallback, and initialized an EMPTY repository. Terminal — only an image
/// upgrade changes it.
pub const SEED_MOVER_TOO_OLD_REASON: &str = "MoverImageTooOldForSeed";

/// Every `Seeded=False` reason that means "the last seed attempt FAILED", as
/// opposed to the park/progress reasons ([`WAITING_FOR_SEED_SOURCE_REASON`],
/// [`SEEDING_REASON`]).
///
/// Exists so a writer can ask "has a previous attempt already recorded a
/// failure here?" without restating the list — the seeding-progress writer uses
/// it to leave a recorded failure standing rather than overwriting it with
/// `Seeding` on every ~2-minute retry, which would make every retry cycle a
/// fresh status transition (and so a fresh Event and metric increment).
pub const SEED_FAILURE_REASONS: &[&str] = &[
    SEED_SOURCE_NOT_FOUND_REASON,
    SEED_SOURCE_EMPTY_REASON,
    SEED_INCOMPLETE_REASON,
    SEED_LEFT_EMPTY_REASON,
    SEED_MOVER_TOO_OLD_REASON,
];

/// Condition on a `Snapshot` that is being deleted and whose kopia snapshot is behind
/// a kopia server: whether that snapshot is gone. `True` means it is, and the
/// finalizer is about to go; `False` means the finalizer stays until a human acts, and
/// the message says how; `Unknown` means the last attempt failed and is repeated.
pub const KOPIA_SNAPSHOT_DELETED_CONDITION: &str = "KopiaSnapshotDeleted";
/// `reason` for [`KOPIA_SNAPSHOT_DELETED_CONDITION`] = `False`: the snapshot exists, and
/// the server's access rules do not let the login delete it.
pub const KOPIA_SERVER_REFUSED_DELETE_REASON: &str = "KopiaServerRefusedDelete";
/// `reason` for [`KOPIA_SNAPSHOT_DELETED_CONDITION`] = `False`: the server shows the login
/// nothing of the snapshot's identity, so it may be gone or only hidden.
pub const KOPIA_SNAPSHOT_NOT_VISIBLE_REASON: &str = "KopiaSnapshotNotVisible";
/// `reason` for [`KOPIA_SNAPSHOT_DELETED_CONDITION`] = `False`: nothing shows that the
/// snapshot was taken in the repository object that has this name now.
pub const SNAPSHOT_REPOSITORY_UNKNOWN_REASON: &str = "SnapshotRepositoryUnknown";
/// `reason` for [`KOPIA_SNAPSHOT_DELETED_CONDITION`] = `False`: the repository itself
/// cannot connect, because the kopia server refuses its login or shows a certificate it
/// does not trust.
pub const REPOSITORY_REFUSED_BY_SERVER_REASON: &str = "RepositoryRefusedByServer";
