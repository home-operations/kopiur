use super::*;

#[test]
fn pinned_decision_reads_the_pinned_outcome_and_never_re_resolves() {
    // A pinned `NoSnapshot` is always the deploy-or-restore Empty decision — even
    // if a kopiaSnapshotID somehow co-exists, NoSnapshot wins (data-safety: a later
    // snapshot must never retarget a volume that already came up empty).
    assert_eq!(
        pinned_decision(Some(&resolved_with(
            Some(ResolutionOutcome::NoSnapshot),
            None
        ))),
        Some(Resolution::Empty)
    );

    // A pinned snapshot id resolves to that id (with the explicit Snapshot outcome…).
    assert_eq!(
        pinned_decision(Some(&resolved_with(
            Some(ResolutionOutcome::Snapshot),
            Some("k7")
        ))),
        Some(Resolution::Snapshot("k7".into()))
    );
    // …and a LEGACY pin (id present, `resolution` field absent) reads the same,
    // so an in-flight restore pinned before this field existed keeps its target.
    assert_eq!(
        pinned_decision(Some(&resolved_with(None, Some("k7")))),
        Some(Resolution::Snapshot("k7".into()))
    );

    // A fresh, un-pinned restore must resolve.
    assert_eq!(pinned_decision(None), None);
}

/// #443: everything `pinned_decision` used to do for a POPULATOR now happens per
/// claim, keyed on that claim's own pin and phase. The two arms that only ever
/// existed for a populator — the pre-fix `Completed`-but-unpinned back-fill and
/// the #233 already-bound carve-out from it — must still be exactly as careful,
/// or a re-created claim comes up EMPTY instead of restoring.
#[test]
fn the_populator_arms_of_pinned_decision_moved_intact_onto_the_claim() {
    use kopiur_api::{RestoreClaimPhase as P, RestoreClaimStatus};

    let record = |phase: Option<P>, resolved: Option<ResolvedRestore>| RestoreClaimStatus {
        uid: Some("u1".into()),
        phase,
        resolved,
        ..Default::default()
    };

    // The pre-fix stuck populator: the claim reads `Populated` with NOTHING pinned.
    // A snapshot-resolved claim ALWAYS pins before it can be Populated, so this
    // unambiguously means the decision was "empty" — back-fill, do NOT re-resolve.
    assert_eq!(
        claim_pinned_decision(&record(Some(P::Populated), None)),
        Some(Resolution::Empty)
    );
    // The #233 carve-out: an already-bound no-op on a DEFERRED source never ran the
    // mover, and the mover is what pins a deferred source. Back-filling `NoSnapshot`
    // here would durably record "this restore decided to come up empty".
    assert_eq!(
        claim_pinned_decision(&record(Some(P::AlreadyBound), None)),
        None
    );
    // A real pin is honored either way, so a re-created claim restores the SAME
    // snapshot (ADR §4.6: pinned once, never re-resolved).
    assert_eq!(
        claim_pinned_decision(&record(
            Some(P::AlreadyBound),
            Some(resolved_with(Some(ResolutionOutcome::NoSnapshot), None))
        )),
        Some(Resolution::Empty)
    );
    assert_eq!(
        claim_pinned_decision(&record(
            Some(P::AlreadyBound),
            Some(resolved_with(Some(ResolutionOutcome::Snapshot), Some("k9")))
        )),
        Some(Resolution::Snapshot("k9".into()))
    );
    // A fresh claim resolves.
    assert_eq!(claim_pinned_decision(&record(None, None)), None);
}

/// #443 review item 2 — the steady Settled sweep exists for ONE shape: a
/// finished claim whose finalize crashed and left an orphan prime. It must NOT
/// touch a `Failed` claim's mover Job or prime: the record tells the user to
/// read that Job's pod logs, restore movers carry no TTL, and pre-#443 both
/// survived until the user acted (a `Failed` populator was terminal at the
/// guard). Sweeping them 120 s later deletes the evidence the message points at.
#[test]
fn a_settled_failed_claim_keeps_its_job_and_prime_for_the_user_to_read() {
    use crate::consts::{
        MOVER_JOB_FAILED_REASON, MOVER_POD_WEDGED_REASON, POPULATE_HIJACKED_REASON,
        RESTORE_POPULATED_REASON, RESTORE_TARGET_ALREADY_BOUND_REASON,
    };
    use kopiur_api::RestoreClaimPhase as P;

    // The crash-recovery shape the sweep is FOR.
    assert!(settled_artifacts_reapable(&claim_record(
        Some(P::Populated),
        Some(RESTORE_POPULATED_REASON)
    )));
    assert!(settled_artifacts_reapable(&claim_record(
        Some(P::AlreadyBound),
        Some(RESTORE_TARGET_ALREADY_BOUND_REASON)
    )));

    // Every failure keeps its artifacts until the claim is re-armed or dropped.
    for reason in [
        MOVER_JOB_FAILED_REASON,
        MOVER_POD_WEDGED_REASON,
        POPULATE_HIJACKED_REASON,
        crate::consts::SOURCE_PATH_AMBIGUOUS_REASON,
        crate::consts::RESTORE_SNAPSHOT_NOT_FOUND_REASON,
    ] {
        assert!(
            !settled_artifacts_reapable(&claim_record(Some(P::Failed), Some(reason))),
            "a Failed/{reason} claim must keep its Job and prime"
        );
    }

    // The hijack refusal still holds through the wider gate too — the two
    // predicates protect different things and neither may be dropped.
    assert!(!claim_artifacts_reapable(Some(POPULATE_HIJACKED_REASON)));

    // Unsettled phases cannot reach this arm; encoded as "leave it alone"
    // rather than a panic, so a hand-patched status cannot crash the loop.
    for phase in [
        None,
        Some(P::Pending),
        Some(P::Populating),
        Some(P::Rebinding),
    ] {
        assert!(!settled_artifacts_reapable(&claim_record(phase, None)));
    }
    assert!(!settled_artifacts_reapable(&claim_record(
        Some(P::Unknown("Staging".into())),
        None
    )));
}

/// #443 review item 1 — the zero-claimant pass must NULL the records of
/// claimants that are gone in the SAME patch that parks. Writing the park alone
/// left them standing, so the next pass 30 s later re-reaped them and
/// re-published `OrphanedPrimePvcReaped`, forever, for every app torn down with
/// its populator left in place.
#[test]
fn the_zero_claimant_park_nulls_the_records_of_gone_claimants() {
    let restore = restore_with_anchor(None);
    let (reason, message) = claims_summary(&ClaimsAggregate::NoClaims);

    let status = awaiting_claim_status(&restore, reason, &message, &["postgres-data".to_string()]);
    assert_eq!(
        status["claims"]["postgres-data"],
        serde_json::Value::Null,
        "the null must be EXPLICIT — an omitted key leaves the record standing: {status}"
    );
    // The pre-#443 zero-claim surface is unchanged.
    assert_eq!(status["phase"], "Pending");
    assert_eq!(status["target"]["pvcPrime"], "awaiting-claim");
    assert!(
        status["conditions"]
            .as_array()
            .expect("conditions array")
            .iter()
            .any(|c| c["type"] == "AwaitingClaim"
                && c["status"] == "True"
                && c["reason"] == crate::consts::AWAITING_PVC_DATA_SOURCE_REF_REASON),
        "{status}"
    );

    // Nothing gone ⇒ no `claims` key at all, so the steady zero-claim heartbeat
    // is a no-op under the deep merge predicate rather than a write every 30s.
    let quiet = awaiting_claim_status(&restore, reason, &message, &[]);
    assert!(quiet.get("claims").is_none(), "{quiet}");
    assert!(
        crate::io::status_merge_patch_is_noop(
            Some(&serde_json::json!({
                "phase": "Pending",
                "observedGeneration": 1,
                "conditions": quiet["conditions"].clone(),
                "target": { "pvcPrime": "awaiting-claim" },
            })),
            &quiet
        ),
        "an unchanged zero-claim park must not re-write: {quiet}"
    );
}
