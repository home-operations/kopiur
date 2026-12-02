//! The populator / PVC handover: which delivery a target gets, the
//! prime→consumer rebind handshake, the reconcile-entry terminality guard, and the
//! handover's actionable messages.

use k8s_openapi::api::core::v1::PersistentVolumeClaim;

use kopiur_api::{RestorePhase, RestoreTarget};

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

/// Whether `phase` lets the reconcile-entry guard short-circuit — i.e. whether
/// the whole `Restore` is settled. Pure.
///
/// A DIRECT restore is one-shot: both `Completed` (the mover wrote the target
/// PVC itself) and `Failed` are terminal, and a retry is a NEW `Restore`.
///
/// A POPULATOR short-circuits on NEITHER, and both exceptions are load-bearing:
/// - `Completed` — the mover stamps it on finishing the PRIME PVC while the
///   prime→consumer rebind is still pending, so the pass must fall through to
///   [`crate::restore::drive_populator_fanout`] to finish the handover.
/// - `Failed` (#443) — the Restore-level phase is now the AGGREGATE over its
///   claims, and one failed claim must not stop its siblings. Terminality moved
///   to the CLAIM ([`kopiur_api::RestoreClaimPhase::is_terminal`] via
///   [`claim_drive`](super::claim_drive), which returns [`ClaimDrive::Settled`](super::ClaimDrive::Settled) for a failed claim
///   under a live claimant), so a failed claim rests exactly as it used to while
///   the rest of the fan-out proceeds.
///
/// **The `Failed` relaxation and [`ClaimReason::artifacts_reapable`](super::ClaimReason::artifacts_reapable) are ONE
/// change and must stay one change.** `crate::restore::fail_populate_hijacked` leaves its
/// prime PVC standing because it holds half-written data; what used to protect
/// that prime was precisely this guard refusing to fall through. With the
/// relaxation, the protection is `artifacts_reapable` refusing
/// `PopulateHijacked` in `crate::restore::reap_claim_artifacts`. Relax one without the
/// other and a hijacked populate loses its prime — and reports success over it.
pub(in crate::restore) fn phase_is_terminal_at_guard(
    phase: &RestorePhase,
    state: PopulatorState,
) -> bool {
    match phase {
        RestorePhase::Failed | RestorePhase::Completed => state == PopulatorState::DirectTarget,
        RestorePhase::Pending | RestorePhase::Resolving | RestorePhase::Restoring => false,
        // Not terminal: an uninterpretable phase must not short-circuit the
        // reconcile into "nothing left to do".
        RestorePhase::Unknown(_) => false,
    }
}

/// True once `pvc` is bound to a `PersistentVolume`. Pure.
pub(in crate::restore) fn pvc_is_bound(pvc: &PersistentVolumeClaim) -> bool {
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
pub(in crate::restore) enum PopulatorHandshake {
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
pub(in crate::restore) fn populator_handshake(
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
pub(in crate::restore) fn target_already_bound_message(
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
pub(in crate::restore) fn lost_rebind_message(consumer_name: &str, kept_pv: &str) -> String {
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
pub(in crate::restore) fn populate_hijacked_message(
    consumer_name: &str,
    bound_volume: Option<&str>,
) -> String {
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
pub(in crate::restore) fn reaped_populate_artifacts_note(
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
