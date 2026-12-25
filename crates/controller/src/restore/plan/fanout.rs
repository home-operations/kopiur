//! The fanned-out populator's AGGREGATE (#443): how each claim counts, the tally
//! and phase the Restore derives from its claims, and the fan-out status a pass
//! writes (including the awaiting-claim placeholder).

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;

use kopiur_api::{Restore, RestoreClaimPhase, RestoreClaimStatus, RestorePhase};

use crate::io;

use super::{
    ClaimDrive, apply_claims_mirror, claim_artifacts_reapable, claim_merge_body, claims_mirror,
    existing_conditions, mirrored_report, mirrored_resolved_condition, prime_pvc_name,
    restore_ready_status_on,
};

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
/// [`restore_ready_outcome`](super::restore_ready_outcome)) follows automatically.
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

/// The `status.target.pvcPrime` value a zero-claim populator parks with. It is a
/// SENTINEL, not a prime name — the pre-fan-out driver never wrote a real
/// `prime-<uid>` there — which is why it is neither an adoption signal
/// ([`legacy_adoption`](super::legacy_adoption)) nor a value worth copying into a claim record
/// ([`adopt_legacy_claim`](super::adopt_legacy_claim)).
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
        crate::consts::AWAITING_CLAIM_CONDITION,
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
        crate::consts::AWAITING_CLAIM_CONDITION,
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
