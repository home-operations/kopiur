use super::*;

/// Deploy-or-restore, one claim: the pinned "no snapshot" decision must be
/// visible at `status.resolved` — a later snapshot must never be able to
/// retarget the volume — and the outcome must be SELF-DESCRIBING
/// (`Resolved=True/NoSnapshotContinue`) rather than looking like a restore that
/// wrote data.
#[test]
fn a_lone_deploy_or_restore_claim_pins_its_decision_to_the_top_level_status() {
    use crate::consts::NO_SNAPSHOT_CONTINUE_REASON;
    use kopiur_api::RestoreClaimPhase as P;

    let claims = claims_of(&[(
        "data",
        mirror_record(
            P::Populated,
            NO_SNAPSHOT_CONTINUE_REASON,
            "provisioned an empty volume",
            Some(ResolutionOutcome::NoSnapshot),
        ),
    )]);
    let status = mirrored_status(&claims);

    assert_eq!(
        status["resolved"]["resolution"],
        serde_json::json!("NoSnapshot"),
        "{status}"
    );
    assert_eq!(status["target"]["pvcRef"]["name"], "data", "{status}");
    let resolved = condition_of(&status, "Resolved").expect("a Resolved condition");
    assert_eq!(resolved["status"], "True", "{resolved}");
    assert_eq!(
        resolved["reason"], NO_SNAPSHOT_CONTINUE_REASON,
        "{resolved}"
    );
    let ready = condition_of(&status, "Ready").expect("a Ready condition");
    assert_eq!(ready["reason"], NO_SNAPSHOT_CONTINUE_REASON, "{ready}");
    assert_eq!(ready["message"], "provisioned an empty volume", "{ready}");
}

/// The #233 no-op, one claim: the completion must say WHY nothing happened, in
/// the claim's own words. The aggregate wording ("1/1 claims settled") does not
/// tell the user their live volume was left untouched, or how to actually
/// restore into it.
#[test]
fn a_lone_already_bound_claim_reports_its_own_reason_and_clears_the_mirror() {
    use crate::consts::RESTORE_TARGET_ALREADY_BOUND_REASON;
    use kopiur_api::RestoreClaimPhase as P;

    let claims = claims_of(&[(
        "data",
        mirror_record(
            P::AlreadyBound,
            RESTORE_TARGET_ALREADY_BOUND_REASON,
            &target_already_bound_message("data", Some("pv-1")),
            None,
        ),
    )]);
    let status = mirrored_status(&claims);

    assert_eq!(status["phase"], "Completed", "{status}");
    let ready = condition_of(&status, "Ready").expect("a Ready condition");
    assert_eq!(ready["status"], "True", "{ready}");
    assert_eq!(
        ready["reason"], RESTORE_TARGET_ALREADY_BOUND_REASON,
        "{ready}"
    );
    assert!(
        ready["message"]
            .as_str()
            .unwrap_or_default()
            .contains("already bound"),
        "the mirrored message is the CLAIM's, verbatim: {ready}"
    );
    // Nothing pinned: the mirror leaves the top-level `resolved` UNTOUCHED
    // (wave 2, finding 5 — a `null` here erased an adopted legacy mover's pin
    // before `claim_finalize_pin` could fall back to it). The handshake is over,
    // so the reaped prime is no longer advertised.
    assert!(
        status.get("resolved").is_none(),
        "an unpinned single claim must not name `resolved` at all: {status}"
    );
    assert_eq!(
        status["target"]["pvcPrime"],
        serde_json::Value::Null,
        "{status}"
    );
    // A `Resolved` condition would be news about the SOURCE; an already-bound
    // no-op is news about the handshake, so none is written.
    assert!(condition_of(&status, "Resolved").is_none(), "{status}");
}

/// A real restore mirrors its snapshot pin; an in-flight one mirrors the prime
/// it is writing, so `status.target.pvcPrime` still names the volume to look at.
#[test]
fn a_lone_claim_mirrors_its_pin_and_its_prime_through_the_handshake() {
    use crate::consts::{POPULATING_PRIME_PVC_REASON, RESTORE_POPULATED_REASON};
    use kopiur_api::RestoreClaimPhase as P;

    let done = claims_of(&[(
        "data",
        mirror_record(
            P::Populated,
            RESTORE_POPULATED_REASON,
            "restored and rebound",
            Some(ResolutionOutcome::Snapshot),
        ),
    )]);
    let status = mirrored_status(&done);
    assert_eq!(
        status["resolved"]["resolution"],
        serde_json::json!("Snapshot")
    );
    assert_eq!(
        condition_of(&status, "Ready").expect("Ready")["reason"],
        RESTORE_POPULATED_REASON
    );

    let mut populating = mirror_record(
        P::Populating,
        POPULATING_PRIME_PVC_REASON,
        "restoring into the prime PVC",
        None,
    );
    populating.pvc_prime = Some("prime-u1".into());
    let status = mirrored_status(&claims_of(&[("data", populating)]));
    assert_eq!(status["target"]["pvcPrime"], "prime-u1", "{status}");
    assert_eq!(status["phase"], "Restoring", "{status}");
}

/// ZERO claims: the park owns that surface, and it must clear a departed single
/// claim's mirrored `pvcRef` — a merge patch merges objects key by key, so
/// writing only the sentinel would leave the gone claim advertised beside it.
#[test]
fn the_zero_claim_park_clears_a_departed_claims_mirror() {
    let empty = std::collections::BTreeMap::new();
    assert_eq!(claims_mirror(&empty), ClaimsMirror::NoClaims);

    let park = awaiting_claim_status(
        &restore_with_anchor(None),
        crate::consts::AWAITING_PVC_DATA_SOURCE_REF_REASON,
        "m",
        &[],
    );
    assert_eq!(park["target"]["pvcPrime"], "awaiting-claim", "{park}");
    assert_eq!(park["target"]["pvcRef"], serde_json::Value::Null, "{park}");
    // Nothing was dropped, so nothing is cleared: a park over a GENUINE
    // pre-fan-out status (no records, a legacy top-level pin) must leave that
    // pin standing for adoption to read.
    assert!(park.get("resolved").is_none(), "{park}");

    // Wave 2, finding 6: dropping the LAST record nulls the top-level mirror in
    // the same patch, so an empty `claims` beside a present `resolved` can only
    // ever mean a genuine pre-fan-out status.
    let last_gone = awaiting_claim_status(
        &restore_with_anchor(None),
        crate::consts::AWAITING_PVC_DATA_SOURCE_REF_REASON,
        "m",
        &["data".to_string()],
    );
    assert_eq!(
        last_gone["resolved"],
        serde_json::Value::Null,
        "{last_gone}"
    );
    assert_eq!(last_gone["claims"]["data"], serde_json::Value::Null);
    assert_eq!(last_gone["target"]["pvcRef"], serde_json::Value::Null);
    assert_eq!(last_gone["target"]["pvcPrime"], "awaiting-claim");
}

/// Wave 2, finding 5 — the single-claim mirror over (claim pinned?, previous
/// top-level pin present?, claim count). `resolved` is the deploy-or-restore
/// DECISION surface and the legacy-adoption signal, so the mirror writes it only
/// when the claim is pinned, nulls it only when the controller is RESETTING
/// (Single→Many, a re-arm, a dropped sibling), and otherwise leaves it alone —
/// an unpinned claim's `null` erased an adopted LEGACY mover's top-level pin
/// before `claim_finalize_pin`'s `own.or(top_level)` could read it.
#[test]
fn the_single_claim_mirror_writes_a_pin_but_never_nulls_an_unpinned_one() {
    use crate::consts::{POPULATING_PRIME_PVC_REASON, RESTORE_POPULATED_REASON};
    use kopiur_api::RestoreClaimPhase as P;

    let pinned = || {
        mirror_record(
            P::Populated,
            RESTORE_POPULATED_REASON,
            "restored",
            Some(ResolutionOutcome::Snapshot),
        )
    };
    let unpinned = || {
        let mut r = mirror_record(P::Populating, POPULATING_PRIME_PVC_REASON, "writing", None);
        r.pvc_prime = Some("prime-u1".into());
        r
    };
    let legacy_pinned = restore_with_legacy_pin();
    let bare = restore_with_anchor(None);
    let none = std::collections::BTreeMap::new();

    for (restore, top_level_present) in [(&legacy_pinned, true), (&bare, false)] {
        // Pinned, one claim ⇒ written (whatever stood there before).
        let one = claims_of(&[("data", pinned())]);
        let s = fanout_status(restore, &existing_conditions(restore), &none, &one, &[]);
        assert_eq!(
            s["resolved"]["resolution"],
            serde_json::json!("Snapshot"),
            "top_level_present={top_level_present}: {s}"
        );
        assert_eq!(s["target"]["pvcRef"]["name"], "data");

        // Unpinned, one claim ⇒ `resolved` OMITTED — the adopted legacy pin (or
        // nothing) stays. `target` still names the prime being written.
        let one = claims_of(&[("data", unpinned())]);
        let s = fanout_status(restore, &existing_conditions(restore), &none, &one, &[]);
        assert!(
            s.get("resolved").is_none(),
            "top_level_present={top_level_present}: {s}"
        );
        assert_eq!(s["target"]["pvcPrime"], "prime-u1");
        // …and the same on the heartbeat, where `prev` is that same record.
        let s = fanout_status(restore, &existing_conditions(restore), &one, &one, &[]);
        assert!(s.get("resolved").is_none(), "{s}");

        // Unpinned, one claim, but the CLAIMANT CHANGED (a re-arm): the pin that
        // stands is the dead claimant's — reset it (finding 2's top-level twin).
        let mut fresh = unpinned();
        fresh.uid = Some("u-new".into());
        let rearmed = claims_of(&[("data", fresh)]);
        let s = fanout_status(
            restore,
            &existing_conditions(restore),
            &claims_of(&[("data", pinned())]),
            &rearmed,
            &[],
        );
        assert_eq!(s["resolved"], serde_json::Value::Null, "{s}");

        // Unpinned survivor while a SIBLING's record is dropped: the dropped
        // claim's mirrored pin is stale — reset it.
        let s = fanout_status(
            restore,
            &existing_conditions(restore),
            &claims_of(&[("data", unpinned()), ("logs", pinned())]),
            &claims_of(&[("data", unpinned())]),
            &["logs".to_string()],
        );
        assert_eq!(s["resolved"], serde_json::Value::Null, "{s}");

        // Two claims from a Single ⇒ nulls; two claims from two ⇒ omitted.
        let mut second = pinned();
        second.uid = Some("u2".into());
        let two = claims_of(&[("data", pinned()), ("logs", second)]);
        let s = fanout_status(
            restore,
            &existing_conditions(restore),
            &claims_of(&[("data", pinned())]),
            &two,
            &[],
        );
        assert_eq!(s["resolved"], serde_json::Value::Null, "{s}");
        assert_eq!(s["target"], serde_json::Value::Null, "{s}");
        let s = fanout_status(restore, &existing_conditions(restore), &two, &two, &[]);
        assert!(s.get("resolved").is_none(), "{s}");
    }
}

/// A `Restore` carrying a LEGACY top-level pin (pre-fan-out status shape).
fn restore_with_legacy_pin() -> Restore {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": "r", "namespace": "ns", "generation": 1 },
        "spec": {
            "source": { "fromPolicy": { "name": "cfg" } },
            "target": { "populator": {} }
        },
        "status": {
            "phase": "Restoring",
            "resolved": { "resolution": "Snapshot", "kopiaSnapshotID": "legacy1" },
            "target": { "pvcRef": { "name": "data" }, "pvcPrime": "prime-u1" }
        }
    }))
    .expect("valid Restore")
}
