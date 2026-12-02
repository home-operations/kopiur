//! Adopting a pre-#443 (single-claim) populator status into the per-claim
//! `status.claims` model.

use k8s_openapi::api::core::v1::PersistentVolumeClaim;

use kopiur_api::{RestoreClaimPhase, RestoreClaimStatus, RestorePhase};

use super::{AWAITING_CLAIM_SENTINEL, ClaimReason, prime_pvc_name, pvc_is_bound};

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
/// `status.claims`. The gate on [`crate::restore::adopt_legacy_claims`], pure and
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
/// filesystem, which is what [`crate::restore::JobNameReuse::LegacyShared`] exists to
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
