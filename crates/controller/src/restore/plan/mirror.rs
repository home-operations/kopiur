//! Mirroring a single claim's record onto the `Restore`'s own top-level status
//! (#443), so a one-claim populator reads exactly like a direct restore.

use kopiur_api::RestoreClaimStatus;

use super::{ClaimReason, aggregate_claims, claim_rearmed, claims_summary};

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
    /// ([`awaiting_claim_status`](super::awaiting_claim_status)) owns that surface; this variant exists so the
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
///   unpinned until [`claim_finalize_pin`](super::claim_finalize_pin)'s `own.or(top_level)` reads that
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
///   ([`awaiting_claim_status`](super::awaiting_claim_status), finding 6).
///
/// `target` is a display surface, never a decision input, so a single claim
/// always writes it from its record — `pvcPrime` names the prime being written
/// while the handshake is in flight and is nulled once it is over — and several
/// claims null it (idempotent: nulling an absent key is a server-side no-op).
///
/// The mirrored `resolved` is CONTROLLER-owned top-level state — a copy — and is
/// distinct from the claim's own `claims.<pvc>.resolved`, which that claim's
/// mover writes and which [`claim_merge_body`](super::claim_merge_body) never touches on the same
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
