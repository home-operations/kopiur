//! The registry rows: one named [`StructuralGate`] `const` per human-actionable
//! park, and [`STRUCTURAL_GATES`], the list every consumer iterates.

use super::{CONDITION_FALSE, CONDITION_TRUE, GateScope, GateSeverity, StructuralGate};
use crate::consts;

/// An elevated mover in a namespace that has not opted in. The admin adds the
/// `privileged-movers` annotation out-of-band; until then the object sits at
/// `phase: Pending` — the exact shape of #359.
pub const PRIVILEGED_MOVER_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::SnapshotOrRestore,
    condition: consts::MOVER_PERMITTED_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::PRIVILEGED_MOVER_NOT_PERMITTED_REASON,
    severity: GateSeverity::Fail,
};

/// A `stream` source in a namespace that has not opted in to
/// [`STREAM_EXEC_ANNOTATION`](consts::STREAM_EXEC_ANNOTATION). Shares
/// `MoverPermitted` with [`PRIVILEGED_MOVER_GATE`] — both answer "may this mover
/// run here at all?" — but carries its own reason, because the fix is a different
/// annotation and conflating them would send an admin to the wrong one.
pub const STREAM_EXEC_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::SnapshotOrRestore,
    condition: consts::MOVER_PERMITTED_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::STREAM_EXEC_NOT_PERMITTED_REASON,
    severity: GateSeverity::Fail,
};

/// The mover's credential `Secret` is not in the workload namespace. Parks at
/// `phase: Pending` until the user creates it (or enables projection).
pub const MISSING_CREDENTIALS_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::SnapshotOrRestore,
    condition: consts::CREDENTIALS_AVAILABLE_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::MISSING_CREDENTIALS_REASON,
    severity: GateSeverity::Fail,
};

/// Same condition as [`MISSING_CREDENTIALS_GATE`], different missing
/// dependency: the workload-identity `ServiceAccount` the backend names.
/// kopiur never creates it.
pub const MISSING_SERVICE_ACCOUNT_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::SnapshotOrRestore,
    condition: consts::CREDENTIALS_AVAILABLE_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::MISSING_SERVICE_ACCOUNT_REASON,
    severity: GateSeverity::Fail,
};

/// Same condition as [`MISSING_CREDENTIALS_GATE`], a third missing
/// dependency: the backend's `tls.caBundleRef` ConfigMap (the PEM CA bundle
/// for a private-CA S3 endpoint). kopiur never creates it, and a ConfigMap
/// that never appears never self-heals — the exact phase-invisible park shape
/// of #359.
pub const MISSING_CA_BUNDLE_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::SnapshotOrRestore,
    condition: consts::CREDENTIALS_AVAILABLE_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::MISSING_CA_BUNDLE_REASON,
    severity: GateSeverity::Fail,
};

/// Inverted polarity: the per-`Snapshot` hold the mass-deletion breaker
/// applies. Released only by the `allow-mass-deletion` acknowledgement on the
/// repository, so it is squarely "needs a human".
pub const DELETION_HELD_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::Snapshot,
    condition: consts::DELETION_HELD_CONDITION,
    blocked_status: CONDITION_TRUE,
    reason: consts::MASS_DELETION_BREAKER_REASON,
    severity: GateSeverity::Fail,
};

/// A deletion a kopia server's access rules refused. The snapshot still exists, so the
/// finalizer stays until the rules allow it (or `skip-snapshot-cleanup` gives it up).
pub const SNAPSHOT_DELETE_REFUSED_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::Snapshot,
    condition: consts::KOPIA_SNAPSHOT_DELETED_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::KOPIA_SERVER_REFUSED_DELETE_REASON,
    severity: GateSeverity::Fail,
};

/// Same condition: the server shows nothing of the snapshot's identity. It may be gone,
/// and only somebody with access to the server can tell.
pub const SNAPSHOT_NOT_VISIBLE_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::Snapshot,
    condition: consts::KOPIA_SNAPSHOT_DELETED_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::KOPIA_SNAPSHOT_NOT_VISIBLE_REASON,
    severity: GateSeverity::Fail,
};

/// Same condition: the `Snapshot` may be from an earlier repository of the same name, so
/// nothing the current server says about its ID proves anything.
pub const SNAPSHOT_REPOSITORY_UNKNOWN_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::Snapshot,
    condition: consts::KOPIA_SNAPSHOT_DELETED_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::SNAPSHOT_REPOSITORY_UNKNOWN_REASON,
    severity: GateSeverity::Fail,
};

/// Same condition: the repository is `mode: ReadOnly` behind a kopia server, which would
/// not refuse the delete, so Kopiur does. The mode is a deliberate choice, but the
/// object was asked to go and cannot until somebody acts, so: Fail.
pub const SNAPSHOT_DELETE_READ_ONLY_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::Snapshot,
    condition: consts::KOPIA_SNAPSHOT_DELETED_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::REPOSITORY_READ_ONLY_REASON,
    severity: GateSeverity::Fail,
};

/// Same condition: the repository is refused by the kopia server, or refuses its
/// certificate, so no delete run could connect.
pub const SNAPSHOT_DELETE_NO_CONNECTION_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::Snapshot,
    condition: consts::KOPIA_SNAPSHOT_DELETED_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::REPOSITORY_REFUSED_BY_SERVER_REASON,
    severity: GateSeverity::Fail,
};

/// The repository-level view of the same breaker: a whole wave is held.
pub const MASS_DELETION_HELD_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::Repository,
    condition: consts::MASS_DELETION_HELD_CONDITION,
    blocked_status: CONDITION_TRUE,
    reason: consts::MASS_DELETION_THRESHOLD_EXCEEDED_REASON,
    severity: GateSeverity::Fail,
};

/// A backup refused because its repository is `mode: ReadOnly`.
///
/// Unlike the other rows this is NOT an invisible park: the writer
/// (`snapshot/launch_gates.rs`) sets `phase: Failed` in the same status patch, so a
/// phase-based check already sees the object. It is registered for EXPLANATORY
/// value — it turns "this backup failed" into "this backup was refused because
/// the repository is read-only" without a second lookup. Hence WARN, not Fail:
/// a read-only repository is a legitimate, deliberate configuration (a
/// replication target, an archived repo served for restores only), so a
/// green/red verdict must not hinge on it.
pub const REPOSITORY_READ_ONLY_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::Snapshot,
    condition: consts::REPOSITORY_WRITABLE_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::REPOSITORY_READ_ONLY_REASON,
    severity: GateSeverity::Warn,
};

/// Version skew, one kind removed: a previous run of this schedule sits at a
/// phase string this build cannot interpret, so it can never be observed to
/// finish. Under the default `concurrencyPolicy: Forbid` the schedule stops
/// firing FOREVER while looking perfectly healthy — the concurrency gate is
/// doing exactly what it was asked to. The out-of-band change that clears it is
/// finishing the operator rollout (or deleting the wedged `Snapshot`), which is
/// squarely "needs a human", so: Fail.
pub const SCHEDULE_BLOCKED_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::SnapshotSchedule,
    condition: consts::SCHEDULE_RUNNABLE_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::BLOCKED_ON_UNREADABLE_RUN_REASON,
    severity: GateSeverity::Fail,
};

/// A `SnapshotPolicy` referencing at least one repository that is not `Ready`.
/// The policy reconciler keeps processing the READY subset (multi-repository
/// fan-out, #368) but defers backups/retention/adoption/verification against
/// the rest, and requeues until every repository recovers. Warn, not Fail: a
/// repository deliberately taken down (a migration, a powered-off NAS target)
/// is a plausible operator choice, the ready subset keeps working, and the
/// per-child parks behind the same outage already carry their own reporting
/// (`kopiur_snapshot_gated`, `KopiurRepositoryNotReady`) — so this gate must
/// explain, not independently turn a diagnostic red.
pub const POLICY_REPOSITORY_NOT_READY_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::SnapshotPolicy,
    condition: consts::REPOSITORIES_READY_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::REPOSITORY_NOT_READY_REASON,
    severity: GateSeverity::Warn,
};

/// A `SnapshotSchedule` whose members × repositories cross-product exceeds the
/// fan-out cap: the fired slot was SKIPPED, and every future slot will keep
/// skipping until the selector is narrowed or the policy's repository list
/// shrunk — no backups run while everything else looks healthy, the exact
/// silent-wedge shape of #359. The writer asserts BOTH polarities each fire
/// pass, so the gate self-clears the moment a slot mints fully. Promoted into
/// the registry by the #368 M10 gates/doctor checklist (previously a
/// controller-internal condition doctor could not see).
pub const SCHEDULE_FANOUT_CAPPED_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::SnapshotSchedule,
    condition: consts::SCHEDULE_FANOUT_CAPPED_CONDITION,
    blocked_status: CONDITION_TRUE,
    reason: consts::FANOUT_TOO_LARGE_REASON,
    severity: GateSeverity::Fail,
};

/// A backup whose DIRECT source PVC (`spec.sources[].pvc`) does not exist at
/// launch time. The `Snapshot` parks at `phase: Pending` on the slow
/// structural cadence and, once the controller's missing-source deadline
/// passes, flips terminally `Failed` — a PVC that never reappears never
/// self-heals, and only recreating it (or repointing the policy's sources) can
/// clear the block. Written on the Snapshot only for the direct-source case: a
/// vanished operator-staged claim (copyMethod Snapshot/Clone) is a restage
/// race and stays a plain transient retry, never this gate.
pub const SOURCE_PVC_MISSING_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::Snapshot,
    condition: consts::SOURCE_PVC_AVAILABLE_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::SOURCE_PVC_MISSING_REASON,
    severity: GateSeverity::Fail,
};

/// A `Snapshot` or `Restore` whose `mover.inheritSecurityContextFrom` names a
/// LIVE-pod source that resolved nothing — no pod matched the selector (the
/// workload is scaled to zero, which is precisely when a quiesced backup is
/// most useful), the named container is absent, or the matched pod sets neither
/// a container nor a pod-level `securityContext` — and whose recipe pins no
/// fallback `runAsUser` to proceed on (#464).
///
/// The run parks at `phase: Pending` and re-checks on the slow structural
/// cadence. Holding is deliberate: a backup taken as the wrong UID is worse
/// than a backup that did not run. Nothing in kopiur can scale a workload up,
/// fix a label selector, or invent the identity the data expects, so this is
/// squarely "needs a human" — hence Fail, and hence registered: before #464 the
/// hold surfaced as a generic transient `MissingDependency` with no condition
/// naming the selector that matched nothing.
///
/// Its own condition rather than a reason on the advisory
/// `SecurityContextInherited` — see
/// [`consts::SECURITY_CONTEXT_RESOLVED_CONDITION`] for why that distinction is
/// load-bearing for `kubectl kopiur doctor`.
pub const INHERIT_SOURCE_MISSING_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::SnapshotOrRestore,
    condition: consts::SECURITY_CONTEXT_RESOLVED_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::INHERIT_SOURCE_MISSING_REASON,
    severity: GateSeverity::Fail,
};

/// A `spec.seed` in migrate mode whose SOURCE repository is missing or not
/// `Ready` (issue #380). The repository parks `Pending` with `Seeded=False`
/// and re-checks; nothing in kopiur can bring the source up, so it is squarely
/// "needs a human" — and the park is phase-INVISIBLE in the worst way: a
/// brand-new repository sitting at `Pending` looks identical to one that is
/// simply still bootstrapping, and it will sit there for as long as the source
/// is down.
///
/// WARN rather than Fail, for two reasons that point the same way. The
/// registry pins one severity per condition+scope
/// (`gate_rows_are_unique_and_internally_consistent`), and the sibling
/// [`SEEDING_GATE`] on this same condition *must* be Warn — a seed legitimately
/// runs for hours, and a healthy copy must not turn a diagnostic red. And on
/// its own merits this park is the same shape as
/// [`POLICY_REPOSITORY_NOT_READY_GATE`]: a source repository that is still
/// bootstrapping alongside this one (the ordinary DR bring-up) comes up by
/// itself, and one deliberately taken down is a plausible operator choice. The
/// block is reported either way, with the writer's message — which is what
/// makes it worth registering.
pub const SEED_SOURCE_NOT_READY_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::Repository,
    condition: consts::SEEDED_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::WAITING_FOR_SEED_SOURCE_REASON,
    severity: GateSeverity::Warn,
};

/// A migrate-mode `spec.seed` whose LOCAL backend and resolved SOURCE
/// repository disagree on workload identity (issue #380).
///
/// The blob arm of this rule is refused at admission
/// (`validate_replication_auth`), but a `seed.from.repository` reference hides
/// the source's backend from a spec-only validator, so the controller
/// re-applies the same rule once it has resolved the source and parks here
/// instead. Without the park the CR is admitted, a Job is launched, and the
/// failure surfaces as a bare cloud auth error from whichever side the pod's
/// single ServiceAccount is not.
///
/// WARN for the same reason every other `Seeded` row is: the registry pins one
/// severity per condition+scope, and the in-flight [`SEEDING_GATE`] must not
/// turn a diagnostic red. Nothing is lost — the message names both
/// ServiceAccounts and the two ways out, and the repository is not `Ready`,
/// which a diagnostic fails on independently.
pub const SEED_SOURCE_AUTH_CONFLICT_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::Repository,
    condition: consts::SEEDED_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::SEED_SOURCE_AUTH_CONFLICT_REASON,
    severity: GateSeverity::Warn,
};

/// A seeding bootstrap Job is in flight (issue #380): the repository is
/// copying a whole repository across and is legitimately not `Ready` yet.
///
/// Registered for EXPLANATORY value, like [`REPOSITORY_READ_ONLY_GATE`]: a seed
/// runs for hours by design (its Job deadline defaults to 24h), so a
/// diagnostic must be able to say "seeding" rather than "stuck at Pending".
/// Hence WARN — progress is not a fault, and this row must never on its own
/// turn a diagnostic red.
pub const SEEDING_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::Repository,
    condition: consts::SEEDED_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::SEEDING_REASON,
    severity: GateSeverity::Warn,
};

/// A `spec.seed` whose SOURCE answered but holds no kopia repository. Retried
/// automatically every ~2 minutes, so it clears itself the moment the source
/// exists — but until then the repository never becomes `Ready`, and the fix
/// (repoint `spec.seed.from`) is squarely out-of-band.
pub const SEED_SOURCE_NOT_FOUND_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::Repository,
    condition: consts::SEEDED_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::SEED_SOURCE_NOT_FOUND_REASON,
    severity: GateSeverity::Warn,
};

/// A `spec.seed` whose source is a real repository holding zero snapshots, with
/// `allowEmptySource` at its `false` default. Blocking `Ready` is the point: a
/// valid-but-empty mirror is nearly always mis-pointed.
pub const SEED_SOURCE_EMPTY_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::Repository,
    condition: consts::SEEDED_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::SEED_SOURCE_EMPTY_REASON,
    severity: GateSeverity::Warn,
};

/// A migrate-mode seed whose post-verify found snapshots missing. The next
/// attempt resumes the copy, so this converges on its own — but a seed that
/// keeps being cut short needs a human to raise its deadline.
pub const SEED_INCOMPLETE_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::Repository,
    condition: consts::SEEDED_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::SEED_INCOMPLETE_REASON,
    severity: GateSeverity::Warn,
};

/// A seed that was armed and left the repository holding ZERO snapshots. Like
/// [`SEED_INCOMPLETE_GATE`], the next attempt resumes the copy.
pub const SEED_LEFT_EMPTY_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::Repository,
    condition: consts::SEEDED_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::SEED_LEFT_EMPTY_REASON,
    severity: GateSeverity::Warn,
};

/// The mover-skew guard: the running mover image predates `spec.seed`, ignored
/// it, and initialized an EMPTY repository. Genuinely terminal and genuinely
/// human-actionable (upgrade the image, delete the empty repository and the
/// terminal bootstrap Job) — the ONE row here that would earn `Fail` on its own
/// merits. It is `Warn` because the registry pins one severity per
/// condition+scope and its siblings must not turn a healthy in-progress seed
/// red; nothing is lost, because a repository in this state is also not `Ready`,
/// which `doctor`'s repository check fails on independently.
pub const SEED_MOVER_TOO_OLD_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::Repository,
    condition: consts::SEEDED_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::SEED_MOVER_TOO_OLD_REASON,
    severity: GateSeverity::Warn,
};

/// A `Restore` whose repository referent does not exist (issue #393): the
/// explicit `spec.repository` object, or the `source.fromPolicy`
/// `SnapshotPolicy` the repository ref is derived from.
///
/// The readiness gate cannot verify a repository it cannot even look up, so the
/// restore parks at `phase: Pending` and — critically — its
/// `policy.waitTimeout` window is NOT opened (`status.waitStartedAt` stays
/// unstamped) until the referent appears and its repository becomes `Ready`.
/// Before #393 the gate fell through unverified here, so a slow-arriving
/// referent silently spent the window; for a `fromPolicy` source, whose
/// `onMissingSnapshot` defaults to `Continue`, a spent window means an EMPTY
/// volume.
///
/// WARN, not Fail, for the reason [`POLICY_REPOSITORY_NOT_READY_GATE`] is:
/// referents applied moments apart by GitOps are the ordinary case and resolve
/// themselves within a requeue or two, so this must explain the park rather
/// than independently turn a diagnostic red. What it must never be is INVISIBLE
/// — a restore parked on a `SnapshotPolicy` that was never applied looks
/// identical, by phase, to one that is simply still resolving.
pub const RESTORE_REFERENT_MISSING_GATE: StructuralGate = StructuralGate {
    applies_to: GateScope::SnapshotOrRestore,
    condition: consts::RESTORE_REFERENT_AVAILABLE_CONDITION,
    blocked_status: CONDITION_FALSE,
    reason: consts::RESTORE_REFERENT_MISSING_REASON,
    severity: GateSeverity::Warn,
};

/// Every human-actionable structural gate kopiur's reconcilers can park an
/// object on.
///
/// Adding a gate to a reconciler means adding a row here; the CLI picks it up
/// with no change, which is the whole point (#359). A condition that merely
/// *reports* health (`IndexBlobHealth`, `BackendReachable`,
/// `SecurityContextCompatible`) is NOT a gate — it blocks nothing — and a
/// time-bounded wait (`SourceStaged`, `PreflightFailed`) is not one either,
/// because it resolves itself into a terminal phase on its own.
///
/// Most rows are phase-INVISIBLE parks (the object sits at `phase: Pending`
/// looking unremarkable), which is what makes the registry load-bearing. One
/// row — [`REPOSITORY_READ_ONLY_GATE`] — is phase-visible and registered
/// anyway, for the explanation it adds to an already-visible failure.
///
/// Each row is also a named `const` so a reconciler can write its condition
/// FROM the row (`io::upsert_gate`) instead of restating the triple at the call
/// site. A row nobody writes, or a writer nobody registered, is caught by the
/// controller's `every_registered_gate_has_a_writer` drift test.
pub const STRUCTURAL_GATES: &[StructuralGate] = &[
    PRIVILEGED_MOVER_GATE,
    STREAM_EXEC_GATE,
    MISSING_CREDENTIALS_GATE,
    MISSING_SERVICE_ACCOUNT_GATE,
    MISSING_CA_BUNDLE_GATE,
    DELETION_HELD_GATE,
    SNAPSHOT_DELETE_REFUSED_GATE,
    SNAPSHOT_NOT_VISIBLE_GATE,
    SNAPSHOT_REPOSITORY_UNKNOWN_GATE,
    SNAPSHOT_DELETE_READ_ONLY_GATE,
    SNAPSHOT_DELETE_NO_CONNECTION_GATE,
    MASS_DELETION_HELD_GATE,
    REPOSITORY_READ_ONLY_GATE,
    SCHEDULE_BLOCKED_GATE,
    SCHEDULE_FANOUT_CAPPED_GATE,
    POLICY_REPOSITORY_NOT_READY_GATE,
    SOURCE_PVC_MISSING_GATE,
    INHERIT_SOURCE_MISSING_GATE,
    RESTORE_REFERENT_MISSING_GATE,
    SEED_SOURCE_NOT_READY_GATE,
    SEED_SOURCE_AUTH_CONFLICT_GATE,
    SEEDING_GATE,
    SEED_SOURCE_NOT_FOUND_GATE,
    SEED_SOURCE_EMPTY_GATE,
    SEED_INCOMPLETE_GATE,
    SEED_LEFT_EMPTY_GATE,
    SEED_MOVER_TOO_OLD_GATE,
];
