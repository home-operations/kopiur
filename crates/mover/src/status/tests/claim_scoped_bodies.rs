use super::*;

fn resolved() -> ResolvedRestore {
    ResolvedRestore {
        resolution: Some(kopiur_api::restore::ResolutionOutcome::Snapshot),
        kopia_snapshot_id: Some("abc123".into()),
        ..Default::default()
    }
}

#[test]
fn an_unscoped_body_is_byte_identical_to_the_classic_shape() {
    // Every non-populator run must keep writing the top level verbatim.
    let u = StatusUpdate::completed("abc123", ts());
    assert_eq!(u.as_patch_body(), u.as_patch_body_for(None));
    assert_eq!(u.as_patch_body()["status"]["phase"], "Completed");
    assert!(u.as_patch_body()["status"].get("claims").is_none());
    assert_eq!(
        pin_resolved_body(&resolved(), None),
        serde_json::json!({ "status": { "resolved": resolved() } })
    );
}

#[test]
fn a_claim_scoped_body_nests_under_its_key_and_drops_the_phase() {
    // N concurrent populate movers must touch only their own map key —
    // a merge patch merges map keys, so nothing clobbers a sibling — and
    // must not assert a phase, which the controller derives from the
    // observed handshake and aggregates into the Restore's own.
    let u = StatusUpdate::completed_resolved(
        "abc123",
        ResolvedIdentity {
            username: "app".into(),
            hostname: "billing".into(),
            source_path: Some("/pvc/data-0".into()),
        },
        ts(),
    )
    .with_restore_run(ts(), None);
    assert_eq!(u.phase.as_deref(), Some("Completed"), "fixture assumption");
    let body = u.as_patch_body_for(Some("data-0"));
    let claim = &body["status"]["claims"]["data-0"];
    assert!(
        claim.get("phase").is_none(),
        "the controller owns claim phase: {body}"
    );
    assert!(
        claim.get("timing").is_none(),
        "a claim record has no timing: {body}"
    );
    // `observedAt` must be present under the claim: the CRD's
    // `additionalProperties` PRUNES unknown keys, so a field the mover
    // always writes and `RestoreClaimStatus` did not declare would take
    // the whole patch down with it.
    assert!(claim["observedAt"].is_string(), "{body}");
    assert_eq!(claim["resolved"]["kopiaSnapshotID"], "abc123");
    // Nothing at the top level: a sibling's write must not be replaced.
    assert!(body["status"].get("phase").is_none(), "{body}");
    assert!(body["status"].get("resolved").is_none(), "{body}");
    assert!(body["status"]["claims"].get("data-1").is_none(), "{body}");

    // A terminal failure keeps its logTail/failure under the claim.
    let err = KopiaError::NonZeroExit {
        args: "restore".into(),
        code: Some(1),
        class: KopiaErrorClass::AuthFailure,
        stderr_tail: "invalid repository password".into(),
    };
    let body = StatusUpdate::failed(&err, ts()).as_patch_body_for(Some("data-0"));
    let claim = &body["status"]["claims"]["data-0"];
    assert!(claim.get("phase").is_none(), "{body}");
    assert!(claim.get("failure").is_some(), "{body}");
    assert!(claim.get("logTail").is_some(), "{body}");

    // …and the pin body nests the same way.
    assert_eq!(
        pin_resolved_body(&resolved(), Some("data-0")),
        serde_json::json!({
            "status": { "claims": { "data-0": { "resolved": resolved() } } }
        })
    );
}

#[test]
fn resolved_at_reads_the_right_layer() {
    let status = serde_json::json!({
        "resolved": { "kopiaSnapshotID": "legacy" },
        "claims": { "data-0": { "resolved": { "kopiaSnapshotID": "mine" } } },
    });
    assert_eq!(
        resolved_at(Some(&status), None).unwrap()["kopiaSnapshotID"],
        "legacy"
    );
    assert_eq!(
        resolved_at(Some(&status), Some("data-0")).unwrap()["kopiaSnapshotID"],
        "mine"
    );
    assert!(resolved_at(Some(&status), Some("data-9")).is_none());
    assert!(resolved_at(None, None).is_none());
    assert!(resolved_at(None, Some("data-0")).is_none());
}
