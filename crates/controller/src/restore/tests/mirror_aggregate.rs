use super::*;

/// SEVERAL claims: there is no single top-level answer, so `resolved`/`target`
/// are CLEARED and the conditions carry the aggregate. A `Restore` that ran with
/// one claim and later gained a second must not keep advertising the first
/// claim's pin as the whole restore's.
#[test]
fn several_claims_clear_the_mirror_and_report_the_aggregate() {
    use crate::consts::RESTORE_POPULATED_REASON;
    use kopiur_api::RestoreClaimPhase as P;

    let mut second = mirror_record(
        P::Populated,
        RESTORE_POPULATED_REASON,
        "restored",
        Some(ResolutionOutcome::NoSnapshot),
    );
    second.uid = Some("u2".into());
    let two = claims_of(&[
        (
            "data",
            mirror_record(
                P::Populated,
                RESTORE_POPULATED_REASON,
                "restored",
                Some(ResolutionOutcome::Snapshot),
            ),
        ),
        ("logs", second),
    ]);
    assert_eq!(claims_mirror(&two), ClaimsMirror::Many);

    // The Single→Many TRANSITION: the previous pass mirrored `data`'s pin, so
    // this pass must explicitly null it (wave 2, finding 5).
    let was_single = claims_of(&[(
        "data",
        mirror_record(
            P::Populated,
            RESTORE_POPULATED_REASON,
            "restored",
            Some(ResolutionOutcome::Snapshot),
        ),
    )]);
    let anchored = restore_with_anchor(None);
    let status = fanout_status(
        &anchored,
        &existing_conditions(&anchored),
        &was_single,
        &two,
        &[],
    );
    assert_eq!(
        status["resolved"],
        serde_json::Value::Null,
        "a two-claim Restore must not advertise one claim's pin as its own: {status}"
    );
    assert_eq!(status["target"], serde_json::Value::Null, "{status}");
    // Many→Many heartbeat: nothing to clear, so `resolved` is not named — a
    // `null` there is what erased an adopted legacy pin (finding 5).
    let steady = fanout_status(&anchored, &existing_conditions(&anchored), &two, &two, &[]);
    assert!(
        steady.get("resolved").is_none(),
        "the many-claim heartbeat must leave `resolved` alone: {steady}"
    );
    let status = mirrored_status(&two);
    assert!(
        condition_of(&status, "Ready").expect("Ready")["message"]
            .as_str()
            .unwrap_or_default()
            .contains("2/2 claims settled"),
        "several claims report the AGGREGATE: {status}"
    );

    // Clearing an already-absent key is a server-side no-op, so the many-claim
    // heartbeat does not re-write just to null what was never there.
    let current = serde_json::json!({
        "phase": status["phase"].clone(),
        "observedGeneration": status["observedGeneration"].clone(),
        "conditions": status["conditions"].clone(),
        "claims": { "data": {}, "logs": {} },
    });
    let mut idempotent = status.clone();
    idempotent["claims"] = serde_json::json!({ "data": {}, "logs": {} });
    assert!(
        crate::io::status_merge_patch_is_noop(Some(&current), &idempotent),
        "nulling absent top-level keys must not force a write: {idempotent}"
    );
}

/// The mirror is CONTROLLER-owned top-level state, so a mirrored
/// `status.resolved` must never make a fanned-out `Restore` look pre-fan-out.
/// `is_legacy_populator_status` keys on `claims` being empty FIRST, and
/// `claim_merge_body` still never names a mover-owned key.
#[test]
fn a_mirrored_pin_is_not_mistaken_for_a_legacy_status() {
    let status: kopiur_api::RestoreStatus = serde_json::from_value(serde_json::json!({
        "phase": "Completed",
        // Exactly what the single-claim mirror writes…
        "resolved": { "resolution": "NoSnapshot", "pinnedAt": "2026-01-01T00:00:00Z" },
        "target": { "pvcRef": { "name": "data" } },
        // …beside the claim it was copied from.
        "claims": { "data": { "phase": "Populated", "reason": "NoSnapshotContinue" } }
    }))
    .expect("valid RestoreStatus");
    assert!(
        !is_legacy_populator_status(&status),
        "a mirrored pin on a Restore that HAS claims is not a legacy status"
    );

    // Wave 2, finding 6: once the LAST claimant is gone, the zero-claim park
    // nulls the mirror together with the record, so the status that reaches the
    // NEXT claimant (empty `claims`, no `resolved`) is not read as pre-fan-out —
    // which would have "adopted" the departed claim's pin for a brand-new PVC.
    let fanned_out: Restore = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": "r", "namespace": "ns", "generation": 1 },
        "spec": {
            "source": { "fromPolicy": { "name": "cfg" } },
            "target": { "populator": {} }
        },
        "status": serde_json::to_value(&status).unwrap()
    }))
    .expect("valid Restore");
    let park = awaiting_claim_status(
        &fanned_out,
        crate::consts::AWAITING_PVC_DATA_SOURCE_REF_REASON,
        "m",
        &["data".to_string()],
    );
    let after = crate::io::apply_merge_patch(&serde_json::to_value(&status).unwrap(), &park);
    let after: kopiur_api::RestoreStatus = serde_json::from_value(after).expect("merged status");
    assert!(after.claims.is_empty(), "{after:?}");
    assert!(after.resolved.is_none(), "{after:?}");
    assert!(
        !is_legacy_populator_status(&after),
        "a fanned-out Restore whose last claimant left must not adopt as legacy: {after:?}"
    );

    // And the merge body for that claim still names no mover-owned key.
    let record = kopiur_api::RestoreClaimStatus {
        uid: Some("u1".into()),
        phase: Some(kopiur_api::RestoreClaimPhase::Populated),
        resolved: Some(resolved_with(Some(ResolutionOutcome::NoSnapshot), None)),
        ..Default::default()
    };
    let body = claim_merge_body(None, &record);
    for mover_key in ["observedAt", "logTail", "failure"] {
        assert!(body.get(mover_key).is_none(), "{mover_key} in {body}");
    }
}

/// #443 review item 9 — the steady heartbeat skips the cluster-wide
/// `PersistentVolume` LIST, and a prime that will NEVER be reaped must not
/// defeat that. A hijacked populate's prime is kept ON PURPOSE and forever, so
/// treating it as "still busy" buys one cluster-wide LIST every 600 s for a
/// claim whose artifacts nothing will ever collect.
#[test]
fn a_deliberately_kept_prime_does_not_keep_the_pass_busy() {
    use kopiur_api::RestoreClaimPhase as P;
    let live = vec![("data".to_string(), "u1".to_string())];
    let settled = vec![ClaimDrive::Settled];
    let primes: std::collections::BTreeSet<String> = ["prime-u1".to_string()].into();
    let none: std::collections::BTreeSet<String> = Default::default();

    let with = |record: kopiur_api::RestoreClaimStatus| {
        let mut m = std::collections::BTreeMap::new();
        m.insert("data".to_string(), record);
        m
    };

    // A hijacked populate's prime stands forever: quiet.
    let hijacked = with(claim_record(
        Some(P::Failed),
        Some(crate::consts::POPULATE_HIJACKED_REASON),
    ));
    assert!(pass_is_all_quiet(&[], &settled, &live, &hijacked, &primes));

    // A prime that IS reapable means there is real work left (the crashed
    // finalize the Settled sweep exists for), so the LIST is paid.
    let populated = with(claim_record(
        Some(P::Populated),
        Some(crate::consts::RESTORE_POPULATED_REASON),
    ));
    assert!(!pass_is_all_quiet(
        &[],
        &settled,
        &live,
        &populated,
        &primes
    ));
    // No prime at all: quiet.
    assert!(pass_is_all_quiet(&[], &settled, &live, &populated, &none));

    // Anything unsettled, or any record to drop, is never quiet.
    assert!(!pass_is_all_quiet(
        &[],
        &[ClaimDrive::Drive],
        &live,
        &populated,
        &none
    ));
    assert!(!pass_is_all_quiet(
        &["old".to_string()],
        &settled,
        &live,
        &populated,
        &none
    ));
}
