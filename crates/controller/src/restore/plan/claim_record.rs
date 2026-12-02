//! Writing a claim record: which keys the controller vs the mover own, the merge
//! body a pass PATCHes, and the transition / failure-count / re-arm predicates.

use kopiur_api::RestoreClaimStatus;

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
/// claimant's pin in place, so [`claim_pinned_decision`](super::claim_pinned_decision) short-circuited on it
/// and a re-created PVC under `Continue` was provisioned EMPTY again although a
/// snapshot now matched — or restored a stale mover pin, or showed a stale
/// failure block beside a fresh `Pending`. A uid change is exactly the
/// [`ClaimDrive::ReArm`](super::ClaimDrive::ReArm) outcome: `Drive` carries the recorded uid forward and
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
pub(in crate::restore) fn claim_key_ownership() -> [&'static [&'static str]; 3] {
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
/// nothing to reap under an unknown uid — the same rule as [`claim_drive`](super::claim_drive)).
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
