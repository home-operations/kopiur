//! Pure decision functions for the `Restore` reconciler.
//!
//! Everything here is a pure function over CR/spec/status values — no `ctx`, no
//! kube IO, no `async` (the in-process kopia-list filters take already-fetched
//! lists). These are the exhaustively-unit-tested decisions the reconcile core
//! in [`super`] wires to the cluster.

use k8s_openapi::api::core::v1::PersistentVolumeClaim;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;

use kopiur_api::{
    OnMissingSnapshot, Restore, RestoreClaimPhase, RestoreClaimStatus, RestorePhase, RestoreSource,
    RestoreTarget,
};

use crate::io;

/// Which source mode a restore uses, as a stable string (mirrors
/// `RestoreSource::kind_str`, re-derived through an exhaustive match so a new
/// variant must be handled here too).
pub fn source_mode(source: &RestoreSource) -> &'static str {
    match source {
        RestoreSource::SnapshotRef(_) => "SnapshotRef",
        RestoreSource::FromPolicy(_) => "FromPolicy",
        RestoreSource::Identity(_) => "Identity",
    }
}

/// The default `onMissingSnapshot` for a source mode when the spec doesn't set
/// it (ADR §4.6 / SKILL "Restores fail closed"): `fromPolicy` defaults to
/// `Continue` (deploy-or-restore), everything else fails closed (`Fail`).
pub fn default_on_missing(source: &RestoreSource) -> OnMissingSnapshot {
    match source {
        RestoreSource::FromPolicy(_) => OnMissingSnapshot::Continue,
        RestoreSource::SnapshotRef(_) | RestoreSource::Identity(_) => OnMissingSnapshot::Fail,
    }
}

/// Effective `onMissingSnapshot`: explicit spec value wins, else the per-mode
/// default.
pub fn effective_on_missing(
    spec: Option<OnMissingSnapshot>,
    source: &RestoreSource,
) -> OnMissingSnapshot {
    spec.unwrap_or_else(|| default_on_missing(source))
}

/// State of the passive-populator handshake. Pure model of the §4.7 machine so
/// the reconcile loop can dispatch without re-deriving it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopulatorState {
    /// `target: populator`: this `Restore` is a passive populator source, awaiting a
    /// PVC `dataSourceRef` to claim it (ADR-0005 §9).
    AwaitingClaim,
    /// An explicit `pvc`/`pvcRef` target: the operator drives the restore directly.
    DirectTarget,
}

/// Wall-clock duration (seconds) of a restore `Job` from its
/// `status.startTime`/`completionTime`. `None` if either is absent or the
/// interval is negative (clock skew). Pure. (`Time.0` is a jiff `Timestamp`.)
pub fn restore_job_duration_seconds(job: &k8s_openapi::api::batch::v1::Job) -> Option<i64> {
    let st = job.status.as_ref()?;
    let start = st.start_time.as_ref()?.0.as_second();
    let end = st.completion_time.as_ref()?.0.as_second();
    let secs = end - start;
    (secs >= 0).then_some(secs)
}

/// Decide the populator state from the restore `target` (ADR-0005 §9). Pure +
/// exhaustive over [`RestoreTarget`] (no `_ =>`), so a new target variant must be
/// considered here before it compiles: `populator` awaits a PVC `dataSourceRef`
/// claim; `pvcRef` is a direct, operator-driven restore; `pvc` is either,
/// by its [`PvcDelivery`].
pub fn populator_state(target: &RestoreTarget, delivery: PvcDelivery) -> PopulatorState {
    match (target, delivery) {
        (RestoreTarget::Populator(_), PvcDelivery::Mount | PvcDelivery::Handover) => {
            PopulatorState::AwaitingClaim
        }
        // The operator made the target PVC a claim on this Restore, so the
        // populator handshake fills it like any other claim.
        (RestoreTarget::Pvc(_), PvcDelivery::Handover) => PopulatorState::AwaitingClaim,
        (RestoreTarget::Pvc(_), PvcDelivery::Mount) => PopulatorState::DirectTarget,
        // `pvcRef` writes into an existing volume, which only a pod beside it
        // can mount. `streamExec` is operator-driven too — the mover reads one
        // virtual file and pipes it into a command. Nothing claims either.
        (
            RestoreTarget::PvcRef(_) | RestoreTarget::StreamExec(_),
            PvcDelivery::Mount | PvcDelivery::Handover,
        ) => PopulatorState::DirectTarget,
    }
}

/// How a `target.pvc` restore gets its data into the PVC it creates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PvcDelivery {
    /// The mover pod mounts the target PVC and writes into it. The pod must run
    /// beside the PVC, with the repository credentials there.
    Mount,
    /// The mover fills a temporary volume, which is then bound to the target
    /// PVC: the populator handshake, with the operator as the author of the
    /// claim. The mover can run in another namespace, so this is how a
    /// `Central` repository restores into a new PVC.
    Handover,
}

/// What the PVC a `target.pvc` restore names looks like right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetPvcState {
    /// No PVC of that name exists.
    Absent,
    /// It exists and its `dataSourceRef` names this `Restore`.
    ClaimsRestore,
    /// It exists and is an ordinary PVC: the restore writes into it in place.
    Plain,
}

/// **Pure.** Decide how a `target.pvc` restore delivers its data.
///
/// A PVC that claims this Restore is filled by handover. So is a restore whose
/// handover already started (`handover_started`: it is pinned to the operator
/// namespace, or it tracks a claim), whatever its PVC looks like now: a claim
/// that was deleted is re-created, and one that was replaced by an ordinary
/// PVC leaves the restore waiting for its claim. Switching such a restore to a
/// direct one would abandon its central Job and temporary volume, and could
/// start a second mover beside the replacement.
///
/// Everything else is a direct restore. That includes a restore with no PVC
/// yet: the direct pipeline resolves the source first, and only then decides
/// what kind of PVC to create ([`creates_claim`]).
pub fn pvc_delivery(target: TargetPvcState, handover_started: bool) -> PvcDelivery {
    match (target, handover_started) {
        (TargetPvcState::ClaimsRestore, _) => PvcDelivery::Handover,
        (TargetPvcState::Plain | TargetPvcState::Absent, true) => PvcDelivery::Handover,
        (TargetPvcState::Plain | TargetPvcState::Absent, false) => PvcDelivery::Mount,
    }
}

/// **Pure.** Whether a direct `target.pvc` restore that is about to create its
/// PVC creates it as a claim on the Restore, which turns the restore into a
/// handover on the next pass.
///
/// Only when there is data to restore (`has_snapshot`). With none
/// (deploy-or-restore), the PVC is an ordinary empty one, exactly as without
/// central execution: a claim would stay unbound until the handover fills it,
/// and on a `WaitForFirstConsumer` class with no mover to run, that is until
/// the workload starts. A restore that already ran as a direct restore
/// (`started_direct`) is never switched. `central` is whether the repository
/// asks for central execution on an install that can provide it.
pub fn creates_claim(has_snapshot: bool, started_direct: bool, central: bool) -> bool {
    has_snapshot && !started_direct && central
}

/// Actionable refusal for a populator `Restore` under a namespaced install
/// (what / why / fix — pure so the text is unit-asserted). The populator
/// handshake reads StorageClasses and rebinds PersistentVolumes, both
/// cluster-scoped: a namespaced install's Role RBAC can never grant them, so
/// without this guard the reconcile just wedges on retried 403s while the
/// consumer PVC sits Pending unexplained.
pub fn populator_needs_cluster_scope_message() -> String {
    "target.populator needs cluster-scoped access, which a namespaced install does not have. \
     Fix: use target.pvc or target.pvcRef, or reinstall with installScope=cluster."
        .to_string()
}
/// Whether a `Restore` in `phase` has NOT yet launched its mover Job — the set the
/// repository-readiness gate may hold in `Pending` (mirrors the Snapshot
/// reconciler's ordering, where a Job that already exists is tracked to terminal
/// and never re-gated). `Restoring` means a Job is (or moments ago was) live and
/// its outcome must be observed; `Completed`/`Failed` are settled (a populator's
/// non-terminal `Completed` heartbeat must not be flipped back to `Pending` by the
/// gate). Pure + exhaustive over [`RestorePhase`], so a new phase must decide its
/// gate membership before it compiles.
pub(super) fn restore_awaiting_launch(phase: Option<&RestorePhase>) -> bool {
    match phase {
        None | Some(RestorePhase::Pending | RestorePhase::Resolving) => true,
        Some(RestorePhase::Restoring | RestorePhase::Completed | RestorePhase::Failed) => false,
        // Never re-gate a phase this build cannot place in the lifecycle: a
        // newer operator may already have a Job in flight, and flipping the
        // object back to `Pending` would fight it.
        Some(RestorePhase::Unknown(_)) => false,
    }
}

/// Message for a restore held in `Pending` because its repository is not `Ready`
/// (backend unreachable). Mirrors the Snapshot reconciler's
/// `repository_not_ready_message` wording (that helper is module-private to
/// `snapshot` and backup-worded, so the restore carries its own). Pure so the
/// text is unit-asserted.
pub(super) fn repository_not_ready_restore_message(repo_name: &str) -> String {
    format!(
        "waiting for repository `{repo_name}` to be `Ready` (backend unreachable); the restore \
         starts once it reconnects."
    )
}

/// **Pure.** What holds a not-yet-launched restore behind its repository's
/// availability (#689): `None` = proceed; `Some((reason, message))` = park the
/// restore `Pending` under that reason. Exhaustive over
/// [`crate::io::RepositoryAvailability`] — a suspended repository parks the
/// restore under its own `RepositorySuspended` reason (never the not-Ready
/// wording), and, exactly like a not-Ready park, does NOT open the
/// `waitTimeout` window: time spent suspended never fails a restore.
pub(super) fn repository_restore_hold(
    availability: crate::io::RepositoryAvailability,
    rref: &kopiur_api::common::RepositoryRef,
    base_ns: &str,
) -> Option<(&'static str, String)> {
    match availability {
        crate::io::RepositoryAvailability::Available => None,
        crate::io::RepositoryAvailability::NotReady => Some((
            ClaimReason::RepositoryNotReady.as_str(),
            repository_not_ready_restore_message(&rref.name),
        )),
        crate::io::RepositoryAvailability::Suspended => Some((
            ClaimReason::RepositorySuspended.as_str(),
            crate::io::repository_suspended_message(rref, base_ns),
        )),
    }
}

/// Whether `phase` lets the reconcile-entry guard short-circuit — i.e. whether
/// the whole `Restore` is settled. Pure.
///
/// A DIRECT restore is one-shot: both `Completed` (the mover wrote the target
/// PVC itself) and `Failed` are terminal, and a retry is a NEW `Restore`.
///
/// A POPULATOR short-circuits on NEITHER, and both exceptions are load-bearing:
/// - `Completed` — the mover stamps it on finishing the PRIME PVC while the
///   prime→consumer rebind is still pending, so the pass must fall through to
///   [`super::drive_populator_fanout`] to finish the handover.
/// - `Failed` (#443) — the Restore-level phase is now the AGGREGATE over its
///   claims, and one failed claim must not stop its siblings. Terminality moved
///   to the CLAIM ([`kopiur_api::RestoreClaimPhase::is_terminal`] via
///   [`claim_drive`], which returns [`ClaimDrive::Settled`] for a failed claim
///   under a live claimant), so a failed claim rests exactly as it used to while
///   the rest of the fan-out proceeds.
///
/// **The `Failed` relaxation and [`ClaimReason::artifacts_reapable`] are ONE
/// change and must stay one change.** `super::fail_populate_hijacked` leaves its
/// prime PVC standing because it holds half-written data; what used to protect
/// that prime was precisely this guard refusing to fall through. With the
/// relaxation, the protection is `artifacts_reapable` refusing
/// `PopulateHijacked` in `super::reap_claim_artifacts`. Relax one without the
/// other and a hijacked populate loses its prime — and reports success over it.
pub(super) fn phase_is_terminal_at_guard(phase: &RestorePhase, state: PopulatorState) -> bool {
    match phase {
        RestorePhase::Failed | RestorePhase::Completed => state == PopulatorState::DirectTarget,
        RestorePhase::Pending | RestorePhase::Resolving | RestorePhase::Restoring => false,
        // Not terminal: an uninterpretable phase must not short-circuit the
        // reconcile into "nothing left to do".
        RestorePhase::Unknown(_) => false,
    }
}

/// True once `pvc` is bound to a `PersistentVolume`. Pure.
pub(super) fn pvc_is_bound(pvc: &PersistentVolumeClaim) -> bool {
    pvc.spec
        .as_ref()
        .and_then(|s| s.volume_name.as_deref())
        .is_some_and(|v| !v.is_empty())
        || pvc.status.as_ref().and_then(|s| s.phase.as_deref()) == Some("Bound")
}

/// Where the populator handshake stands for the observed `(claiming PVC, the PV we
/// rebound to it)` pair — the decision that says whether there is anything to populate
/// at all. Pure + exhaustive, so every binding ordering is settled in one unit-tested
/// place and the reconcile loop just `match`es it.
///
/// [`Self::NothingToPopulate`] is the #233 fix. A CSI volume-populator can only hand a
/// volume to an **unbound** claim, so a `Restore` recreated over a claim that is already
/// bound (GitOps prunes and re-applies the CR while the app keeps running on its volume)
/// must NOT provision a prime PVC and restore into it: that prime can never be adopted,
/// and used to sit `Bound` forever holding a full copy of the data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PopulatorHandshake {
    /// The consumer is bound to the PV we rebound to it — the handover landed. Finalize:
    /// restore the PV's original reclaim policy and GC the populate artifacts.
    FinalizeRebound { pv: String },
    /// Our rebind is issued but the consumer has not bound yet — wait for the PV controller.
    AwaitingBind,
    /// Our rebind is issued, but the consumer bound to a **different** PV (a
    /// non-populator-aware provisioner beat us to it): the handover is lost and can never
    /// complete. Reap the populate artifacts and complete. Our PV holds the restored data,
    /// so it is KEPT (forced `Retain`) rather than reclaimed.
    LostRebind { pv: String },
    /// No rebind of ours and the consumer is already bound: nothing to populate. Reap any
    /// leftover populate artifacts and complete as a truthful no-op.
    NothingToPopulate,
    /// The consumer is unbound and no rebind is outstanding: run the populate path.
    Populate,
}

/// Decide the [`PopulatorHandshake`] from the claiming PVC and the PV our populator
/// earmarked for it (`None` ⇒ no rebind of ours is outstanding). Pure.
///
/// [`PopulatorHandshake::LostRebind`] keys on an explicit, **different**
/// `spec.volumeName`. A claim that reads bound only through `status.phase` while our
/// rebind is in flight stays [`PopulatorHandshake::AwaitingBind`]: reading it as a lost
/// rebind would reap a perfectly healthy handover mid-bind.
pub(super) fn populator_handshake(
    consumer: &PersistentVolumeClaim,
    our_rebound_pv: Option<&str>,
) -> PopulatorHandshake {
    let bound_volume = consumer
        .spec
        .as_ref()
        .and_then(|s| s.volume_name.as_deref())
        .filter(|v| !v.is_empty());
    match (our_rebound_pv, bound_volume) {
        (Some(ours), Some(bound)) if bound == ours => PopulatorHandshake::FinalizeRebound {
            pv: ours.to_string(),
        },
        (Some(ours), Some(_)) => PopulatorHandshake::LostRebind {
            pv: ours.to_string(),
        },
        (Some(_), None) => PopulatorHandshake::AwaitingBind,
        (None, _) if pvc_is_bound(consumer) => PopulatorHandshake::NothingToPopulate,
        (None, _) => PopulatorHandshake::Populate,
    }
}

/// What / why / fix for the already-bound no-op completion (#233). Pure, so the text a
/// human acts on is unit-asserted.
pub(super) fn target_already_bound_message(
    consumer_name: &str,
    bound_volume: Option<&str>,
) -> String {
    let volume = match bound_volume {
        Some(v) => format!("PersistentVolume `{v}`"),
        None => "a PersistentVolume".to_string(),
    };
    format!(
        "populator: claiming PVC `{consumer_name}` is already bound to {volume}, so no restore \
         ran and the volume was untouched. Fix: to restore into it, delete the PVC and re-create \
         it with the same dataSourceRef."
    )
}

/// What / why / fix when our rebind was issued but a DIFFERENT volume won the claim
/// ([`PopulatorHandshake::LostRebind`]). Distinct from [`target_already_bound_message`]
/// because here a prime PVC WAS provisioned and a restore DID run — saying otherwise would
/// hide a full-size `Retain`ed volume the admin now owns. Pure.
pub(super) fn lost_rebind_message(consumer_name: &str, kept_pv: &str) -> String {
    format!(
        "populator: claiming PVC `{consumer_name}` bound to a different volume first, so the \
         restored data is not in the claim. It is on PersistentVolume `{kept_pv}` (kept with \
         reclaimPolicy: Retain). Fix: recover it from there, or delete the claiming PVC to \
         re-run the restore, then delete `{kept_pv}`."
    )
}

/// What / why / fix when the claiming PVC was bound out from under a restore that was still
/// RUNNING: some provisioner handed the claim a volume without honoring its `dataSourceRef`,
/// so the populate can never be delivered. Reported as a FAILURE — the app is about to start
/// on that other volume, and calling this a success would tell `kubectl wait` / Flux that a
/// restore landed when it did not. Pure.
pub(super) fn populate_hijacked_message(consumer_name: &str, bound_volume: Option<&str>) -> String {
    let volume = match bound_volume {
        Some(v) => format!("PersistentVolume `{v}`"),
        None => "another PersistentVolume".to_string(),
    };
    format!(
        "populator: claiming PVC `{consumer_name}` was bound to {volume} mid-restore, so the \
         restored data cannot reach it. The restore was cancelled and its prime PVC kept for \
         inspection. Fix: make sure the StorageClass provisioner supports volume populators \
         (AnyVolumeDataSource), then create a new Restore."
    )
}

/// What / why / fix for reaping populate artifacts that can never be handed over (#233).
/// `artifacts` are pre-described (e.g. ``["prime PVC `prime-abc`"]``) so the note names only
/// what actually existed; `kept_pv` is the PV holding restored data that a lost rebind left
/// behind. Deliberately neutral: this also fires on crash-recovery of a SUCCESSFUL restore
/// (finalize stripped the PV annotation, then the controller died before deleting the prime),
/// where nothing went wrong for the user. Pure.
pub(super) fn reaped_populate_artifacts_note(
    artifacts: &[String],
    consumer_name: &str,
    kept_pv: Option<&str>,
) -> String {
    let mut note = format!(
        "populator: deleted leftover {} for claiming PVC `{consumer_name}` (the claim is \
         already bound).",
        artifacts.join(", ")
    );
    if let Some(pv) = kept_pv {
        note.push_str(&format!(
            " PersistentVolume `{pv}` holds the restored data and was kept (reclaimPolicy: \
             Retain); delete it by hand if you do not need it."
        ));
    }
    note
}

/// Map a `Restore` phase to its kstatus [`io::ReadyOutcome`] (ADR-0005 §2), so
/// `kubectl wait --for=condition=Ready` and Flux/Argo health checks work on a
/// `Restore` exactly like every other kopiur CRD. Pure + exhaustive: a new phase
/// cannot compile until its Ready mapping is decided.
///
/// - `Completed` → `Ready` (the restore reached its desired state).
/// - `Failed` → `Stalled` (terminal: a Restore is one-shot; a NEW Restore is how
///   a retry happens).
/// - `Pending`/`Resolving`/`Restoring` → `Reconciling` (in flight).
pub fn restore_ready_outcome(phase: &RestorePhase) -> io::ReadyOutcome {
    match phase {
        RestorePhase::Completed => io::ReadyOutcome::Ready,
        RestorePhase::Failed => io::ReadyOutcome::Stalled,
        RestorePhase::Pending | RestorePhase::Resolving | RestorePhase::Restoring => {
            io::ReadyOutcome::Reconciling
        }
        // Never `Ready` and never `Stalled` — `kubectl wait` keeps waiting
        // rather than passing or failing on a phase we cannot read.
        RestorePhase::Unknown(_) => io::ReadyOutcome::Reconciling,
    }
}

/// Build the `(phase, observedGeneration, conditions)` status JSON for a `Restore`
/// reaching `phase`, layering the kstatus Ready/Reconciling/Stalled conditions
/// (via [`restore_ready_outcome`] + [`io::set_ready`]) onto `base` — the caller's
/// condition set, normally the Restore's existing conditions plus any domain
/// condition (`Resolved`, `AwaitingClaim`, …) upserted for this transition. Every
/// status write goes through here so domain conditions survive phase writes (a
/// bare `conditions: [..]` array replace used to drop them) and every phase
/// transition carries Ready conditions (the job-success path used to write the
/// phase alone, so `kubectl wait --for=condition=Ready` and Flux healthChecks
/// could never gate on a completed Restore). Mirrors `snapshot_ready_status`.
pub(super) fn restore_ready_status_on(
    restore: &Restore,
    base: &[Condition],
    phase: RestorePhase,
    reason: &str,
    message: &str,
) -> serde_json::Value {
    use kopiur_api::common::PhaseLabel;
    let generation = restore.metadata.generation;
    let conditions = io::set_ready(
        base,
        generation,
        restore_ready_outcome(&phase),
        reason,
        message,
    );
    serde_json::json!({
        "phase": phase.label(),
        "observedGeneration": generation,
        "conditions": conditions,
    })
}

/// [`restore_ready_status_on`] over the Restore's existing conditions unchanged —
/// the common case where a transition has no domain condition of its own.
pub(super) fn restore_ready_status(
    restore: &Restore,
    phase: RestorePhase,
    reason: &str,
    message: &str,
) -> serde_json::Value {
    restore_ready_status_on(
        restore,
        &existing_conditions(restore),
        phase,
        reason,
        message,
    )
}

/// True when the kstatus trio on `restore` already reflects `phase`'s outcome,
/// keyed on the one condition that is `True` for that outcome (`Ready` for
/// Completed, `Stalled` for Failed, `Reconciling` for in-flight). Checking the
/// distinctive condition suffices because [`io::set_ready`] always writes the
/// trio together. This is the terminal-gate heal's self-gate: checking the
/// PHASE alone is not enough, because the mover stamps the terminal phase
/// without conditions (so the conditions can still say `Reconciling` — or be
/// absent entirely — while the phase is already `Completed`).
pub(super) fn kstatus_settled_for(restore: &Restore, phase: &RestorePhase) -> bool {
    use crate::consts::{READY_CONDITION, RECONCILING_CONDITION, STALLED_CONDITION};
    let distinctive = match restore_ready_outcome(phase) {
        io::ReadyOutcome::Ready => READY_CONDITION,
        io::ReadyOutcome::Stalled => STALLED_CONDITION,
        io::ReadyOutcome::Reconciling => RECONCILING_CONDITION,
    };
    restore.status.as_ref().is_some_and(|s| {
        s.conditions
            .iter()
            .any(|c| c.type_ == distinctive && c.status == "True")
    })
}

/// The Restore's current status conditions (empty when no status yet).
pub(super) fn existing_conditions(restore: &Restore) -> Vec<Condition> {
    restore
        .status
        .as_ref()
        .map(|s| s.conditions.clone())
        .unwrap_or_default()
}

/// What the repository-readiness gate could learn about the repository a restore
/// will connect to (issue #393) — the return of `super::restore_repository_ref`.
///
/// The point of the enum is that "no repository ref" is THREE different
/// situations that the pre-#393 `Option<(RepositoryRef, String)>` collapsed into
/// one `None`, and only some of them may fall through the gate unverified:
///
/// - [`Self::Derived`] — the ref is known; the gate goes on to check readiness.
/// - [`Self::SnapshotRowMissing`] — a `snapshotRef` whose `Snapshot` CR does not
///   exist (yet). Deliberately falls through: the `waitTimeout` window exists
///   precisely to wait for that row, and `onMissingSnapshot: Fail` must be able
///   to fire for a typo'd ref. Parking here would break both.
/// - [`Self::ReferentMissing`] — a `fromPolicy` whose `SnapshotPolicy` does not
///   exist. Nothing downstream can wait for it usefully, and letting the gate
///   fall through stamps `status.waitStartedAt` against a repository nobody
///   verified — the #393 bug.
/// - [`Self::NotDerivable`] — the referent EXISTS but names no single repository
///   (a `Snapshot` with neither pin nor repository owner, a multi-repository
///   `fromPolicy` with no explicit selection, a raw `identity` source). That is a
///   spec problem, not a missing object: it falls through to the downstream
///   validation that fails closed and lists the valid choices. Parking would
///   hide a permanent misconfiguration behind a "waiting…" message.
///
/// **Match this enum EXHAUSTIVELY.** Never `matches!(…)` it and never add a
/// `_ =>` arm: the compiler's exhaustiveness check is the only thing that makes
/// a fifth shape decide, at compile time, whether it may spend a restore's wait
/// window. This is a COMPILER-ONLY guard: `cargo xtask check-phases` scans only
/// the `*Phase` enums in `kopiur-api`, so nothing but exhaustiveness protects it
/// — which is exactly why the rule is written down here (same convention as the
/// exhaustive `*ReplicationPhase::is_unknown` predicates in `kopiur_api`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RepoRefLookup {
    /// The repository ref, plus the namespace it resolves relative to.
    Derived(kopiur_api::common::RepositoryRef, String),
    /// `snapshotRef` naming a `Snapshot` CR that does not exist — the shape the
    /// `waitTimeout` window is FOR. The gate must not engage.
    SnapshotRowMissing,
    /// A referent object the repository ref is derived FROM does not exist.
    /// `namespace` is `None` for a cluster-scoped referent.
    ReferentMissing {
        /// The referent's kind, for the message (`SnapshotPolicy`, …).
        kind: &'static str,
        /// The namespace it was looked up in; `None` when cluster-scoped.
        namespace: Option<String>,
        /// The referent's name.
        name: String,
    },
    /// The referent exists but yields no single repository ref (or there is
    /// nothing to derive from at all): a spec problem for downstream validation.
    NotDerivable,
}

/// Classify a `snapshotRef` lookup: the fetched `Snapshot` (`None` ⇒ the row
/// does not exist) into a [`RepoRefLookup`]. Pure.
///
/// A missing ROW is [`RepoRefLookup::SnapshotRowMissing`] — a supported,
/// waited-for shape. A row that exists but carries no derivable repository
/// (neither `status.resolved.repository`, nor `spec.repository`, nor a
/// repository `ownerReference`) is [`RepoRefLookup::NotDerivable`]: the object
/// is there, so nothing will appear later to fix it.
pub(super) fn classify_snapshot_lookup(
    snapshot: Option<&kopiur_api::Snapshot>,
    snapshot_namespace: &str,
) -> RepoRefLookup {
    match snapshot {
        None => RepoRefLookup::SnapshotRowMissing,
        Some(snap) => match kopiur_api::snapshot::repository_ref_for(snap) {
            Some(rref) => RepoRefLookup::Derived(rref, snapshot_namespace.to_string()),
            None => RepoRefLookup::NotDerivable,
        },
    }
}

/// Classify a `fromPolicy` lookup: the fetched `SnapshotPolicy` (`None` ⇒ the
/// object does not exist) into a [`RepoRefLookup`]. Pure.
///
/// A missing POLICY is [`RepoRefLookup::ReferentMissing`] — the gate parks. A
/// policy that exists but fans out over several repositories with no explicit
/// selection is [`RepoRefLookup::NotDerivable`]: the gate cannot know which
/// repository to wait on and must never guess repository #1, so it falls through
/// to `resolve_restore_repository`, which fails closed listing the valid choices.
pub(super) fn classify_policy_lookup(
    policy: Option<&kopiur_api::SnapshotPolicy>,
    policy_namespace: &str,
    policy_name: &str,
) -> RepoRefLookup {
    match policy {
        None => RepoRefLookup::ReferentMissing {
            kind: "SnapshotPolicy",
            namespace: Some(policy_namespace.to_string()),
            name: policy_name.to_string(),
        },
        Some(cfg) => match kopiur_api::single_repository_ref(&cfg.spec) {
            Ok(rref) => RepoRefLookup::Derived(rref.clone(), policy_namespace.to_string()),
            Err(_) => RepoRefLookup::NotDerivable,
        },
    }
}

/// Message for a restore parked because a referent it derives its repository
/// from does not exist (issue #393). Pure so the text is unit-asserted.
///
/// Says what is missing (kind + namespaced name), why that blocks the restore,
/// that the `waitTimeout` window is deliberately NOT running meanwhile, and how
/// to clear it.
pub(super) fn referent_missing_restore_message(
    kind: &str,
    namespace: Option<&str>,
    name: &str,
) -> String {
    let target = match namespace {
        Some(ns) => format!("{ns}/{name}"),
        None => name.to_string(),
    };
    format!(
        "waiting for {kind} `{target}` to exist: the restore's repository is derived from it. \
         The waitTimeout clock (status.waitStartedAt) has not started yet. Fix: create the \
         {kind}, or point the Restore at one that exists."
    )
}

/// A stale [`crate::consts::RESTORE_REFERENT_AVAILABLE_CONDITION`] = `False`
/// left by an earlier park, flipped back to `True` — or `None` when there is
/// nothing to clear (the healthy wire never grows the condition). Pure.
///
/// Without this the park's gate condition outlives the park: the registry row is
/// age-independent, so `kubectl kopiur doctor` would keep reporting a restore
/// that has long since proceeded as blocked on a referent that has existed for
/// hours. Mirrors how the `MoverPermitted`/`CredentialsAvailable` gates clear.
pub(super) fn cleared_referent_conditions(restore: &Restore) -> Option<Vec<Condition>> {
    use crate::consts::{RESTORE_REFERENT_AVAILABLE_CONDITION, RESTORE_REFERENT_FOUND_REASON};
    let existing = existing_conditions(restore);
    if !existing
        .iter()
        .any(|c| c.type_ == RESTORE_REFERENT_AVAILABLE_CONDITION && c.status != "True")
    {
        return None;
    }
    Some(io::upsert_condition(
        &existing,
        RESTORE_REFERENT_AVAILABLE_CONDITION,
        true,
        RESTORE_REFERENT_FOUND_REASON,
        "the object the restore gets its repository from now exists",
        restore.metadata.generation,
    ))
}

/// `restore` with `conditions` substituted — the in-memory mirror of a status
/// patch this pass has ALREADY made, so the rest of the pass builds on what the
/// server now holds instead of the reconcile-start copy. Pure.
///
/// This is what keeps [`cleared_referent_conditions`] from starting a write
/// loop. Nearly every condition writer downstream of the readiness gate rebuilds
/// the array from the `restore` it was handed (a merge patch replaces the array
/// wholesale, so it has to), and four of them — the `MissingCaBundle`,
/// `MissingServiceAccount`, `PrivilegedMover` and `MissingCredentials` gate parks
/// in `run_restore_mover` — patch UNCONDITIONALLY. Against a reconcile-start copy
/// that still carries `ReferentAvailable=False`, a clear written earlier in the
/// same pass would be re-written back to `False` by that park, then cleared again
/// next pass: two resourceVersion-bumping writes per iteration, each waking the
/// watch, forever — for exactly the GitOps bring-up (repository up, credentials
/// Secret not yet) this feature exists to serve. Those parks are byte-identical
/// no-ops today ONLY because nothing writes conditions before them; carrying the
/// cleared copy forward preserves that.
pub(super) fn restore_with_conditions(restore: &Restore, conditions: Vec<Condition>) -> Restore {
    let mut carried = restore.clone();
    let mut status = carried.status.take().unwrap_or_default();
    status.conditions = conditions;
    carried.status = Some(status);
    carried
}

/// The `Restore` the rest of a reconcile pass must build on: the one the
/// reconcile was handed, or — when the readiness gate cleared a stale
/// `ReferentAvailable=False` — an owned copy carrying the cleared conditions.
///
/// A hand-written two-variant carrier rather than `Cow<'a, Restore>`, for one
/// concrete reason: `Restore` is a large struct, so a `Cow` stores the owned
/// variant INLINE and every value of the enum carrying it (here
/// [`super::RepositoryGate`], whose other variants are one `Action` each) grows
/// to that size — `clippy::large_enum_variant`, denied workspace-wide. Boxing
/// the whole `Cow` (clippy's suggestion) would allocate on the borrowed path
/// too, which is the overwhelmingly common one and must stay free. Boxing only
/// [`Self::Cleared`] keeps the carrier pointer-sized in both arms: the unchanged
/// path is still a bare borrow with no clone and no allocation, and the cleared
/// path pays one `Box` on top of a `Restore` clone it was already making.
///
/// [`Self::get`] is an exhaustive `match`, so a third carrier shape would have
/// to say which object the pass continues with.
#[derive(Debug)]
pub(super) enum CarriedRestore<'a> {
    /// Nothing was cleared: the reconcile's own `Restore`, borrowed.
    Unchanged(&'a Restore),
    /// The gate already wrote status this pass — it cleared a stale gate
    /// condition, or paused/resumed the `waitTimeout` window
    /// ([`wait_pause_patch`]): this copy mirrors that patch, and is what every
    /// later writer must rebuild from.
    Cleared(Box<Restore>),
}

impl CarriedRestore<'_> {
    /// The `Restore` to continue the pass with. Exhaustive.
    pub(super) fn get(&self) -> &Restore {
        match self {
            Self::Unchanged(restore) => restore,
            Self::Cleared(restore) => restore,
        }
    }
}

impl<'a> CarriedRestore<'a> {
    /// This carrier with the conditions [`cleared_referent_conditions`]
    /// produced substituted — itself unchanged (borrowed stays borrowed: the
    /// overwhelmingly common path pays no clone) when nothing was cleared, an
    /// owned copy carrying them when something was. Pure and TOTAL.
    ///
    /// The single construction site for the readiness gate's proceed payload,
    /// so the "cleared but continued from the stale copy" combination — the one
    /// that starts the alternating-write loop described on
    /// [`restore_with_conditions`] — has no place to be written. Composes with
    /// a carrier that is ALREADY owned (the wait-pause bookkeeping wrote
    /// first), so neither write is dropped. Both arms are unit-asserted.
    pub(super) fn with_conditions(self, cleared: Option<&[Condition]>) -> CarriedRestore<'a> {
        match cleared {
            None => self,
            Some(conditions) => CarriedRestore::Cleared(Box::new(restore_with_conditions(
                self.get(),
                conditions.to_vec(),
            ))),
        }
    }
}

/// Where the `waitTimeout` window is anchored: `status.waitStartedAt` once
/// [`super::ensure_wait_anchor`] has stamped it, else `created_epoch`.
///
/// The window opens when the restore can first actually PROCEED — its repository is
/// `Ready` and, for a `target.populator`, a PVC already claims it — not when the
/// Restore object happened to be created (#380). A standing GitOps `Restore` applied
/// long before its repository comes up (or long before anything claims it) would
/// otherwise spend the whole window parked on the readiness gate, and a `fromPolicy`
/// source — which defaults to `onMissingSnapshot: Continue` — would provision an EMPTY
/// volume on the very first pass that reaches resolution, exactly what `waitTimeout`
/// was configured to prevent.
///
/// The stamp can never SHORTEN the window below the creation-anchored one
/// (`created_epoch.max(..)`), so an anchor edited backwards by hand is inert: this
/// change is one-directional, windows only ever extend. Pure — the stamping (and the
/// "not open yet" case, which anchors at `now` rather than at creation) lives in
/// [`super::ensure_wait_anchor`].
pub(super) fn effective_wait_anchor(restore: &Restore, created_epoch: i64) -> i64 {
    restore
        .status
        .as_ref()
        .and_then(|s| s.wait_started_at.as_deref())
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
        .map_or(created_epoch, |at| created_epoch.max(at.timestamp()))
}

/// Whether a claim record still waits on its FIRST mover launch — the set a
/// suspended repository holds per claim (PR #706 review). Pure + exhaustive
/// over [`RestoreClaimPhase`].
///
/// The Restore-level gate ([`restore_awaiting_launch`]) cannot see a sibling
/// claim: once any claim launched, the populator's aggregate phase is
/// `Restoring`/`Completed` and the gate is skipped, so this per-claim answer is
/// what keeps a NEW claimant from launching against a paused repository. A
/// claim with a Job (in flight or done) is never held — existing work runs to
/// terminal — and neither is a claim past its mover: the deploy-or-restore
/// empty prime and the volume handover touch no repository.
pub(super) fn claim_awaiting_launch(prev: Option<&RestoreClaimStatus>) -> bool {
    let Some(prev) = prev else {
        return true;
    };
    if prev.job.is_some() {
        return false;
    }
    match prev.phase.as_ref() {
        None | Some(RestoreClaimPhase::Pending) => true,
        Some(
            RestoreClaimPhase::Populating
            | RestoreClaimPhase::Rebinding
            | RestoreClaimPhase::Populated
            | RestoreClaimPhase::AlreadyBound
            | RestoreClaimPhase::Failed,
        ) => false,
        // Never re-gate a phase this build cannot place: a newer operator may
        // already be past the launch.
        Some(RestoreClaimPhase::Unknown(_)) => false,
    }
}

/// What a populator pass holds its unlaunched claims behind: the repository is
/// suspended, or it is not `Ready`. Exhaustive: match it without a `_` arm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RepositoryHold {
    /// `spec.suspend: true` on the repository: a deliberate pause.
    Suspended {
        /// The repository the claim restores from.
        rref: kopiur_api::common::RepositoryRef,
        /// The namespace a namespaced `Repository` ref resolves in.
        base_ns: String,
    },
    /// The repository is not `Ready` (its backend is unreachable).
    NotReady {
        /// The repository the claim restores from.
        rref: kopiur_api::common::RepositoryRef,
        /// The namespace a namespaced `Repository` ref resolves in.
        base_ns: String,
    },
}

/// The parked reason + message for ONE populator claim held behind its
/// repository. Pure, exhaustive over [`RepositoryHold`].
pub(super) fn claim_repository_hold(hold: &RepositoryHold, claim: &str) -> (ClaimReason, String) {
    match hold {
        RepositoryHold::Suspended { rref, base_ns } => (
            ClaimReason::RepositorySuspended,
            format!(
                "populator: claiming PVC `{claim}` waits to start: {}",
                crate::io::repository_suspended_message(rref, base_ns)
            ),
        ),
        RepositoryHold::NotReady { rref, base_ns: _ } => (
            ClaimReason::RepositoryNotReady,
            format!(
                "populator: claiming PVC `{claim}` waits to start: {}",
                repository_not_ready_restore_message(&rref.name)
            ),
        ),
    }
}

/// Whether `status` holds a `waitTimeout` window a suspension would spend: the
/// Restore-level anchor, or an unlaunched, unsettled claim's anchor.
fn has_pausable_window(status: &kopiur_api::RestoreStatus) -> bool {
    status.wait_started_at.is_some()
        || status
            .claims
            .values()
            .any(|c| c.wait_started_at.is_some() && claim_awaiting_launch(Some(c)))
}

/// `anchor` moved forward by `by_secs`, as RFC3339 — `None` when the stored
/// anchor does not parse (it is then left for its reader to fall back on).
fn shifted_anchor(anchor: &str, by_secs: i64) -> Option<String> {
    let at = chrono::DateTime::parse_from_rfc3339(anchor).ok()?;
    Some((at + chrono::Duration::seconds(by_secs)).to_rfc3339())
}

/// **Pure.** The status merge patch that keeps a repository SUSPENSION from
/// spending an open `waitTimeout` window (PR #706 review), or `None` when there
/// is nothing to write.
///
/// The window is an absolute deadline anchored at `waitStartedAt`, and the
/// repository gate parks a waiting restore while its repository is suspended —
/// so without this a pause longer than the remaining window made the first
/// pass after the unsuspend apply `onMissingSnapshot` at once (for `fromPolicy`,
/// `Continue`: an empty volume). Two transitions:
///
/// - `suspended`, an open window, no pause recorded ⇒ stamp `waitPausedAt: now`.
///   Written once; every later suspended pass returns `None` (byte-stable).
/// - not `suspended`, a pause recorded ⇒ move the Restore-level anchor and
///   every unlaunched claim's anchor forward by `now - waitPausedAt`, and clear
///   the stamp. A claim whose Job already launched keeps the deadline it was
///   dispatched with; a settled claim is untouched.
///
/// Only a VERIFIED suspension pauses: the caller passes `suspended` only for an
/// `Available`/`Suspended` answer, so a not-Ready repository keeps the
/// pre-existing semantics.
pub(super) fn wait_pause_patch(
    status: Option<&kopiur_api::RestoreStatus>,
    suspended: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<serde_json::Value> {
    let status = status?;
    match (suspended, status.wait_paused_at.as_deref()) {
        (true, None) => has_pausable_window(status)
            .then(|| serde_json::json!({ "waitPausedAt": now.to_rfc3339() })),
        (true, Some(_)) | (false, None) => None,
        (false, Some(paused)) => {
            let mut patch = serde_json::json!({ "waitPausedAt": null });
            let Ok(paused) = chrono::DateTime::parse_from_rfc3339(paused) else {
                return Some(patch);
            };
            let by = (now.timestamp() - paused.timestamp()).max(0);
            if let Some(top) = status
                .wait_started_at
                .as_deref()
                .and_then(|a| shifted_anchor(a, by))
            {
                patch["waitStartedAt"] = serde_json::Value::String(top);
            }
            let claims: serde_json::Map<String, serde_json::Value> = status
                .claims
                .iter()
                .filter(|(_, c)| claim_awaiting_launch(Some(c)))
                .filter_map(|(name, c)| {
                    let moved = shifted_anchor(c.wait_started_at.as_deref()?, by)?;
                    Some((name.clone(), serde_json::json!({ "waitStartedAt": moved })))
                })
                .collect();
            if !claims.is_empty() {
                patch["claims"] = serde_json::Value::Object(claims);
            }
            Some(patch)
        }
    }
}

/// `restore` with a status merge `patch` applied — the in-memory mirror of a
/// status write this pass already made, so the rest of the pass (and the
/// fan-out's per-claim records, which carry `prev` fields forward) builds on
/// what the server now holds. Pure. A patch the typed status cannot hold leaves
/// the copy unchanged.
pub(super) fn restore_with_status_patch(restore: &Restore, patch: &serde_json::Value) -> Restore {
    let mut carried = restore.clone();
    let current = serde_json::to_value(&carried.status).unwrap_or(serde_json::Value::Null);
    let merged = io::apply_merge_patch(&current, patch);
    if let Ok(status) = serde_json::from_value(merged) {
        carried.status = Some(status);
    }
    carried
}

/// Where a Restore's `waitTimeout` window stands on this pass — the return of
/// [`super::ensure_wait_anchor`], carried to the one place that parks on it. Closed so the
/// "not open yet" state can never be silently reported as an ordinary snapshot wait: the
/// two park with different messages AND different cadences.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitWindow {
    /// Open, anchored at this epoch — `status.waitStartedAt` once stamped, else the
    /// Restore's creation (which is also what an unconfigured window reads, where nothing
    /// measures the anchor at all).
    Open(i64),
    /// Not opened: a `target.populator` with no PVC claiming it cannot proceed, so its
    /// window has not started. Anchored at `now`, so the full window always remains.
    AwaitingClaim(i64),
}

impl WaitWindow {
    /// The epoch this pass measures `waitTimeout` from.
    pub fn anchor(self) -> i64 {
        match self {
            Self::Open(at) | Self::AwaitingClaim(at) => at,
        }
    }
}

/// The `Ready`/`Resolved` message for a DIRECT-target restore whose per-PVC
/// kopia source path could not be derived (review wave 2, finding 9). Pure.
///
/// `ambiguity` is the api-level what/why/fix from
/// [`kopiur_api::expand::restore_source_path`], whose "fix" says to set
/// `source.fromPolicy.sourcePath`. That advice is right for a CLAIM (re-create
/// the PVC to re-arm it), but a direct-target `Restore` is one-shot: `Failed` is
/// terminal at the reconcile guard and a spec edit is never re-read, so this
/// wrapper states the only recovery that actually exists — a NEW `Restore` —
/// rather than promising one the reconciler will not honor.
pub fn direct_source_path_ambiguous_message(ambiguity: &str) -> String {
    format!(
        "{ambiguity} This Restore has failed and spec edits are not re-read: create a new \
         Restore with source.fromPolicy.sourcePath set."
    )
}

/// The sentence appended to a "no snapshot matched" outcome when the kopia
/// source path was DERIVED rather than set (review wave 2, finding 3c). Pure +
/// exhaustive over [`RestoreSource`].
///
/// `Some` only for a `fromPolicy` source with no `sourcePath` override — the
/// derivation (`kopiur_api::expand::restore_source_path`) is then what chose the
/// path, from the TARGET PVC's name for a selector policy. A restore of a
/// selector-policy member into a differently-named PVC therefore derives a path
/// the repository has never seen, and the honest `SnapshotNotFound` (or the
/// empty volume under `Continue`) it gets says nothing about WHY unless this
/// names the derived path and the override that fixes it. `recorded_path` is
/// the path this claim (or the top-level `resolved.identity`) recorded; absent
/// when resolution never got that far.
///
/// `None` for every other source: `snapshotRef` names a snapshot outright, and
/// `identity` spells its own path, so a miss there is not a derivation problem.
pub fn derived_source_path_hint(
    source: &RestoreSource,
    recorded_path: Option<&str>,
) -> Option<String> {
    let from_policy = match source {
        RestoreSource::FromPolicy(p) => p,
        RestoreSource::SnapshotRef(_) | RestoreSource::Identity(_) => return None,
    };
    if from_policy.source_path.is_some() {
        return None;
    }
    let path = match recorded_path.filter(|p| !p.is_empty()) {
        Some(p) => format!("the kopia source path `{p}` was derived from the policy"),
        None => "the kopia source path was derived from the policy".to_string(),
    };
    Some(format!(
        "Note: {path}, using the target PVC's name. If the data was backed up under another \
         PVC, set spec.source.fromPolicy.sourcePath (e.g. /pvc/<member>) on a new Restore, or \
         use `kubectl kopiur restore --from-policy <policy> --source-path /pvc/<member> ...`."
    ))
}

/// Append [`derived_source_path_hint`] to `message` when it applies. Pure.
pub fn with_derived_source_path_hint(
    message: String,
    source: &RestoreSource,
    recorded_path: Option<&str>,
) -> String {
    match derived_source_path_hint(source, recorded_path) {
        Some(hint) => format!("{message} {hint}"),
        None => message,
    }
}

/// How the mover's in-Job `onMissingSnapshot: Fail` outcome
/// (`kopiur_mover::error::MoverError::RestoreNoSnapshot`) begins on the wire —
/// its failure block classifies as the environmental `Unknown`, so the message
/// is the only signal. Pinned here and tripwired against the mover's `Display`
/// in the unit tests, so the two cannot drift silently.
pub const RESTORE_NO_SNAPSHOT_MESSAGE_PREFIX: &str = "no snapshot matched the restore source";

/// Whether a mover failure block says "no snapshot matched" — the deferred
/// (in-Job) `SnapshotNotFound`, which the controller only ever sees as a
/// `MoverJobFailed` claim with the mover's failure text. Pure.
pub fn mover_reported_no_snapshot(failure: Option<&kopiur_api::common::FailureBlock>) -> bool {
    failure.is_some_and(|f| f.message.starts_with(RESTORE_NO_SNAPSHOT_MESSAGE_PREFIX))
}

/// How to park a restore that is still inside (or has not yet started) its wait: the
/// condition `reason`, the actionable message, and the requeue cadence in seconds.
///
/// Exhaustive over [`WaitWindow`] because the two states are NOT interchangeable. An
/// unclaimed populator is the state that most often reaches here — resolution runs while a
/// populator is `AwaitingClaim` — and reporting it as an ordinary snapshot wait would point
/// the user at `status.waitStartedAt`, which is deliberately absent until a claim appears.
/// It also never resolves on its own, so it takes the awaiting-claim cadence (30s) rather
/// than the wait cadence (≤15s, and never past the deadline). Pure.
pub(super) fn wait_park_report(
    window: WaitWindow,
    wait_timeout: Option<&str>,
    remaining: u64,
) -> (&'static str, String, u64) {
    match window {
        WaitWindow::Open(_) => (
            crate::consts::WAITING_FOR_SNAPSHOT_REASON,
            format!(
                "no snapshot matched the restore source yet; waiting up to waitTimeout \
                 ({}) from status.waitStartedAt before applying onMissingSnapshot",
                wait_timeout.unwrap_or_default()
            ),
            remaining.clamp(1, 15),
        ),
        WaitWindow::AwaitingClaim(_) => (
            crate::consts::AWAITING_PVC_DATA_SOURCE_REF_REASON,
            "populator: no PVC references this Restore in spec.dataSourceRef yet, so the \
             waitTimeout clock has not started. Fix: Create the claiming PVC."
                .to_string(),
            30,
        ),
    }
}

/// The absolute instant (RFC3339) the `waitTimeout` window closes, given the anchor
/// [`effective_wait_anchor`] resolved — `None` when no (parseable) window is
/// configured. This is what the mover polls against, so an in-Job wait is stable
/// across pod retries and matches the controller-side wait exactly. Pure.
pub(super) fn wait_deadline_rfc3339(
    anchor_epoch: i64,
    wait_timeout: Option<&str>,
) -> Option<String> {
    let timeout = crate::snapshot_schedule::parse_go_duration(wait_timeout?)?;
    let secs = i64::try_from(timeout.as_secs()).ok()?;
    chrono::DateTime::from_timestamp(anchor_epoch.checked_add(secs)?, 0).map(|t| t.to_rfc3339())
}

/// Seconds left in the `waitTimeout` window that opened at `anchor_epoch` (see
/// [`effective_wait_anchor`]), or `None` when no (parseable) window is configured or it
/// has elapsed. Pure, clock-free — unit-tested without a cluster.
pub fn wait_remaining_secs(
    anchor_epoch: i64,
    wait_timeout: Option<&str>,
    now_epoch: i64,
) -> Option<u64> {
    let timeout = crate::snapshot_schedule::parse_go_duration(wait_timeout?)?;
    let deadline = anchor_epoch.saturating_add(timeout.as_secs().try_into().ok()?);
    (now_epoch < deadline).then(|| (deadline - now_epoch) as u64)
}

// --- #443: the fanned-out populator's per-claim decisions -------------------
//
// A populator `Restore` is claimed by EVERY PVC whose `spec.dataSourceRef` names
// it. Each claim gets its own prime PVC, mover `Job`, source path and record in
// `status.claims`; the Restore's own phase is the AGGREGATE over those records.
// Everything below is pure over the records alone, so the whole fan-out state
// machine is unit-tested without a cluster.

/// How one claim's phase counts toward the aggregate. Pure + exhaustive over
/// [`RestoreClaimPhase`], so a new claim phase has to declare which side of
/// "still working / settled / failed" it lands on before it compiles — the
/// classification the Restore's own phase, its kstatus trio and the reaper all
/// rest on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimClass {
    /// Not settled: still waiting, populating, or rebinding.
    InFlight,
    /// The claim is bound to the volume this restore populated.
    Populated,
    /// The claim was already bound, so there was nothing to populate (#233).
    AlreadyBound,
    /// The claim terminally failed.
    Failed,
}

/// Classify one claim record's phase. An absent phase is a record the controller
/// has observed but not yet driven — in flight, never settled.
pub fn claim_class(phase: Option<&RestoreClaimPhase>) -> ClaimClass {
    match phase {
        None
        | Some(
            RestoreClaimPhase::Pending
            | RestoreClaimPhase::Populating
            | RestoreClaimPhase::Rebinding,
        ) => ClaimClass::InFlight,
        Some(RestoreClaimPhase::Populated) => ClaimClass::Populated,
        Some(RestoreClaimPhase::AlreadyBound) => ClaimClass::AlreadyBound,
        Some(RestoreClaimPhase::Failed) => ClaimClass::Failed,
        // A phase this build cannot read is never reported as settled: a newer
        // operator may still be driving it, and calling the Restore `Completed`
        // over it would tell `kubectl wait`/Flux a restore landed that did not.
        Some(RestoreClaimPhase::Unknown(_)) => ClaimClass::InFlight,
    }
}

/// The counted shape of a claims map — what [`claims_summary`] renders and what
/// [`aggregate_phase`] decides from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClaimTally {
    /// How many claims there are in total.
    pub total: usize,
    /// How many are `Populated`.
    pub populated: usize,
    /// How many were already bound (a truthful no-op, #233).
    pub already_bound: usize,
    /// Names of the claims not settled yet, in map (name) order.
    pub in_flight: Vec<String>,
    /// Of those, how many have a mover actually running (`Populating`) or a
    /// rebind outstanding (`Rebinding`) — the difference between the Restore
    /// reporting `Restoring` and reporting `Pending`.
    pub active: usize,
    /// `(claim, reason)` for each failed claim, in map order.
    pub failed: Vec<(String, String)>,
}

/// Where a fanned-out populator stands, over all of its claims.
///
/// Closed and matched exhaustively because the four states drive different
/// phases, different cadences and different work: [`Self::NoClaims`] is the
/// standing GitOps populator nothing has claimed yet (its wait window has not
/// even opened); [`Self::Failed`] stalls the Restore while siblings keep going;
/// [`Self::AllSettled`] is the only state that may skip the PV LIST.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimsAggregate {
    /// No PVC claims this populator yet.
    NoClaims,
    /// At least one claim terminally failed.
    Failed(ClaimTally),
    /// Nothing failed and at least one claim is still working.
    InFlight(ClaimTally),
    /// Every claim reached a terminal state and none failed.
    AllSettled(ClaimTally),
}

impl ClaimsAggregate {
    /// The tally behind this aggregate; `None` only for [`Self::NoClaims`].
    /// Exhaustive.
    pub fn tally(&self) -> Option<&ClaimTally> {
        match self {
            Self::NoClaims => None,
            Self::Failed(t) | Self::InFlight(t) | Self::AllSettled(t) => Some(t),
        }
    }
}

/// Fold the per-claim records into the whole restore's state. Pure.
pub fn aggregate_claims(
    claims: &std::collections::BTreeMap<String, RestoreClaimStatus>,
) -> ClaimsAggregate {
    if claims.is_empty() {
        return ClaimsAggregate::NoClaims;
    }
    let mut tally = ClaimTally {
        total: claims.len(),
        ..Default::default()
    };
    for (name, record) in claims {
        match claim_class(record.phase.as_ref()) {
            ClaimClass::InFlight => {
                tally.in_flight.push(name.clone());
                if claim_is_active(record.phase.as_ref()) {
                    tally.active += 1;
                }
            }
            ClaimClass::Populated => tally.populated += 1,
            ClaimClass::AlreadyBound => tally.already_bound += 1,
            ClaimClass::Failed => tally.failed.push((
                name.clone(),
                record
                    .reason
                    .clone()
                    .unwrap_or_else(|| "Failed".to_string()),
            )),
        }
    }
    if !tally.failed.is_empty() {
        return ClaimsAggregate::Failed(tally);
    }
    if !tally.in_flight.is_empty() {
        return ClaimsAggregate::InFlight(tally);
    }
    ClaimsAggregate::AllSettled(tally)
}

/// Whether this claim has work actually in flight (a mover running or a rebind
/// outstanding), as opposed to merely waiting. Pure + exhaustive.
fn claim_is_active(phase: Option<&RestoreClaimPhase>) -> bool {
    match phase {
        Some(RestoreClaimPhase::Populating | RestoreClaimPhase::Rebinding) => true,
        None
        | Some(
            RestoreClaimPhase::Pending
            | RestoreClaimPhase::Populated
            | RestoreClaimPhase::AlreadyBound
            | RestoreClaimPhase::Failed,
        ) => false,
        // Never claimed as active: an unreadable phase must not make the Restore
        // report `Restoring` when nothing of ours is running.
        Some(RestoreClaimPhase::Unknown(_)) => false,
    }
}

/// The `Restore`'s own phase, given where its claims stand. Pure + exhaustive
/// over [`ClaimsAggregate`], so kstatus (via the unchanged
/// [`restore_ready_outcome`]) follows automatically.
///
/// `InFlight` splits: `Restoring` once a mover is actually running or a rebind is
/// outstanding, `Pending` while every unsettled claim is merely waiting (for a
/// scheduling hint, the repository, or the source snapshot) — the same
/// distinction the single-claim path drew before #443.
pub fn aggregate_phase(aggregate: &ClaimsAggregate) -> RestorePhase {
    // Every payload is BOUND, never `(_)`: an arm-initial wildcard in a match
    // that yields a phase is exactly the shape `cargo xtask check-phases` rule B
    // exists to catch (#351's `_ => continue` over `SnapshotPhase::Unchanged`).
    match aggregate {
        ClaimsAggregate::NoClaims => RestorePhase::Pending,
        ClaimsAggregate::Failed(failed) => {
            debug_assert!(!failed.failed.is_empty());
            RestorePhase::Failed
        }
        ClaimsAggregate::InFlight(tally) if tally.active > 0 => RestorePhase::Restoring,
        ClaimsAggregate::InFlight(waiting) => {
            debug_assert_eq!(waiting.active, 0);
            RestorePhase::Pending
        }
        ClaimsAggregate::AllSettled(settled) => {
            debug_assert!(settled.in_flight.is_empty() && settled.failed.is_empty());
            RestorePhase::Completed
        }
    }
}

/// The `(reason, message)` for the Restore's Ready/Stalled condition, given the
/// aggregate. Pure so the text a human acts on is unit-asserted.
///
/// The reason is a STABLE string per aggregate state, never the failing claim's
/// own reason: the condition would otherwise churn (and re-bump
/// `resourceVersion`) every time a different claim failed. Per-claim detail goes
/// in the message, and in `status.claims`.
pub fn claims_summary(aggregate: &ClaimsAggregate) -> (&'static str, String) {
    use crate::consts::{
        AWAITING_PVC_DATA_SOURCE_REF_REASON, POPULATING_PRIME_PVC_REASON,
        RESTORE_CLAIM_FAILED_REASON, RESTORE_POPULATED_REASON,
    };
    let Some(tally) = aggregate.tally() else {
        return (
            AWAITING_PVC_DATA_SOURCE_REF_REASON,
            "populator: no PVC references this Restore in spec.dataSourceRef yet, so the \
             waitTimeout clock has not started. Fix: Create the claiming PVC."
                .to_string(),
        );
    };
    // "settled", not "populated": `already_bound` claims are settled successes
    // that populated nothing (#233), so counting only `populated` against the
    // total renders a healthy all-no-op restore as "0/1" beside `Ready=True`,
    // which reads as a contradiction. The breakdown follows on the same line.
    let settled = tally.populated + tally.already_bound;
    let mut message = format!("{}/{} claims settled", settled, tally.total);
    if tally.populated > 0 {
        message.push_str(&format!("; populated: {}", tally.populated));
    }
    if tally.already_bound > 0 {
        message.push_str(&format!("; already bound: {}", tally.already_bound));
    }
    if !tally.in_flight.is_empty() {
        // "in flight", not "populating": this list also carries `Pending` claims
        // (one parked on `AwaitingPodSchedule`, say), and reporting a claim that
        // has not started as "populating" sends the reader looking for a mover
        // Job that does not exist.
        message.push_str(&format!("; in flight: {}", tally.in_flight.join(", ")));
    }
    if !tally.failed.is_empty() {
        let failed: Vec<String> = tally
            .failed
            .iter()
            .map(|(name, reason)| format!("{name} ({reason})"))
            .collect();
        message.push_str(&format!("; failed: {}", failed.join(", ")));
        message.push_str(
            ". Other claims continue. Fix: resolve the cause, then re-create the failed claiming \
             PVC to retry it.",
        );
    }
    let reason = match aggregate {
        ClaimsAggregate::NoClaims => AWAITING_PVC_DATA_SOURCE_REF_REASON,
        ClaimsAggregate::Failed(failed) => {
            debug_assert!(!failed.failed.is_empty());
            RESTORE_CLAIM_FAILED_REASON
        }
        ClaimsAggregate::InFlight(in_flight) => {
            debug_assert!(!in_flight.in_flight.is_empty());
            POPULATING_PRIME_PVC_REASON
        }
        ClaimsAggregate::AllSettled(settled) => {
            debug_assert!(settled.in_flight.is_empty());
            RESTORE_POPULATED_REASON
        }
    };
    (reason, message)
}

/// The prime PVC name for a claimant uid. ONE spelling, because the reaper has
/// to name the same object the driver created, and the legacy-adoption rule
/// reads it back off a LIST.
pub fn prime_pvc_name(consumer_uid: &str) -> String {
    format!("prime-{consumer_uid}")
}

/// Whether a restore mover `Job`'s NAME is re-used across runs.
///
/// Closed (and not a `bool`) because the two answers change how a TERMINATING
/// Job is read, and getting that backwards loses data either way: treat a
/// re-used name as fresh and a reaped-then-re-populated claim reads the outgoing
/// Job's `Succeeded` as its own, rebinding a still-empty prime; treat a fresh
/// name as re-used and a direct restore's TTL-reaped Job has its outcome dropped
/// and the whole restore re-runs over a target the workload may already be
/// writing to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobNameReuse {
    /// One run, one name — a direct restore (`{restore}`) or a per-claim
    /// populate (`{restore}-populate-{short_hash(uid)}`, #443). A terminating Job
    /// under this name IS this run's, and its mover writes
    /// `status.claims.<pvc>`.
    Fresh,
    /// The pre-#443 shared populate name `{restore}-populate`, reached only when
    /// driving a claim adopted from a legacy status. A terminating Job under it
    /// may belong to a PREVIOUS claim, so wait for the delete to land and create
    /// a fresh one — and its mover, which has no `claimKey`, pins the TOP-LEVEL
    /// `status.resolved`.
    LegacyShared,
}

/// The `status.resolved` a finalizing claim may read, in preference order.
/// Pure + exhaustive over [`JobNameReuse`].
///
/// A `Fresh` claim's mover writes `status.claims.<pvc>.resolved` and nothing
/// else, so it reads its own record and NEVER the top level — that is C1's
/// `resolved_at` no-fallback rule, and relaxing it would let one claim inherit a
/// sibling's (or a legacy) pin and report the wrong snapshot.
///
/// A `LegacyShared` claim is the one exception, and it is why this function
/// exists (#443 review item 5): the adopted `{restore}-populate` Job's work spec
/// carries no `claimKey`, so when its DEFERRED source resolves the mover pins
/// the TOP-LEVEL `status.resolved`. Adoption snapshots that field exactly once —
/// on the first post-upgrade pass, when it is typically still unpinned — so
/// without this fallback the finalize would read `None` and record
/// `NoSnapshotContinue` / "provisioned an empty volume" over a restore that
/// genuinely ran.
pub fn claim_finalize_pin(
    reuse: JobNameReuse,
    claim_pin: Option<kopiur_api::restore::ResolvedRestore>,
    prev_pin: Option<kopiur_api::restore::ResolvedRestore>,
    top_level: Option<kopiur_api::restore::ResolvedRestore>,
) -> Option<kopiur_api::restore::ResolvedRestore> {
    let own = claim_pin.or(prev_pin);
    match reuse {
        JobNameReuse::Fresh => own,
        JobNameReuse::LegacyShared => own.or(top_level),
    }
}

/// Whether a SETTLED claim's leftover populate artifacts may be swept on the
/// steady pass. Pure + exhaustive over the record's phase.
///
/// This is NARROWER than [`claim_artifacts_reapable`] on purpose, and the
/// difference is the #443 review's item 2. The steady sweep exists for ONE
/// shape: a `Populated`/`AlreadyBound` claim whose finalize crashed between
/// stripping the PV annotation and deleting the prime, leaving an orphan nothing
/// else will collect.
///
/// A **`Failed`** claim's artifacts are emphatically NOT that. Its record names
/// its mover `Job` and tells the user to read the Job/pod logs; restore movers
/// carry no TTL, so pre-#443 that Job (and the partially-written prime) survived
/// until the user acted, because `Failed` was terminal at the reconcile guard.
/// Sweeping them 120 s later would delete the evidence the message points at.
/// They are reclaimed when the claim is re-armed or its record is dropped — i.e.
/// when the user deletes and re-creates the claiming PVC, which is exactly the
/// documented remedy.
pub fn settled_artifacts_reapable(record: &RestoreClaimStatus) -> bool {
    match record.phase.as_ref() {
        Some(RestoreClaimPhase::Populated | RestoreClaimPhase::AlreadyBound) => {
            claim_artifacts_reapable(record.reason.as_deref())
        }
        Some(RestoreClaimPhase::Failed) => false,
        // Not reachable: `claim_drive` only answers `Settled` for a phase that
        // `RestoreClaimPhase::is_terminal` accepts, which is exactly the three
        // arms above. Encoded as "leave it alone" rather than a panic — a
        // hand-patched status must not be able to crash the reconcile loop, and
        // never touching an artifact is the safe answer to a state we did not
        // predict.
        None
        | Some(
            RestoreClaimPhase::Pending
            | RestoreClaimPhase::Populating
            | RestoreClaimPhase::Rebinding
            | RestoreClaimPhase::Unknown(_),
        ) => false,
    }
}

/// Whether `status` looks like it was written by a PRE-fan-out operator at all —
/// the gate on legacy adoption (#443 review item 8).
///
/// Without it, a brand-new `Restore`'s very first claim would "adopt" the
/// `Pending`/`AwaitingPvcDataSourceRef` park a zero-claim pass just wrote,
/// spending a `{restore}-populate` Job GET and logging that a pre-fan-out status
/// was adopted when none existed. The two real legacy signals are a pinned
/// top-level `status.resolved` (which only the pre-fan-out path ever wrote) and
/// a phase past resolution.
///
/// `status.target.pvcPrime` is deliberately NOT a signal: the zero-claim park
/// writes the sentinel `awaiting-claim` there on every new populator.
pub fn is_legacy_populator_status(status: &kopiur_api::RestoreStatus) -> bool {
    if !status.claims.is_empty() {
        return false;
    }
    if status.resolved.is_some() {
        return true;
    }
    // Exhaustive: a new phase has to decide whether reaching it implies the
    // pre-fan-out driver ran.
    match status.phase.as_ref() {
        Some(RestorePhase::Restoring | RestorePhase::Completed | RestorePhase::Failed) => true,
        None | Some(RestorePhase::Pending | RestorePhase::Resolving) => false,
        // A phase this build cannot read is not evidence of a LEGACY write — it
        // is evidence of a NEWER one, which would have written `claims`.
        Some(RestorePhase::Unknown(_)) => false,
    }
}

/// Why this pass adopts (or does not adopt) a pre-fan-out status into
/// `status.claims`. The gate on [`super::adopt_legacy_claims`], pure and
/// exhaustive (#443 final review, Important 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyAdoption {
    /// The status itself is a pre-fan-out write — a pinned top-level
    /// `resolved`, or a phase past resolution. See
    /// [`is_legacy_populator_status`].
    PreFanoutStatus,
    /// The status says nothing, but a LIVE `prime-<uid>` this `Restore` owns
    /// stands for a LIVE claimant: the old operator got as far as creating the
    /// prime (and, right behind it, the `{restore}-populate` Job) and was
    /// terminated before it could write `Restoring`.
    InFlightPrime,
    /// No evidence of a pre-fan-out pass. Drive every claim fresh.
    No,
}

/// Whether to adopt a pre-fan-out status, and on what evidence. Pure.
///
/// [`is_legacy_populator_status`] alone is not enough. The pre-#443 pass was
/// `ensure_prime_pvc` → `run_restore_mover` (creates `{restore}-populate`) →
/// `patch_status(Restoring)`. A `helm upgrade` rollout terminates the old
/// operator at an ARBITRARY instant, not only on a crash — so an in-flight
/// populate is routinely left with the prime and the Job created and the status
/// still `Pending`/`AwaitingPvcDataSourceRef`, with no top-level `resolved`.
/// Gating on the status alone skips adoption there, drives the claim `Fresh`,
/// and launches a SECOND mover under `populate_job_name(uid)` into the very
/// prime `{restore}-populate` is still writing: two kopia restores into one
/// filesystem, which is what [`super::JobNameReuse::LegacyShared`] exists to
/// prevent.
///
/// A live prime is the sound second signal. `status.target.pvcPrime` is NOT:
/// the pre-fan-out driver only ever wrote the literal `awaiting-claim` sentinel
/// there, so "set and not the sentinel" is never true for a legacy object.
/// Legacy primes carry the same `op=restore-populate` label and `Restore`
/// ownerRef as new ones, so they are already in `claimants.primes`, and the
/// prime name is uid-keyed — so requiring a LIVE claimant for it distinguishes
/// an in-flight handshake from an orphan the reaper should collect.
///
/// Over-adopting on this signal is harmless: a NEW-code prime caught in its own
/// `ensure_prime_pvc`→patch window seeds a `Pending` record with the live uid
/// and no legacy Job, which drives `Fresh` under its per-uid name exactly as
/// before.
pub fn legacy_adoption(
    status: &kopiur_api::RestoreStatus,
    consumers: &[PersistentVolumeClaim],
    live_primes: &std::collections::BTreeSet<String>,
) -> LegacyAdoption {
    use kube::ResourceExt;
    // Anything already fanned out is emphatically not legacy. (Checked here as
    // well as inside `is_legacy_populator_status`, because the prime signal
    // below would otherwise fire on every ordinary in-flight fan-out pass.)
    if !status.claims.is_empty() {
        return LegacyAdoption::No;
    }
    if is_legacy_populator_status(status) {
        return LegacyAdoption::PreFanoutStatus;
    }
    if consumers.iter().any(|c| {
        c.uid()
            .is_some_and(|uid| live_primes.contains(&prime_pvc_name(&uid)))
    }) {
        return LegacyAdoption::InFlightPrime;
    }
    LegacyAdoption::No
}

/// Which claimant a LEGACY (pre-fan-out) status belongs to — the one claim the
/// old single-claim driver was actually about. Pure.
///
/// Nothing records it: the pre-fan-out code took the first LIST hit. So it is
/// inferred, in order:
///
/// 1. **A surviving `prime-<uid>`.** The prime is uid-keyed, so this names the
///    claim mid-handshake exactly, bound or not.
/// 2. **Exactly one BOUND claimant.** Only a bound claim can have been
///    populated, and the old driver could only ever populate one — so with a
///    single bound claimant it is unambiguous however many claimants there are.
///    This is the #443 reporter's own post-upgrade state (N claimants, one
///    populated): adopting nothing there relabels the populated PVC
///    `TargetAlreadyBound` — "no restore ran, delete the PVC" — over the volume
///    holding the restored data.
///
/// A LONE claimant that is UNBOUND is deliberately NOT adopted. Pre-#443 that
/// shape (a `Completed` populator whose claim was deleted and re-applied) was
/// re-populated on the next pass; adopting `Populated` onto it would settle a
/// claim that never got its volume.
pub fn legacy_claimant<'a>(
    consumers: &'a [PersistentVolumeClaim],
    live_primes: &std::collections::BTreeSet<String>,
) -> Option<&'a PersistentVolumeClaim> {
    use kube::ResourceExt;
    if let Some(mid_handshake) = consumers.iter().find(|c| {
        c.uid()
            .is_some_and(|uid| live_primes.contains(&prime_pvc_name(&uid)))
    }) {
        return Some(mid_handshake);
    }
    let mut bound = consumers.iter().filter(|c| pvc_is_bound(c));
    match (bound.next(), bound.next()) {
        (Some(only_bound), None) => Some(only_bound),
        // Zero bound (nothing was ever populated) or several (the old driver
        // could not have populated more than one, so the extras were bound by
        // something else and we cannot tell which is ours): adopt nothing and
        // let every claimant drive fresh.
        (None, _) | (Some(_), Some(_)) => None,
    }
}

/// The `status.target.pvcPrime` value a zero-claim populator parks with. It is a
/// SENTINEL, not a prime name — the pre-fan-out driver never wrote a real
/// `prime-<uid>` there — which is why it is neither an adoption signal
/// ([`legacy_adoption`]) nor a value worth copying into a claim record
/// ([`adopt_legacy_claim`]).
pub const AWAITING_CLAIM_SENTINEL: &str = "awaiting-claim";

/// The status body for a populator `Restore` that NOTHING claims: the
/// Restore-level `AwaitingClaim=True` park, plus an explicit JSON `null` for
/// every claim record whose claimant is gone. Pure.
///
/// The nulls are the whole point (#443 review item 1). The pre-fix zero-claimant
/// branch wrote the park and dropped the reaper's `gone` list on the floor, so
/// the stale records survived — and the next pass, 30 s later, re-reaped them
/// and re-published `OrphanedPrimePvcReaped`, forever, for every app torn down
/// with its populator left standing. Writing the nulls in the SAME patch makes
/// the second pass a server-side no-op under
/// [`crate::io::status_merge_patch_is_noop`].
///
/// `target.pvcPrime: awaiting-claim` is the pre-#443 sentinel, kept verbatim so
/// the zero-claim surface consumers already watch does not change.
pub fn awaiting_claim_status(
    restore: &Restore,
    reason: &str,
    message: &str,
    gone: &[String],
) -> serde_json::Value {
    let conditions = io::upsert_condition(
        &existing_conditions(restore),
        "AwaitingClaim",
        true,
        reason,
        message,
        restore.metadata.generation,
    );
    let mut status =
        restore_ready_status_on(restore, &conditions, RestorePhase::Pending, reason, message);
    // `pvcRef: null` clears a single-claim mirror's: a merge patch merges objects
    // key by key, so writing only `pvcPrime` would leave the departed claim
    // advertised as this Restore's target beside the sentinel.
    status["target"] = serde_json::json!({
        "pvcPrime": AWAITING_CLAIM_SENTINEL,
        "pvcRef": serde_json::Value::Null,
    });
    if !gone.is_empty() {
        let mut nulls = serde_json::Map::new();
        for claim in gone {
            nulls.insert(claim.clone(), serde_json::Value::Null);
        }
        status["claims"] = serde_json::Value::Object(nulls);
        // Wave 2, finding 6: the LAST record leaves with the mirror it fed.
        // `is_legacy_populator_status` reads "empty `claims` + a top-level
        // `resolved`" as a pre-fan-out status, so a departed single claim's
        // mirrored pin would be ADOPTED by the next claimant — a brand-new PVC
        // handed a dead claim's decision. Nulled in the same patch as the record
        // (never on a park that drops nothing, which is the only shape a genuine
        // legacy status can present here), so a present `resolved` beside an
        // empty `claims` can only mean the pre-fan-out driver wrote it.
        status["resolved"] = serde_json::Value::Null;
    }
    status
}

/// Whether a fan-out pass has nothing observable left to do — the gate on
/// SKIPPING the cluster-wide `PersistentVolume` LIST, which is the expensive
/// read on this path. Pure.
///
/// Quiet means: no record to drop, every claim `Settled`, and no prime of any of
/// them still standing. A prime that will NEVER be reaped (a hijacked populate's,
/// kept on purpose — [`claim_artifacts_reapable`]) counts as absent: otherwise it
/// would buy one cluster-wide LIST every 600 s, forever, for a claim whose
/// artifacts nothing will ever collect.
///
/// `live` is `(claim name, claimant uid)` in the pass's drive order, paired with
/// `plans` positionally.
pub fn pass_is_all_quiet(
    gone: &[String],
    plans: &[ClaimDrive],
    live: &[(String, String)],
    prev: &std::collections::BTreeMap<String, RestoreClaimStatus>,
    live_primes: &std::collections::BTreeSet<String>,
) -> bool {
    gone.is_empty()
        && plans.iter().all(|d| *d == ClaimDrive::Settled)
        && live.iter().all(|(claim, uid)| {
            !live_primes.contains(&prime_pvc_name(uid))
                || !claim_artifacts_reapable(prev.get(claim).and_then(|r| r.reason.as_deref()))
        })
}

/// The end-of-pass status body for a fanned-out populator: the AGGREGATE phase,
/// the kstatus trio, `AwaitingClaim=False`, and every claim merge — plus an
/// explicit `null` for each record whose claimant is gone. Pure.
///
/// ONE body per pass, built in ONE place, because the fan-out has N claims and
/// only one conditions array: a per-claim `conditions` patch would replace that
/// array wholesale and erase the sibling written moments earlier (the
/// condition-writers-clobber class). Per-claim detail lives under `claims.<pvc>`
/// via [`claim_merge_body`], which never names a mover-owned key.
///
/// `base` is the conditions array to build on, and the caller MUST pass the LIVE one
/// ([`io::live_conditions`]): this body is the LAST write of the pass, but by the time it is
/// built `run_restore_mover` has already written into the same array from inside
/// `drive_one_claim` — the `CredentialsAvailable` clear and the #464 inherit heal. Seeded
/// from `restore.status` instead, this patch replaces the array and resurrects the values
/// those writers had just cleared, on every pass, forever. A parameter rather than a live
/// re-read in here so the function stays pure (and so the generations below keep coming from
/// the OBSERVED object, not from a live copy whose spec this pass never reconciled).
pub fn fanout_status(
    restore: &Restore,
    base: &[Condition],
    prev: &std::collections::BTreeMap<String, RestoreClaimStatus>,
    next: &std::collections::BTreeMap<String, RestoreClaimStatus>,
    gone: &[String],
) -> serde_json::Value {
    let mirror = claims_mirror(next);
    let (reason, message) = mirrored_report(&mirror, next);
    let mut conditions = io::upsert_condition(
        base,
        "AwaitingClaim",
        false,
        crate::consts::CLAIMS_OBSERVED_REASON,
        "at least one PVC references this Restore; see status.claims for each claim",
        restore.metadata.generation,
    );
    if let Some((met, resolved_reason)) = mirrored_resolved_condition(&mirror) {
        conditions = io::upsert_condition(
            &conditions,
            "Resolved",
            met,
            resolved_reason,
            &message,
            restore.metadata.generation,
        );
    }
    let mut status = restore_ready_status_on(
        restore,
        &conditions,
        aggregate_phase(&aggregate_claims(next)),
        &reason,
        &message,
    );
    apply_claims_mirror(&mut status, &mirror, prev, gone);
    let mut merges = serde_json::Map::new();
    for (claim, record) in next {
        merges.insert(claim.clone(), claim_merge_body(prev.get(claim), record));
    }
    for claim in gone {
        merges.insert(claim.clone(), serde_json::Value::Null);
    }
    status["claims"] = serde_json::Value::Object(merges);
    status
}

/// How a fanned-out populator's per-claim state reaches the TOP-LEVEL `Restore`
/// status. Pure model, matched exhaustively wherever it is consumed.
///
/// The overwhelmingly common populator is a ONE-PVC app, and for it the
/// `Restore` simply IS that claim: `status.resolved`, `status.target` and the
/// `Ready`/`Resolved` conditions are the claim's, verbatim. That is not a
/// convenience — it is the published contract. `docs/src/content/docs/restores.mdx` promises the
/// deploy-or-restore decision is pinned to `status.resolved`, and
/// `kubectl kopiur restore` / `kubectl kopiur status` read exactly that field.
/// #443 moved the pin under `status.claims.<pvc>.resolved` and broke both.
///
/// With SEVERAL claims there is no single answer, so the top-level `resolved`
/// and `target` are CLEARED (an explicit `null`, in case an earlier single-claim
/// pass mirrored them) and the conditions carry the aggregate
/// [`claims_summary`]. `status.claims` is authoritative there, and only there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimsMirror<'a> {
    /// Nothing claims this populator. The zero-claim park
    /// ([`awaiting_claim_status`]) owns that surface; this variant exists so the
    /// mirror is TOTAL over a claims map rather than assuming at least one.
    NoClaims,
    /// Exactly one claim — the Restore is that claim.
    Single {
        /// The claiming PVC's name.
        claim: &'a str,
        /// Its record, mirrored onto the top-level status.
        record: &'a RestoreClaimStatus,
    },
    /// Several claims: no single top-level answer exists.
    Many,
}

/// Classify a claims map for [`ClaimsMirror`]. Pure.
pub fn claims_mirror(
    claims: &std::collections::BTreeMap<String, RestoreClaimStatus>,
) -> ClaimsMirror<'_> {
    let mut iter = claims.iter();
    match (iter.next(), iter.next()) {
        (None, _) => ClaimsMirror::NoClaims,
        (Some((claim, record)), None) => ClaimsMirror::Single { claim, record },
        (Some(_), Some(_)) => ClaimsMirror::Many,
    }
}

/// The `(reason, message)` the top-level `Ready`/`Stalled` condition carries.
/// Pure + exhaustive over [`ClaimsMirror`].
///
/// A single claim reports its OWN reason and message — `TargetAlreadyBound` with
/// its "nothing to populate, here is the fix" text, `NoSnapshotContinue`,
/// `RestoreSucceeded` — because for a one-PVC populator that IS the Restore's
/// outcome, and both the docs and four e2e regressions key on it. A record that
/// carries neither falls back to the aggregate rather than reporting nothing.
pub fn mirrored_report(
    mirror: &ClaimsMirror<'_>,
    claims: &std::collections::BTreeMap<String, RestoreClaimStatus>,
) -> (String, String) {
    let aggregate = || {
        let (reason, message) = claims_summary(&aggregate_claims(claims));
        (reason.to_string(), message)
    };
    match mirror {
        ClaimsMirror::NoClaims | ClaimsMirror::Many => aggregate(),
        ClaimsMirror::Single { record, .. } => match (&record.reason, &record.message) {
            (Some(reason), Some(message)) => (reason.clone(), message.clone()),
            // Half a record (hand-patched, or observed before the controller
            // wrote it): the aggregate is always well-formed.
            (Some(_) | None, _) => aggregate(),
        },
    }
}

/// The top-level `Resolved` domain condition a MIRRORED single claim also
/// carries — `Some((met, reason))` — or `None` when the claim's state says
/// nothing about source resolution. Pure + exhaustive over [`ClaimReason`].
///
/// This restores the pre-#443 populator surface exactly: a deploy-or-restore
/// that came up empty is self-describing (`Resolved=True/NoSnapshotContinue`)
/// rather than silently claiming data was written, and everything that BLOCKS
/// resolution reports `Resolved=False` under the blocker's own reason.
pub fn mirrored_resolved_condition(mirror: &ClaimsMirror<'_>) -> Option<(bool, &'static str)> {
    let record = match mirror {
        ClaimsMirror::NoClaims | ClaimsMirror::Many => return None,
        ClaimsMirror::Single { record, .. } => record,
    };
    match ClaimReason::parse(record.reason.as_deref()?)? {
        // Resolution ran and deliberately chose "no snapshot": say so, or an
        // empty volume looks like a restore that wrote data.
        ClaimReason::NoSnapshotContinue => Some((true, ClaimReason::NoSnapshotContinue.as_str())),
        // Resolution is blocked, or refused. Each keeps its own reason so
        // `kubectl describe` names the real blocker.
        ClaimReason::WaitingForSnapshot => Some((false, ClaimReason::WaitingForSnapshot.as_str())),
        ClaimReason::SnapshotNotFound => Some((false, ClaimReason::SnapshotNotFound.as_str())),
        ClaimReason::SourcePathAmbiguous => {
            Some((false, ClaimReason::SourcePathAmbiguous.as_str()))
        }
        ClaimReason::RepositoryNotReady => Some((false, ClaimReason::RepositoryNotReady.as_str())),
        ClaimReason::RepositorySuspended => {
            Some((false, ClaimReason::RepositorySuspended.as_str()))
        }
        ClaimReason::RestoreReferentMissing => {
            Some((false, ClaimReason::RestoreReferentMissing.as_str()))
        }
        ClaimReason::AwaitingPvcDataSourceRef => {
            Some((false, ClaimReason::AwaitingPvcDataSourceRef.as_str()))
        }
        // Everything else is news about the HANDSHAKE, not the source: a
        // resolved restore that is populating, rebinding, done, already bound,
        // re-armed, hijacked, or whose mover failed says nothing new about
        // resolution, and writing `Resolved` there would churn a condition with
        // no news in it.
        ClaimReason::AwaitingPodSchedule
        | ClaimReason::SourceResolved
        | ClaimReason::PopulatingPrimePvc
        | ClaimReason::RestoreSucceeded
        | ClaimReason::TargetAlreadyBound
        | ClaimReason::ClaimRecreated
        | ClaimReason::MoverJobFailed
        | ClaimReason::MoverPodWedged
        // A repository outage after the source resolved: the pin stands.
        | ClaimReason::AwaitingRepositoryRetry
        | ClaimReason::RepositoryRetriesExhausted
        | ClaimReason::PopulateHijacked
        | ClaimReason::LostRebind => None,
    }
}

/// Write (or CLEAR) the top-level `resolved`/`target` mirror onto a status body.
/// Pure + exhaustive over [`ClaimsMirror`].
///
/// `resolved` is the deploy-or-restore DECISION surface and the legacy-adoption
/// signal, so it is written only when the single claim is PINNED, and nulled
/// only when the controller is RESETTING it (review wave 2, finding 5):
///
/// * Single, pinned ⇒ the claim's pin, verbatim.
/// * Single, unpinned ⇒ `resolved` is OMITTED — left untouched. An adopted
///   LEGACY mover (`JobNameReuse::LegacyShared`) pins the TOP-LEVEL `resolved`
///   because its work spec carries no `claimKey`, and the claim record is
///   unpinned until [`claim_finalize_pin`]'s `own.or(top_level)` reads that
///   value; a `null` here erased it first, so the finalize recorded
///   `NoSnapshotContinue` over a restore that genuinely ran.
/// * Single, unpinned, but the record was RE-ARMED (a new claimant uid) or a
///   sibling's record was dropped this pass ⇒ explicit `null`: the pin that
///   stands is a dead claim's, and leaving it would hand the next reader a
///   stale decision (finding 2's top-level twin).
/// * Many ⇒ explicit `null` on the Single→Many TRANSITION only (the previous
///   pass mirrored one claim's pin as the whole restore's); the many-claim
///   heartbeat omits it.
/// * No claims ⇒ nothing here; the zero-claim park owns that surface and
///   nulls the mirror together with the last record it drops
///   ([`awaiting_claim_status`], finding 6).
///
/// `target` is a display surface, never a decision input, so a single claim
/// always writes it from its record — `pvcPrime` names the prime being written
/// while the handshake is in flight and is nulled once it is over — and several
/// claims null it (idempotent: nulling an absent key is a server-side no-op).
///
/// The mirrored `resolved` is CONTROLLER-owned top-level state — a copy — and is
/// distinct from the claim's own `claims.<pvc>.resolved`, which that claim's
/// mover writes and which [`claim_merge_body`] never touches on the same
/// claimant.
pub fn apply_claims_mirror(
    status: &mut serde_json::Value,
    mirror: &ClaimsMirror<'_>,
    prev: &std::collections::BTreeMap<String, RestoreClaimStatus>,
    gone: &[String],
) {
    match mirror {
        ClaimsMirror::NoClaims => {}
        ClaimsMirror::Single { claim, record } => {
            match &record.resolved {
                Some(resolved) => {
                    status["resolved"] = serde_json::to_value(resolved)
                        .expect("ResolvedRestore serializes: plain Options, no custom Serialize");
                }
                None => {
                    let rearmed = prev.get(*claim).is_some_and(|p| claim_rearmed(p, record));
                    if rearmed || !gone.is_empty() {
                        status["resolved"] = serde_json::Value::Null;
                    }
                }
            }
            status["target"] = serde_json::json!({
                "pvcRef": { "name": claim },
                "pvcPrime": record.pvc_prime,
            });
        }
        ClaimsMirror::Many => {
            if matches!(claims_mirror(prev), ClaimsMirror::Single { .. }) {
                status["resolved"] = serde_json::Value::Null;
            }
            status["target"] = serde_json::Value::Null;
        }
    }
}

/// What this pass must do with one claim record. Pure model, matched
/// exhaustively by the driver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimDrive {
    /// Run the handshake for this claim.
    Drive,
    /// The claim reached a terminal state under the LIVE claimant's uid — leave
    /// it alone.
    ///
    /// Keyed on the record's terminal phase, deliberately NOT on "bound and no
    /// prime": a `Failed` claim is unbound with its prime still standing, so the
    /// latter would re-drive it forever on the 120s cadence. Artifact reaping is
    /// a separate, reason-gated step (see [`claim_artifacts_reapable`]) — the
    /// prime of a hijacked populate holds half-written data and must survive.
    Settled,
    /// The record belongs to a DELETED claimant (its uid no longer matches the
    /// live PVC): reap the old claim's artifacts under `stale_uid`, then start
    /// over. Re-creating a claiming PVC is how a failed claim is re-armed.
    ReArm {
        /// The recorded (now dead) claimant uid, which names its prime PVC, Job
        /// and PV.
        stale_uid: String,
    },
}

/// Decide what to do with one claim record against the live claimant's uid.
/// Pure.
///
/// A record with no uid at all (a hand-patched or half-written entry) is never
/// RE-ARMED: there is nothing to reap under an unknown uid. It is then judged on
/// its phase like any other record — DRIVEN when unsettled (so the observed
/// handshake re-derives it), and [`ClaimDrive::Settled`] when its phase is
/// already terminal, which is the conservative direction: re-driving a record
/// that reads `Populated` would re-provision a prime over a claim that is done.
/// Only reachable via a hand-patched status — [`adopt_legacy_claim`] and the
/// driver both always seed the uid.
///
/// `retryable` is [`failed_claim_retryable`] for this record: a claim that
/// `Failed` only because the repository was unreachable is DRIVEN, so it can
/// move to its retry wait (#813). Every other terminal record stays `Settled`.
/// It never overrides a re-arm, and it is only ever true for a `Failed` record.
pub fn claim_drive(
    record: Option<&RestoreClaimStatus>,
    live_uid: &str,
    retryable: bool,
) -> ClaimDrive {
    let Some(record) = record else {
        return ClaimDrive::Drive;
    };
    match record.uid.as_deref() {
        Some(uid) if uid != live_uid => ClaimDrive::ReArm {
            stale_uid: uid.to_string(),
        },
        // Exhaustive over the claim phase: the terminal three settle (unless a
        // `Failed` one is retryable), everything else is driven. A phase this
        // build cannot read is driven too, so the observed handshake re-derives it.
        Some(_) | None => match record.phase.as_ref() {
            Some(RestoreClaimPhase::Failed) => {
                if retryable {
                    ClaimDrive::Drive
                } else {
                    ClaimDrive::Settled
                }
            }
            Some(RestoreClaimPhase::Populated | RestoreClaimPhase::AlreadyBound) => {
                ClaimDrive::Settled
            }
            Some(
                RestoreClaimPhase::Pending
                | RestoreClaimPhase::Populating
                | RestoreClaimPhase::Rebinding
                | RestoreClaimPhase::Unknown(_),
            )
            | None => ClaimDrive::Drive,
        },
    }
}

/// What to do with each live claimant this pass, in `live` order. Pure.
///
/// #813: a claim that `Failed` only because the repository was unreachable is
/// driven again (this is also what heals one that failed before the upgrade).
/// [`failed_claim_retryable`] is narrow on purpose; see its doc.
pub(super) fn claim_plans(
    restore: &Restore,
    live: &[(String, String)],
    prev: &std::collections::BTreeMap<String, RestoreClaimStatus>,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<ClaimDrive> {
    let policy = kopiur_api::repository_outage_policy(restore.spec.policy.as_ref());
    live.iter()
        .map(|(claim, uid)| {
            let record = prev.get(claim);
            let retryable = record.is_some_and(|r| failed_claim_retryable(r, policy, now));
            claim_drive(record, uid, retryable)
        })
        .collect()
}

/// Whether this claim's record reads `Failed`. Pure + exhaustive, so a new
/// claim phase must decide which side it is on.
pub(super) fn claim_recorded_failed(prev: Option<&RestoreClaimStatus>) -> bool {
    match prev.and_then(|p| p.phase.as_ref()) {
        Some(RestoreClaimPhase::Failed) => true,
        Some(
            RestoreClaimPhase::Pending
            | RestoreClaimPhase::Populating
            | RestoreClaimPhase::Rebinding
            | RestoreClaimPhase::Populated
            | RestoreClaimPhase::AlreadyBound
            | RestoreClaimPhase::Unknown(_),
        )
        | None => false,
    }
}

/// The reason vocabulary a populator claim record carries.
///
/// An enum rather than string compares because one of these decisions is
/// destructive: [`Self::PopulateHijacked`] leaves its prime PVC standing ON
/// PURPOSE (it holds half-written data a human may want), and the reaper must
/// refuse it. A `reason == "PopulateHijacked"` test would silently stop matching
/// the day the literal moved; an exhaustive match over this enum cannot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimReason {
    /// No PVC claims the populator yet.
    AwaitingPvcDataSourceRef,
    /// A `WaitForFirstConsumer` claimant has no scheduling hint yet.
    AwaitingPodSchedule,
    /// The source snapshot has not appeared and the wait window is open.
    WaitingForSnapshot,
    /// The repository is not `Ready`.
    RepositoryNotReady,
    /// The repository is suspended (`spec.suspend: true`, #689).
    RepositorySuspended,
    /// The referent the repository is derived from does not exist.
    RestoreReferentMissing,
    /// The source resolved to a concrete snapshot.
    SourceResolved,
    /// A mover is writing this claim's prime PVC.
    PopulatingPrimePvc,
    /// Deploy-or-restore: no snapshot matched and `Continue` chose empty.
    NoSnapshotContinue,
    /// This claim's populate landed and the claim is bound to it.
    RestoreSucceeded,
    /// The claim was already bound — a truthful no-op (#233).
    TargetAlreadyBound,
    /// A previously no-op'd populator's claim was re-created, so it re-resolves.
    ClaimRecreated,
    /// The mover `Job` failed.
    MoverJobFailed,
    /// The mover pod could not start within its deadline.
    MoverPodWedged,
    /// The claim was bound out from under a RUNNING populate.
    PopulateHijacked,
    /// `onMissingSnapshot: Fail` fired.
    SnapshotNotFound,
    /// The per-PVC kopia source path could not be derived (#443).
    SourcePathAmbiguous,
    /// Our rebind was issued but a different volume won the claim.
    LostRebind,
    /// The mover could not reach the repository; the claim runs again once the
    /// repository is `Ready` and its backoff has passed (#813).
    AwaitingRepositoryRetry,
    /// The claim stopped retrying after a repository outage: the attempt cap
    /// or the time limit of `policy.repositoryRetry` was reached (#813).
    RepositoryRetriesExhausted,
}

impl ClaimReason {
    /// Every reason, so the parse/label round-trip is a tripwire rather than a
    /// hand-maintained list.
    pub const ALL: &'static [Self] = &[
        Self::AwaitingPvcDataSourceRef,
        Self::AwaitingPodSchedule,
        Self::WaitingForSnapshot,
        Self::RepositoryNotReady,
        Self::RepositorySuspended,
        Self::RestoreReferentMissing,
        Self::SourceResolved,
        Self::PopulatingPrimePvc,
        Self::NoSnapshotContinue,
        Self::RestoreSucceeded,
        Self::TargetAlreadyBound,
        Self::ClaimRecreated,
        Self::MoverJobFailed,
        Self::MoverPodWedged,
        Self::PopulateHijacked,
        Self::SnapshotNotFound,
        Self::SourcePathAmbiguous,
        Self::LostRebind,
        Self::AwaitingRepositoryRetry,
        Self::RepositoryRetriesExhausted,
    ];

    /// The stored string for this reason. Exhaustive; every value comes from
    /// [`crate::consts`] so a reason written in one place and compared in another
    /// can never drift.
    pub fn as_str(self) -> &'static str {
        use crate::consts as c;
        match self {
            Self::AwaitingPvcDataSourceRef => c::AWAITING_PVC_DATA_SOURCE_REF_REASON,
            Self::AwaitingPodSchedule => c::AWAITING_POD_SCHEDULE_REASON,
            Self::WaitingForSnapshot => c::WAITING_FOR_SNAPSHOT_REASON,
            Self::RepositoryNotReady => c::RESTORE_REPOSITORY_NOT_READY_REASON,
            Self::RepositorySuspended => c::REPOSITORY_SUSPENDED_REASON,
            Self::RestoreReferentMissing => c::RESTORE_REFERENT_MISSING_REASON,
            Self::SourceResolved => c::RESTORE_SOURCE_RESOLVED_REASON,
            Self::PopulatingPrimePvc => c::POPULATING_PRIME_PVC_REASON,
            Self::NoSnapshotContinue => c::NO_SNAPSHOT_CONTINUE_REASON,
            Self::RestoreSucceeded => c::RESTORE_POPULATED_REASON,
            Self::TargetAlreadyBound => c::RESTORE_TARGET_ALREADY_BOUND_REASON,
            Self::ClaimRecreated => c::RESTORE_CLAIM_RECREATED_REASON,
            Self::MoverJobFailed => c::MOVER_JOB_FAILED_REASON,
            Self::MoverPodWedged => c::MOVER_POD_WEDGED_REASON,
            Self::PopulateHijacked => c::POPULATE_HIJACKED_REASON,
            Self::SnapshotNotFound => c::RESTORE_SNAPSHOT_NOT_FOUND_REASON,
            Self::SourcePathAmbiguous => c::SOURCE_PATH_AMBIGUOUS_REASON,
            Self::LostRebind => c::LOST_REBIND_REASON,
            Self::AwaitingRepositoryRetry => c::AWAITING_REPOSITORY_RETRY_REASON,
            Self::RepositoryRetriesExhausted => c::REPOSITORY_RETRIES_EXHAUSTED_REASON,
        }
    }

    /// Parse a stored reason string; `None` for anything outside the vocabulary
    /// (a hand-edited status, or a newer operator's reason).
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|r| r.as_str() == s)
    }

    /// Whether this claim's leftover populate artifacts (prime PVC, mover `Job`,
    /// work-spec `ConfigMap`, earmarked PV) may be reaped. Exhaustive.
    ///
    /// `PopulateHijacked` is the one `false`. `fail_populate_hijacked` leaves the
    /// prime PVC standing because it holds HALF-WRITTEN data the admin may want
    /// to inspect, and what protects it today is the whole populator
    /// short-circuiting on `Failed` at [`phase_is_terminal_at_guard`]. The fan-out
    /// has to relax that guard (a failed claim must not stop its siblings), so
    /// this predicate is where the protection lands instead — and the two must
    /// change together: C2 (#443) relaxes the guard in the same commit that gates
    /// `reap_claim_artifacts` on this.
    pub fn artifacts_reapable(self) -> bool {
        match self {
            Self::PopulateHijacked => false,
            Self::AwaitingPvcDataSourceRef
            | Self::AwaitingPodSchedule
            | Self::WaitingForSnapshot
            | Self::RepositoryNotReady
            | Self::RepositorySuspended
            | Self::RestoreReferentMissing
            | Self::SourceResolved
            | Self::PopulatingPrimePvc
            | Self::NoSnapshotContinue
            | Self::RestoreSucceeded
            | Self::TargetAlreadyBound
            | Self::ClaimRecreated
            | Self::MoverJobFailed
            | Self::MoverPodWedged
            | Self::SnapshotNotFound
            | Self::SourcePathAmbiguous
            | Self::LostRebind
            // A connect failure wrote nothing, and a mid-write one is only
            // retried when a re-run replaces what it left (see `DirtyTarget`).
            | Self::AwaitingRepositoryRetry
            | Self::RepositoryRetriesExhausted => true,
        }
    }
}

/// Whether a claim recorded with `reason` may have its populate artifacts
/// reaped. Pure, and FAIL-CLOSED (review wave 2, finding 7): a reason this
/// build cannot parse — absent (a half-written or hand-patched record) or an
/// unknown string (a NEWER operator's vocabulary, which may well be its own
/// "keep the prime" case) — is never reaped automatically. Deleting a
/// `prime-<uid>` PVC is irreversible, and there is no pre-#443 precedent to
/// lean on: on main a `Failed` populator never reached any reaper at all (it
/// was terminal at the reconcile guard), so "reap unless told otherwise" was
/// never the historical behavior. Such a prime is a human's to delete by hand
/// (documented in `docs/src/content/docs/troubleshooting.mdx`).
pub fn claim_artifacts_reapable(reason: Option<&str>) -> bool {
    match reason.and_then(ClaimReason::parse) {
        Some(r) => r.artifacts_reapable(),
        None => false,
    }
}

/// Seed a claim record from a LEGACY single-claim `Restore` status — the upgrade
/// path (#443).
///
/// Fires only when `status.claims` is empty, i.e. a `Restore` written by a
/// pre-fan-out operator. Existing
/// single-PVC populators then keep working with zero spec change and no status
/// regression: an in-flight populate is adopted and driven (under its legacy Job
/// name, via `legacy_job`, so a second mover is never launched into the same
/// prime), and a finished one is recorded as finished rather than re-run.
///
/// The phase is keyed on the legacy TOP-LEVEL phase first and the Ready reason
/// only to disambiguate `Completed`, which is three different situations:
/// a genuine success, the #233 already-bound no-op, and the legacy stuck orphan
/// (`Completed` + `PopulatingPrimePvc`) that still needs driving. A
/// `RestoreSucceeded` legacy is emphatically NOT relabeled `AlreadyBound` — that
/// would tell the user no restore ever ran.
pub fn adopt_legacy_claim(
    status: &kopiur_api::RestoreStatus,
    consumer: &PersistentVolumeClaim,
    legacy_job: Option<&str>,
) -> Option<RestoreClaimStatus> {
    if !status.claims.is_empty() {
        return None;
    }
    let ready = status
        .conditions
        .iter()
        .find(|c| c.type_ == crate::consts::READY_CONDITION);
    let reason = ready.map(|c| c.reason.as_str());
    // A status with NO phase at all still adopts, because adoption on the
    // [`LegacyAdoption::InFlightPrime`] signal is exactly the case where the old
    // operator was terminated before it wrote one. What the record is FOR there
    // is its `job` field: without it the claim drives `Fresh` and a second mover
    // enters the prime. `Pending` is what `legacy_claim_phase` maps an
    // unreadable phase to anyway — drive the claim, do not settle it.
    let phase = status
        .phase
        .as_ref()
        .map_or(RestoreClaimPhase::Pending, |p| {
            legacy_claim_phase(p, reason)
        });
    Some(RestoreClaimStatus {
        uid: consumer.metadata.uid.clone(),
        phase: Some(phase),
        reason: reason.map(str::to_string),
        message: ready.map(|c| c.message.clone()),
        source_path: status
            .resolved
            .as_ref()
            .and_then(|r| r.identity.as_ref())
            .and_then(|i| i.source_path.clone()),
        resolved: status.resolved.clone(),
        // `awaiting-claim` is the zero-claim PARK sentinel, not a prime name.
        // Copying it verbatim leaves the literal string in
        // `status.claims.<pvc>.pvcPrime` of a `Settled` record forever, for
        // every legacy Restore that was ever parked at zero claims.
        pvc_prime: status
            .target
            .as_ref()
            .and_then(|t| t.pvc_prime.clone())
            .filter(|p| p != AWAITING_CLAIM_SENTINEL),
        job: legacy_job.map(str::to_string),
        wait_started_at: status.wait_started_at.clone(),
        // Mover-owned; a controller-side adoption never claims to have written
        // them, so `claim_merge_body` has nothing of the mover's to clobber.
        observed_at: None,
        log_tail: None,
        failure: None,
        // A legacy record predates repository-outage retries.
        retry: None,
    })
}

/// The claim phase a legacy `(top-level phase, Ready reason)` pair maps to.
/// Pure + exhaustive over [`RestorePhase`].
fn legacy_claim_phase(phase: &RestorePhase, reason: Option<&str>) -> RestoreClaimPhase {
    match phase {
        // `Completed` is three situations, told apart by the Ready reason.
        // Exhaustive over `Option<ClaimReason>` — no `_ =>` — so a reason added
        // later must decide what a legacy `Completed` carrying it adopted as.
        RestorePhase::Completed => match reason.and_then(ClaimReason::parse) {
            Some(ClaimReason::TargetAlreadyBound) => RestoreClaimPhase::AlreadyBound,
            Some(ClaimReason::RestoreSucceeded | ClaimReason::NoSnapshotContinue) => {
                RestoreClaimPhase::Populated
            }
            // The legacy stuck orphan (`Completed` + `PopulatingPrimePvc`) and
            // every other reason, including one this build cannot place (`None`):
            // drive it and let the observed handshake settle it. Re-driving a
            // populator is idempotent (its source is pinned), so this is the safe
            // default — claiming `Populated` over a rebind that never happened is
            // not.
            None
            | Some(
                ClaimReason::AwaitingPvcDataSourceRef
                | ClaimReason::AwaitingPodSchedule
                | ClaimReason::WaitingForSnapshot
                | ClaimReason::RepositoryNotReady
                | ClaimReason::RepositorySuspended
                | ClaimReason::RestoreReferentMissing
                | ClaimReason::SourceResolved
                | ClaimReason::PopulatingPrimePvc
                | ClaimReason::ClaimRecreated
                | ClaimReason::MoverJobFailed
                | ClaimReason::MoverPodWedged
                | ClaimReason::PopulateHijacked
                | ClaimReason::SnapshotNotFound
                | ClaimReason::SourcePathAmbiguous
                | ClaimReason::LostRebind
                // Never written by a pre-fan-out operator; driven like the rest.
                | ClaimReason::AwaitingRepositoryRetry
                | ClaimReason::RepositoryRetriesExhausted,
            ) => RestoreClaimPhase::Populating,
        },
        RestorePhase::Failed => RestoreClaimPhase::Failed,
        RestorePhase::Restoring => RestoreClaimPhase::Populating,
        RestorePhase::Pending | RestorePhase::Resolving => RestoreClaimPhase::Pending,
        // An unreadable phase is driven, not settled.
        RestorePhase::Unknown(_) => RestoreClaimPhase::Pending,
    }
}

/// [`super::pinned_decision`] for ONE claim record (#443) — all four of its arms,
/// keyed on the claim's own pin and phase rather than the Restore's.
///
/// - `resolution: NoSnapshot` pinned → [`super::Resolution::Empty`].
/// - `kopiaSnapshotID` pinned (with or without the newer `resolution`, so a pin
///   written before that field existed still reads) → `Snapshot`.
/// - Unpinned but the claim already reads `Populated`: the pre-fix `Continue`
///   arm stamped completion without pinning anything, and a snapshot-resolved
///   claim always pins before it can be `Populated` — so the decision WAS
///   "empty". Back-fill it rather than re-resolve, or a snapshot that appeared
///   after the original decision would silently restore over the volume.
/// - Unpinned and `AlreadyBound` is the #233 carve-out: that claim never ran a
///   mover, and the mover is what pins a deferred source. Back-filling
///   `NoSnapshot` there would durably record "this restore decided to come up
///   empty", so a later, legitimate re-creation of the claiming PVC would
///   provision an EMPTY volume instead of restoring.
///
/// Anything else → `None` (resolve now). Pure + exhaustive.
pub fn claim_pinned_decision(record: &RestoreClaimStatus) -> Option<super::Resolution> {
    use kopiur_api::ResolutionOutcome;
    match &record.resolved {
        Some(r) if r.resolution == Some(ResolutionOutcome::NoSnapshot) => {
            Some(super::Resolution::Empty)
        }
        Some(r) => r.kopia_snapshot_id.clone().map(super::Resolution::Snapshot),
        None => match record.phase.as_ref() {
            Some(RestoreClaimPhase::Populated) => Some(super::Resolution::Empty),
            None
            | Some(
                RestoreClaimPhase::Pending
                | RestoreClaimPhase::Populating
                | RestoreClaimPhase::Rebinding
                | RestoreClaimPhase::AlreadyBound
                | RestoreClaimPhase::Failed
                | RestoreClaimPhase::Unknown(_),
            ) => None,
        },
    }
}

/// The controller-owned keys of a claim record, in wire spelling. Anything not
/// listed here is the mover's and the controller never writes (or nulls) it.
const CLAIM_CONTROLLER_KEYS: &[&str] = &[
    "uid",
    "phase",
    "reason",
    "message",
    "sourcePath",
    "pvcPrime",
    "job",
    "waitStartedAt",
    "retry",
];

/// The mover-owned keys of a claim record. The controller strips these from
/// every merge body it builds, so a controller pass can never blank a value the
/// claim's own mover wrote.
const CLAIM_MOVER_KEYS: &[&str] = &["observedAt", "logTail", "failure"];

/// The merge-patch value for one claim's entry: `next`, minus the mover-owned
/// keys, plus an explicit JSON `null` for every controller-owned key that `prev`
/// had and `next` does not.
///
/// The nulls are the whole point and cannot be expressed by the typed status: an
/// RFC-7386 merge patch removes only the keys it names, and every field is
/// `skip_serializing_if = "Option::is_none"`, so a `None` serializes to nothing
/// and would leave (say) a spent `waitStartedAt` or a reaped `pvcPrime` standing
/// forever.
///
/// `resolved` is written when `next` has one (the controller pinned it) and is
/// never nulled on the SAME claimant — a claim's pin is durable, and the mover
/// writes it too.
///
/// The one exception is the RE-ARM (review wave 2, finding 2): when `prev` and
/// `next` carry different claimant uids, the record is being reset for a
/// re-created PVC, and the controller owns that reset even though the mover owns
/// the values in steady state. `resolved`, `failure`, `logTail` and `observedAt`
/// are then written as explicit `null`s. Merely stripping them left the dead
/// claimant's pin in place, so [`claim_pinned_decision`] short-circuited on it
/// and a re-created PVC under `Continue` was provisioned EMPTY again although a
/// snapshot now matched — or restored a stale mover pin, or showed a stale
/// failure block beside a fresh `Pending`. A uid change is exactly the
/// [`ClaimDrive::ReArm`] outcome: `Drive` carries the recorded uid forward and
/// adoption has no `prev`, so nothing else can produce it.
pub fn claim_merge_body(
    prev: Option<&RestoreClaimStatus>,
    next: &RestoreClaimStatus,
) -> serde_json::Value {
    // `expect`, not a silent `unwrap_or_else(json!({}))`: degrading to an empty
    // patch here would drop a claim's whole state update with nothing in the log.
    // `RestoreClaimStatus` is plain `Option`s over strings, unit enums and derived
    // structs — no custom `Serialize`, no non-string map key — so `to_value` is
    // infallible and always yields an object.
    let claim_object = |record: &RestoreClaimStatus| match serde_json::to_value(record)
        .expect("RestoreClaimStatus serializes: plain Options, no custom Serialize")
    {
        serde_json::Value::Object(map) => map,
        other => unreachable!("a struct serializes to a JSON object, got {other}"),
    };

    let mut obj = claim_object(next);
    for key in CLAIM_MOVER_KEYS {
        obj.remove(*key);
    }
    if let Some(prev) = prev {
        let prev_obj = claim_object(prev);
        for key in CLAIM_CONTROLLER_KEYS {
            if prev_obj.contains_key(*key) && !obj.contains_key(*key) {
                obj.insert((*key).to_string(), serde_json::Value::Null);
            }
        }
        if claim_rearmed(prev, next) {
            for key in CLAIM_REARM_RESET_KEYS {
                if !obj.contains_key(*key) {
                    obj.insert((*key).to_string(), serde_json::Value::Null);
                }
            }
        }
        // #813: a failure was just counted toward a retry. The mover's last
        // words describe a Job that is about to be deleted; left standing, a
        // later Job that dies WITHOUT reporting would be judged on them and
        // retried as if it were another outage. The controller keeps its own
        // copy in `retry.lastFailure`. `resolved` stays: the pin is durable.
        if claim_failure_counted(prev, next) {
            for key in CLAIM_MOVER_KEYS {
                obj.insert((*key).to_string(), serde_json::Value::Null);
            }
        }
    }
    serde_json::Value::Object(obj)
}

/// The keys a RE-ARM resets with explicit `null`s: the dead claimant's pin and
/// its mover's last words. See [`claim_merge_body`].
const CLAIM_REARM_RESET_KEYS: &[&str] = &["resolved", "failure", "logTail", "observedAt"];

/// The one key both writers set: the controller pins `resolved` and so does the
/// mover. It is in neither ownership list; see [`claim_merge_body`].
#[cfg(test)]
const CLAIM_SHARED_KEYS: &[&str] = &["resolved"];

/// Every key of a claim record, split by owner, for the completeness test.
#[cfg(test)]
pub(super) fn claim_key_ownership() -> [&'static [&'static str]; 3] {
    [CLAIM_CONTROLLER_KEYS, CLAIM_MOVER_KEYS, CLAIM_SHARED_KEYS]
}

/// Whether `next` counts a failed attempt that `prev` had not: its retry
/// record's `attempts` grew (or appeared). Pure.
pub fn claim_failure_counted(prev: &RestoreClaimStatus, next: &RestoreClaimStatus) -> bool {
    let attempts = |r: &RestoreClaimStatus| r.retry.as_ref().map_or(0, |x| x.attempts);
    attempts(next) > attempts(prev)
}

/// Whether `next` re-arms the claim `prev` recorded: both name a claimant uid
/// and they differ. Pure. A record without a uid is never re-armed (there is
/// nothing to reap under an unknown uid — the same rule as [`claim_drive`]).
pub fn claim_rearmed(prev: &RestoreClaimStatus, next: &RestoreClaimStatus) -> bool {
    match (prev.uid.as_deref(), next.uid.as_deref()) {
        (Some(prev_uid), Some(next_uid)) => prev_uid != next_uid,
        (None, _) | (_, None) => false,
    }
}

/// Whether a claim record CHANGED in a way worth an Event — the `(phase, reason)`
/// pair moved, or the record is new. Pure.
///
/// This is what stops Event `count` inflation on the 120s heartbeat: the recorder
/// aggregates identical Events into one object, so a per-pass emit would spin a
/// single Event's count rather than record anything new. Phases are compared by
/// their labels, which is a total comparison over the enum (a new variant cannot
/// silently land on the "unchanged" side).
pub fn claim_transition(prev: Option<&RestoreClaimStatus>, next: &RestoreClaimStatus) -> bool {
    use kopiur_api::common::PhaseLabel;
    let label = |r: &RestoreClaimStatus| r.phase.as_ref().map(|p| p.label().to_string());
    match prev {
        None => true,
        Some(prev) => label(prev) != label(next) || prev.reason != next.reason,
    }
}

/// The `waitTimeout` window for ONE claim (#443).
///
/// Per-claim, and PER CLAIM ONLY (review wave 2, finding 4): claimants appear at
/// different times, so a sibling created an hour after the first must get its
/// own full window, not the remains of the first one's. Anchored at the claim
/// record's `waitStartedAt` once stamped; otherwise at `now` — this pass is the
/// first on which the claim could proceed, and the caller stamps that instant
/// into the record in the same pass.
///
/// The Restore-level `status.waitStartedAt` is deliberately NOT consulted. It
/// was a fallback for "an upgrade mid-wait must not restart the window", but it
/// also made every LATER sibling's first pass measure `waitTimeout` from the
/// first claimant's anchor — and the missing-snapshot decision is pinned on
/// that very pass, so a claim that appeared after the window had spent was
/// provisioned EMPTY on sight. The top-level anchor is the DirectTarget's, and
/// the populator path no longer stamps it.
///
/// Always [`WaitWindow::Open`]: a claim record exists only because a PVC claims
/// the populator, which is exactly the condition
/// [`WaitWindow::AwaitingClaim`] describes the absence of. That state stays the
/// Restore-level one, for zero claims. Pure.
pub fn claim_wait_window(record: Option<&RestoreClaimStatus>, now_epoch: i64) -> WaitWindow {
    let anchor = record
        .and_then(|r| r.wait_started_at.as_deref())
        .and_then(|at| {
            chrono::DateTime::parse_from_rfc3339(at)
                .ok()
                .map(|t| t.timestamp())
        })
        .unwrap_or(now_epoch);
    WaitWindow::Open(anchor)
}

/// Whether this Restore's projected credential copy has already been reclaimed
/// since its last mover launch (`status.cleanup.credsReapedAt` is set; the
/// launch clears it). Pure.
pub(super) fn creds_reaped(status: Option<&kopiur_api::RestoreStatus>) -> bool {
    status
        .and_then(|s| s.cleanup.as_ref())
        .is_some_and(|c| c.creds_reaped_at.is_some())
}

/// Whether the status this pass started from shows NO mover in flight, so a
/// reap attempt (one Job LIST) is worth making. Pure, and only a cost gate:
/// the Job list in the reap is what actually decides. A stale status delays the
/// reap by one reconcile; it can never reap under a live Job.
///
/// `Pending` counts as worth trying on purpose: a restore waiting to retry
/// after a repository outage has no Job, and its copy should not sit in the
/// namespace for the whole outage.
pub(super) fn creds_reap_worth_trying(restore: &Restore) -> bool {
    let status = restore.status.as_ref();
    match &restore.spec.target {
        RestoreTarget::Populator(_) => status.is_none_or(|st| {
            st.claims.values().all(|c| match c.phase.as_ref() {
                Some(RestoreClaimPhase::Populating | RestoreClaimPhase::Rebinding) => false,
                Some(
                    RestoreClaimPhase::Pending
                    | RestoreClaimPhase::Populated
                    | RestoreClaimPhase::AlreadyBound
                    | RestoreClaimPhase::Failed
                    | RestoreClaimPhase::Unknown(_),
                )
                | None => true,
            })
        }),
        RestoreTarget::Pvc(_) | RestoreTarget::PvcRef(_) | RestoreTarget::StreamExec(_) => {
            match status.and_then(|st| st.phase.as_ref()) {
                Some(RestorePhase::Restoring) => false,
                Some(
                    RestorePhase::Pending
                    | RestorePhase::Resolving
                    | RestorePhase::Completed
                    | RestorePhase::Failed
                    | RestorePhase::Unknown(_),
                )
                | None => true,
            }
        }
    }
}

/// Whether every mover Job this Restore owns has finished (or it owns none).
/// Pure. Matching on the controller ownerRef uid covers the direct Job, every
/// per-claim `<restore>-populate-<hash>` Job and the legacy shared name without
/// knowing any of their names. A Job owned by another CR is ignored: it loads
/// that CR's copy, not this one.
pub(super) fn restore_jobs_all_finished(
    jobs: &[k8s_openapi::api::batch::v1::Job],
    restore_uid: &str,
) -> bool {
    jobs.iter()
        .filter(|j| {
            j.metadata.owner_references.as_ref().is_some_and(|refs| {
                refs.iter()
                    .any(|o| o.controller == Some(true) && o.uid == restore_uid)
            })
        })
        .all(|j| crate::snapshot::job_terminal_state(j).is_some())
}

// --- #813: retrying a restore after a repository outage ----------------------

/// What can be done about a restore target that a failed mover may have left
/// partially written. Exhaustive: match it without a `_` arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DirtyTarget {
    /// A re-run overwrites whatever a failed attempt left, so retrying in place
    /// is safe.
    Rerunnable,
    /// A re-run would NOT replace partial data (`skipExisting`, or
    /// `overwriteFiles: false`), but the target is a prime PVC this operator
    /// created and nothing else uses, so it can be deleted and provisioned anew.
    Recreatable,
    /// Neither: a user's PVC under non-overwriting options, or a command's
    /// stdin that already received part of the stream. Never retried once the
    /// mover may have written.
    Unsafe,
}

/// Whether a second run of the same restore replaces what a failed first run
/// left behind. Pure. kopia overwrites files by default; `skipExisting` and
/// `overwriteFiles: false` both make it keep a truncated file.
pub(super) fn rerun_overwrites(options: Option<&kopiur_api::restore::RestoreOptions>) -> bool {
    let Some(o) = options else {
        return true;
    };
    // Any of these makes kopia keep (or refuse) something a failed run left.
    o.skip_existing != Some(true)
        && o.overwrite_files != Some(false)
        && o.overwrite_directories != Some(false)
        && o.overwrite_symlinks != Some(false)
}

/// Whether the Restore-LEVEL repository gate applies: the restore has not
/// launched, and it is not a populator that already has claim records. Pure.
///
/// A populator's phase is the aggregate of its claims, and that aggregate
/// reads `Pending` whenever every unsettled claim is merely waiting, which
/// since #813 includes waiting to retry. Holding such a populator as a whole
/// would stop the fan-out, so a NEW claim would get no record at all and an
/// unrelated sibling could not be finished. Once a populator has claim
/// records, each claim's own hold ([`claim_repository_hold`]) decides.
pub(super) fn gate_awaits_launch(
    status: Option<&kopiur_api::RestoreStatus>,
    serves_claims: bool,
) -> bool {
    let has_claims = status.is_some_and(|s| !s.claims.is_empty());
    restore_awaiting_launch(status.and_then(|s| s.phase.as_ref())) && !(serves_claims && has_claims)
}

/// Whether this claim's prime PVC must be deleted before the next attempt: a
/// retry was recorded with the prime dropped from the record, which only the
/// "may hold partial data a re-run would keep" case does. Pure.
///
/// The delete itself is issued after the status patch and can fail to land
/// (or the controller can restart in between). This is what makes the next
/// attempt check, instead of writing into the old prime.
pub(super) fn prime_recreate_pending(prev: Option<&RestoreClaimStatus>) -> bool {
    prev.is_some_and(|p| p.retry.is_some() && p.pvc_prime.is_none())
}

/// The message for a claim that is still waiting to retry: the one already on
/// its record, so it does not change between passes. Recomputed only when the
/// record does not carry one. Pure.
pub(super) fn carried_retry_message(
    prev: Option<&RestoreClaimStatus>,
    subject: &str,
    retry: &kopiur_api::RestoreRetryStatus,
    repository: Option<&str>,
) -> String {
    prev.filter(|p| p.reason.as_deref() == Some(crate::consts::AWAITING_REPOSITORY_RETRY_REASON))
        .and_then(|p| p.message.clone())
        .unwrap_or_else(|| repository_retry_message(subject, retry, repository))
}

/// The [`DirtyTarget`] of a populator claim: its prime PVC is ours to recreate.
pub(super) fn populator_dirty_target(
    options: Option<&kopiur_api::restore::RestoreOptions>,
) -> DirtyTarget {
    if rerun_overwrites(options) {
        DirtyTarget::Rerunnable
    } else {
        DirtyTarget::Recreatable
    }
}

/// The [`DirtyTarget`] of a direct restore. Exhaustive over [`RestoreTarget`]:
/// a user's PVC can be re-run into only when the re-run overwrites, and a
/// stream target can never be fed twice.
pub(super) fn direct_dirty_target(
    target: &RestoreTarget,
    options: Option<&kopiur_api::restore::RestoreOptions>,
) -> DirtyTarget {
    match target {
        RestoreTarget::Pvc(_) | RestoreTarget::PvcRef(_) => {
            if rerun_overwrites(options) {
                DirtyTarget::Rerunnable
            } else {
                DirtyTarget::Unsafe
            }
        }
        RestoreTarget::StreamExec(_) => DirtyTarget::Unsafe,
        // A populator is driven per claim, never through the direct path.
        RestoreTarget::Populator(_) => DirtyTarget::Unsafe,
    }
}

/// The delay before retry number `attempt` (1-based): `initial`, doubling per
/// attempt, capped at `max`. Pure and saturating, so a huge attempt count
/// cannot overflow.
pub(super) fn retry_backoff(
    attempt: u32,
    initial: std::time::Duration,
    max: std::time::Duration,
) -> std::time::Duration {
    let doublings = attempt.saturating_sub(1).min(63);
    let secs = initial
        .as_secs()
        .max(1)
        .saturating_mul(1u64.checked_shl(doublings).unwrap_or(u64::MAX));
    std::time::Duration::from_secs(secs.min(max.as_secs().max(1)))
}

/// What the controller observed about ONE failed mover Job.
#[derive(Debug, Clone, Copy)]
pub(super) struct ObservedFailure<'a> {
    /// The mover's own failure block, if it reported one.
    pub failure: Option<&'a kopiur_api::common::FailureBlock>,
    /// `metadata.uid` of the failed Job; `None` when the Job is already gone.
    pub job_uid: Option<&'a str>,
    /// How many of the Job's pods failed (`status.failed`); `None` when the Job
    /// is gone. More than one means a later pod may have got further than the
    /// one whose failure block is on record.
    pub pod_attempts: Option<i32>,
}

/// What to do about a failed restore mover. Exhaustive: match it without a `_`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum MoverFailureDisposition {
    /// Not a repository outage, retries are off, or a retry would not be safe:
    /// the failure is final, exactly as before #813.
    Terminal,
    /// A repository outage, but `repositoryRetry.maxAttempts` or `.within` was
    /// reached. Final, under its own reason.
    Exhausted {
        /// The retry record to store, with this failure counted.
        retry: kopiur_api::RestoreRetryStatus,
    },
    /// Run again later.
    Retry {
        /// The retry record to store, with this failure counted.
        retry: kopiur_api::RestoreRetryStatus,
        /// Delete the target before the next run (a populator prime that may
        /// hold partial data a re-run would not replace).
        recreate_target: bool,
    },
    /// This Job's failure is already in `attempts`; only its delete is owed.
    AlreadyCounted,
}

/// Decide what to do about a failed restore mover. Pure.
///
/// The rules, in order:
///
/// 1. A Job already counted is never counted again (a delete that has not
///    landed yet, or a controller restart between the status write and the
///    delete).
/// 2. Only a repository-unreachable failure is retried. No failure block at
///    all is NOT one: the mover saying nothing is not evidence of an outage.
/// 3. "Nothing was written" is believed only for a pre-write failure of a Job
///    whose single pod failed. The mover never clears its failure block, so
///    under `backoffLimit` a connect failure from the first pod can stand
///    while a later pod wrote and then died. Anything else may have left
///    partial data, and [`DirtyTarget`] decides.
/// 4. `repositoryRetry.maxAttempts` and `.within` bound the retries.
pub(super) fn mover_failure_disposition(
    observed: ObservedFailure<'_>,
    dirty: DirtyTarget,
    policy: kopiur_api::RepositoryOutagePolicy,
    prev: Option<&kopiur_api::RestoreRetryStatus>,
    now: chrono::DateTime<chrono::Utc>,
) -> MoverFailureDisposition {
    use crate::failure::FailureShape;
    if let (Some(uid), Some(counted)) = (
        observed.job_uid,
        prev.and_then(|p| p.counted_job_uid.as_deref()),
    ) && uid == counted
    {
        return MoverFailureDisposition::AlreadyCounted;
    }
    let maybe_written = match crate::failure::failure_shape(observed.failure) {
        FailureShape::RepositoryUnreachable => observed.pod_attempts.is_none_or(|n| n > 1),
        FailureShape::RepositoryLostMidWrite => true,
        FailureShape::NoEvidence | FailureShape::RepositoryOther | FailureShape::Other => {
            return MoverFailureDisposition::Terminal;
        }
    };
    let limits = match policy {
        kopiur_api::RepositoryOutagePolicy::Fail => return MoverFailureDisposition::Terminal,
        kopiur_api::RepositoryOutagePolicy::Retry(limits) => limits,
    };
    let recreate_target = match (maybe_written, dirty) {
        (false, DirtyTarget::Rerunnable | DirtyTarget::Recreatable | DirtyTarget::Unsafe) => false,
        (true, DirtyTarget::Rerunnable) => false,
        (true, DirtyTarget::Recreatable) => true,
        (true, DirtyTarget::Unsafe) => return MoverFailureDisposition::Terminal,
    };
    let attempts = prev.map_or(0, |p| p.attempts).saturating_add(1);
    let first_failed_at = prev
        .and_then(|p| p.first_failed_at.clone())
        .unwrap_or_else(|| now.to_rfc3339());
    let mut retry = kopiur_api::RestoreRetryStatus {
        attempts,
        first_failed_at: Some(first_failed_at.clone()),
        next_attempt_at: None,
        counted_job_uid: observed.job_uid.map(str::to_string),
        last_failure: retry_failure(observed.failure),
    };
    let out_of_attempts = limits.max_attempts.is_some_and(|max| attempts >= max);
    let out_of_time = limits.within.is_some_and(|within| {
        chrono::DateTime::parse_from_rfc3339(&first_failed_at)
            .is_ok_and(|first| (now - first.to_utc()).num_seconds() > within.as_secs() as i64)
    });
    if out_of_attempts || out_of_time {
        return MoverFailureDisposition::Exhausted { retry };
    }
    let delay = retry_backoff(attempts, limits.initial, limits.max);
    retry.next_attempt_at =
        Some((now + chrono::Duration::seconds(delay.as_secs() as i64)).to_rfc3339());
    MoverFailureDisposition::Retry {
        retry,
        recreate_target,
    }
}

/// The controller's own copy of why an attempt failed. The mover's failure
/// block and its Job are both removed before the next attempt, so this is what
/// is left to read. Pure.
pub(super) fn retry_failure(
    failure: Option<&kopiur_api::common::FailureBlock>,
) -> Option<kopiur_api::RetryFailure> {
    let f = failure?;
    Some(kopiur_api::RetryFailure {
        class: f.kopia_error_class.clone(),
        op: f.op.clone(),
        message: kopiur_kopia::KopiaErrorClass::from_label(&f.kopia_error_class)
            .summary()
            .to_string(),
    })
}

/// How long until the next attempt may start; `None` when it may start now
/// (no retry pending, the time has come, or the stamp is unreadable). Pure.
pub(super) fn retry_wait(
    retry: Option<&kopiur_api::RestoreRetryStatus>,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<std::time::Duration> {
    let next = retry?.next_attempt_at.as_deref()?;
    let next = chrono::DateTime::parse_from_rfc3339(next).ok()?.to_utc();
    let secs = (next - now).num_seconds();
    (secs > 0).then(|| std::time::Duration::from_secs(secs as u64))
}

/// Whether a claim recorded `Failed` should be driven again because its
/// failure was a repository outage. Pure.
///
/// This is what heals a claim that failed BEFORE the upgrade to a build with
/// retries, and it is deliberately narrow, because the mover never clears its
/// failure block:
///
/// - Only [`ClaimReason::MoverJobFailed`] qualifies. A `PopulateHijacked`
///   claim can carry a stale `RepositoryUnavailable` block from an earlier
///   pod, and its prime PVC holds half-written data that must survive; a
///   reason this build cannot parse is never re-driven either.
/// - The stored block must itself be a repository outage.
/// - The policy must allow another attempt.
pub(super) fn failed_claim_retryable(
    record: &RestoreClaimStatus,
    policy: kopiur_api::RepositoryOutagePolicy,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    use crate::failure::FailureShape;
    match record.phase.as_ref() {
        Some(RestoreClaimPhase::Failed) => {}
        Some(
            RestoreClaimPhase::Pending
            | RestoreClaimPhase::Populating
            | RestoreClaimPhase::Rebinding
            | RestoreClaimPhase::Populated
            | RestoreClaimPhase::AlreadyBound
            | RestoreClaimPhase::Unknown(_),
        )
        | None => return false,
    }
    match record.reason.as_deref().and_then(ClaimReason::parse) {
        Some(ClaimReason::MoverJobFailed) => {}
        Some(
            ClaimReason::AwaitingPvcDataSourceRef
            | ClaimReason::AwaitingPodSchedule
            | ClaimReason::WaitingForSnapshot
            | ClaimReason::RepositoryNotReady
            | ClaimReason::RepositorySuspended
            | ClaimReason::RestoreReferentMissing
            | ClaimReason::SourceResolved
            | ClaimReason::PopulatingPrimePvc
            | ClaimReason::NoSnapshotContinue
            | ClaimReason::RestoreSucceeded
            | ClaimReason::TargetAlreadyBound
            | ClaimReason::ClaimRecreated
            | ClaimReason::MoverPodWedged
            | ClaimReason::PopulateHijacked
            | ClaimReason::SnapshotNotFound
            | ClaimReason::SourcePathAmbiguous
            | ClaimReason::LostRebind
            | ClaimReason::AwaitingRepositoryRetry
            | ClaimReason::RepositoryRetriesExhausted,
        )
        | None => return false,
    }
    match crate::failure::failure_shape(record.failure.as_ref()) {
        FailureShape::RepositoryUnreachable | FailureShape::RepositoryLostMidWrite => {}
        FailureShape::NoEvidence | FailureShape::RepositoryOther | FailureShape::Other => {
            return false;
        }
    }
    // A populator prime can always be recreated, and the Job's uid and pod
    // count are not known here: ask the same decision function the driver
    // uses, with the most cautious reading of both.
    let observed = ObservedFailure {
        failure: record.failure.as_ref(),
        job_uid: None,
        pod_attempts: None,
    };
    match mover_failure_disposition(
        observed,
        DirtyTarget::Recreatable,
        policy,
        record.retry.as_ref(),
        now,
    ) {
        MoverFailureDisposition::Retry { .. } => true,
        MoverFailureDisposition::Terminal
        | MoverFailureDisposition::Exhausted { .. }
        | MoverFailureDisposition::AlreadyCounted => false,
    }
}

/// The status message for a restore waiting to run again after a repository
/// outage. Pure. Byte-stable between attempts (it embeds the attempt number and
/// an absolute time, never a countdown), so it does not churn status.
pub(super) fn repository_retry_message(
    subject: &str,
    retry: &kopiur_api::RestoreRetryStatus,
    repository: Option<&str>,
) -> String {
    let why = retry
        .last_failure
        .as_ref()
        .map(|f| f.message.as_str())
        .filter(|m| !m.is_empty())
        .unwrap_or("the repository could not be reached");
    let when = retry
        .next_attempt_at
        .as_deref()
        .unwrap_or("the next reconcile");
    let fix = match repository {
        Some(name) => format!("check Repository `{name}`"),
        None => "check the repository".to_string(),
    };
    format!(
        "{subject}: attempt {} failed: {why}; retrying at {when}. Fix: {fix}.",
        retry.attempts
    )
}

/// The status message for a restore that stopped retrying. Pure.
pub(super) fn repository_retries_exhausted_message(
    subject: &str,
    retry: &kopiur_api::RestoreRetryStatus,
) -> String {
    format!(
        "{subject}: gave up after {} failed attempt(s) to reach the repository \
         (policy.repositoryRetry). Fix: restore repository access, then re-create it to retry.",
        retry.attempts
    )
}

/// Whether a `Failed` direct restore may still be retried after a repository
/// outage. Exhaustive: match it without a `_` arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RetryEligibility {
    /// Look at the mover Job and decide (the Job has the final say).
    Eligible,
    /// The failure is final.
    NotEligible,
}

/// Whether the reconcile-entry guard should look at a `Failed` direct restore
/// again instead of treating it as settled. Pure.
///
/// - **Armed only.** `status.retry` is written when a mover Job is launched by
///   a build that has retries. A restore that failed BEFORE the upgrade has no
///   such record and is never re-run: its target PVC may hold newer data by now.
/// - Not a failure this operator declared final for another reason
///   (`MoverPodWedged`, or retries already exhausted).
/// - The mover's failure block reads as a repository outage and retries are
///   on. That includes an outage that just used up the last attempt: the
///   driver is what records it as exhausted. This is the optimistic reading
///   (one pod, uid not yet known); the driver repeats the decision against the
///   live Job.
pub(super) fn direct_retry_eligibility(
    restore: &Restore,
    now: chrono::DateTime<chrono::Utc>,
) -> RetryEligibility {
    let Some(status) = restore.status.as_ref() else {
        return RetryEligibility::NotEligible;
    };
    let Some(retry) = status.retry.as_ref() else {
        return RetryEligibility::NotEligible;
    };
    match status.phase.as_ref() {
        Some(RestorePhase::Failed) => {}
        Some(
            RestorePhase::Pending
            | RestorePhase::Resolving
            | RestorePhase::Restoring
            | RestorePhase::Completed
            | RestorePhase::Unknown(_),
        )
        | None => return RetryEligibility::NotEligible,
    }
    let final_reason = status.conditions.iter().any(|c| {
        c.type_ == crate::consts::READY_CONDITION
            && (c.reason == crate::consts::MOVER_POD_WEDGED_REASON
                || c.reason == crate::consts::REPOSITORY_RETRIES_EXHAUSTED_REASON)
    });
    if final_reason {
        return RetryEligibility::NotEligible;
    }
    let observed = ObservedFailure {
        failure: status.failure.as_ref(),
        job_uid: None,
        pod_attempts: Some(1),
    };
    match mover_failure_disposition(
        observed,
        direct_dirty_target(&restore.spec.target, restore.spec.options.as_ref()),
        kopiur_api::repository_outage_policy(restore.spec.policy.as_ref()),
        Some(retry),
        now,
    ) {
        // `Exhausted` goes to the driver too: it is the driver that records
        // the restore as `RepositoryRetriesExhausted`, after which the reason
        // check above keeps it out for good.
        MoverFailureDisposition::Retry { .. } | MoverFailureDisposition::Exhausted { .. } => {
            RetryEligibility::Eligible
        }
        MoverFailureDisposition::Terminal | MoverFailureDisposition::AlreadyCounted => {
            RetryEligibility::NotEligible
        }
    }
}

/// Whether a restore that is waiting to run again after a repository outage may
/// still start another attempt. `false` once `repositoryRetry.within` has
/// passed, `maxAttempts` is reached, or retries were turned off. Pure.
///
/// [`mover_failure_disposition`] decides this when a mover FAILS. This is the
/// same budget checked BEFORE an attempt starts, and while waiting for one: a
/// restore that failed once with `within: 6h` and then waited through a
/// day-long outage must not write into its target when the repository returns.
///
/// Only a record with a counted failure has a budget to spend; the
/// `attempts: 0` record written at launch never stops anything.
pub(super) fn retry_budget_spent(
    retry: Option<&kopiur_api::RestoreRetryStatus>,
    policy: kopiur_api::RepositoryOutagePolicy,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    let Some(retry) = retry.filter(|r| r.attempts > 0) else {
        return false;
    };
    let limits = match policy {
        kopiur_api::RepositoryOutagePolicy::Fail => return true,
        kopiur_api::RepositoryOutagePolicy::Retry(limits) => limits,
    };
    let out_of_attempts = limits.max_attempts.is_some_and(|max| retry.attempts >= max);
    let out_of_time = limits.within.is_some_and(|within| {
        retry
            .first_failed_at
            .as_deref()
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
            .is_some_and(|first| (now - first.to_utc()).num_seconds() > within.as_secs() as i64)
    });
    out_of_attempts || out_of_time
}
