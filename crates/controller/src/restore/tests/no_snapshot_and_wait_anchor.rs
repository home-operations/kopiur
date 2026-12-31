use super::*;

/// Parking inside the wait window reports the REAL blocker. An unclaimed populator reaches
/// the wait branch (resolution runs while `AwaitingClaim`), and telling that user to read
/// `status.waitStartedAt` — deliberately absent until a claim appears — points them at the
/// wrong thing. It also never resolves on its own, so it takes the 30s awaiting-claim
/// cadence rather than a permanent 15s poll.
/// Review wave 2, finding 3c: when a `fromPolicy` restore with no `sourcePath`
/// comes up empty, the message must name the DERIVED path and the override that
/// fixes it — restoring a selector-policy member into a differently-named PVC
/// derives a path the repository has never seen, and a bare "no snapshot" (or a
/// silently empty volume under `Continue`) says nothing about why.
#[test]
fn a_no_snapshot_outcome_names_the_derived_path_and_the_source_path_override() {
    use kopiur_api::common::ObjectRef;
    use kopiur_api::restore::{FromPolicy, IdentitySource};

    let derived = RestoreSource::FromPolicy(FromPolicy {
        name: "cfg".into(),
        namespace: None,
        as_of: None,
        offset: 0,
        source_path: None,
    });
    let hint = derived_source_path_hint(&derived, Some("/pvc/scratch")).expect("a hint");
    assert!(hint.contains("`/pvc/scratch`"), "{hint}");
    assert!(hint.contains("derived from the policy"), "{hint}");
    assert!(hint.contains("spec.source.fromPolicy.sourcePath"), "{hint}");
    assert!(hint.contains("/pvc/<member>"), "{hint}");
    assert!(hint.contains("--source-path"), "{hint}");
    // No recorded path (resolution never got that far): still a hint, without
    // inventing a path.
    let bare = derived_source_path_hint(&derived, None).expect("a hint");
    assert!(!bare.contains("source path `"), "{bare}");
    assert!(bare.contains("source path was derived"), "{bare}");
    assert!(bare.contains("spec.source.fromPolicy.sourcePath"), "{bare}");
    assert_eq!(
        derived_source_path_hint(&derived, Some("")),
        Some(bare.clone())
    );

    // An explicit override was the user's own choice: no derivation to explain.
    let overridden = RestoreSource::FromPolicy(FromPolicy {
        source_path: Some("/pvc/other".into()),
        name: "cfg".into(),
        namespace: None,
        as_of: None,
        offset: 0,
    });
    assert_eq!(
        derived_source_path_hint(&overridden, Some("/pvc/other")),
        None
    );
    // Nor for the sources that name their snapshot or path outright.
    let by_ref = RestoreSource::SnapshotRef(ObjectRef {
        name: "s".into(),
        namespace: None,
    });
    assert_eq!(derived_source_path_hint(&by_ref, Some("/pvc/x")), None);
    let by_identity = RestoreSource::Identity(IdentitySource {
        username: "u".into(),
        hostname: "h".into(),
        source_path: Some("/data".into()),
        snapshot_id: None,
        as_of: None,
        offset: None,
    });
    assert_eq!(derived_source_path_hint(&by_identity, Some("/data")), None);

    // The appender leaves a non-derived message byte-identical.
    assert_eq!(
        with_derived_source_path_hint("m".into(), &by_ref, None),
        "m"
    );
    assert!(with_derived_source_path_hint("m".into(), &derived, None).starts_with("m Note: "));

    // The mover's in-Job `Fail` outcome reaches the controller only as a failure
    // block; the prefix the controller keys on must be the mover's actual text.
    let mover_text = kopiur_mover::error::MoverError::from(
        kopiur_mover::error::RestoreError::RestoreNoSnapshot {
            identity: "u@h:/pvc/scratch".into(),
        },
    )
    .to_string();
    assert!(
        mover_text.starts_with(RESTORE_NO_SNAPSHOT_MESSAGE_PREFIX),
        "mover text drifted from the controller's prefix: {mover_text}"
    );
    let block = |message: &str| kopiur_api::common::FailureBlock {
        kopia_error_class: "Unknown".into(),
        message: message.into(),
        retry_recommended: false,
        stderr_tail: None,
        exit_code: None,
        op: None,
    };
    assert!(mover_reported_no_snapshot(Some(&block(&mover_text))));
    assert!(!mover_reported_no_snapshot(Some(&block(
        "kopia: permission denied"
    ))));
    assert!(!mover_reported_no_snapshot(None));
}

/// Review wave 2, finding 9: a direct-target ambiguity is one-shot terminal, so
/// its message must name the recovery that exists (a NEW Restore) and never
/// promise the spec edit the reconcile guard will not re-read.
#[test]
fn a_direct_source_path_ambiguity_says_to_create_a_new_restore() {
    let ambiguity = "SnapshotPolicy `cfg`'s selector sources do not yield a per-PVC path.";
    let from_policy: RestoreSource =
        serde_json::from_value(serde_json::json!({ "fromPolicy": { "name": "cfg" } })).unwrap();
    let msg = direct_source_path_ambiguous_message(&from_policy, ambiguity);
    assert!(msg.starts_with(ambiguity), "{msg}");
    assert!(msg.contains("create a new Restore"), "{msg}");
    assert!(msg.contains("source.fromPolicy.sourcePath"), "{msg}");
    assert!(msg.contains("spec edits are not re-read"), "{msg}");
}

/// A populator claim that is deleted and re-created must measure its
/// `waitTimeout` from the NEW claim, not from an anchor spent on the previous
/// one — otherwise the window is already gone, and a `fromPolicy` source (which
/// defaults to `Continue`) skips the wait and provisions an EMPTY volume the
/// instant the snapshot happens not to be there yet.
///
/// Before #443 that took an explicit JSON `null` on the Restore's top-level
/// `waitStartedAt` (a merge patch deletes only the keys it names). The fan-out
/// makes it structural instead: a re-created claimant has a NEW uid, so
/// `claim_drive` re-arms it and the driver writes a fresh record — the spent
/// anchor goes with the record it belonged to, and `claim_merge_body` emits the
/// null for it.
#[test]
fn a_re_armed_claim_drops_the_previous_claims_spent_wait_anchor() {
    use kopiur_api::{RestoreClaimPhase as P, RestoreClaimStatus};

    let spent = RestoreClaimStatus {
        uid: Some("old-uid".into()),
        phase: Some(P::Populated),
        wait_started_at: Some("2026-01-01T00:00:00Z".into()),
        ..Default::default()
    };
    // A new claimant uid re-arms rather than settling, even though the record is
    // terminal — that is what makes re-creating the PVC the documented retry.
    assert_eq!(
        claim_drive(Some(&spent), "new-uid", false),
        ClaimDrive::ReArm {
            stale_uid: "old-uid".into()
        }
    );
    // The fresh record carries no anchor, and the merge body NULLS the old one:
    // an elided `None` would leave a window that closed months ago in place.
    let fresh = RestoreClaimStatus {
        uid: Some("new-uid".into()),
        phase: Some(P::Pending),
        reason: Some(ClaimReason::ClaimRecreated.as_str().into()),
        ..Default::default()
    };
    let body = claim_merge_body(Some(&spent), &fresh);
    assert_eq!(
        body.get("waitStartedAt"),
        Some(&serde_json::Value::Null),
        "the clear must be an EXPLICIT null, not an omitted key: {body}"
    );
    assert_eq!(
        body.get("uid").and_then(|u| u.as_str()),
        Some("new-uid"),
        "{body}"
    );

    // Review wave 2, finding 2: the re-arm is a RESET of the dead claimant's
    // whole record, and the controller owns the reset even though the mover
    // owns these values in steady state. Stripping (not nulling) them left the
    // previous claim's pin standing, so `claim_pinned_decision` short-circuited
    // and a re-created PVC under `Continue` was provisioned EMPTY again although
    // a snapshot now matched — or restored a stale mover pin, or showed a stale
    // failure block beside a fresh `Pending`.
    let spent_with_mover_state: RestoreClaimStatus = serde_json::from_value(serde_json::json!({
        "uid": "old-uid",
        "phase": "Populated",
        "reason": "NoSnapshotContinue",
        "waitStartedAt": "2026-01-01T00:00:00Z",
        "resolved": { "resolution": "NoSnapshot", "pinnedAt": "2026-01-01T00:00:00Z" },
        "observedAt": "2026-01-01T00:05:00Z",
        "logTail": "kopia: nothing to restore",
        "failure": { "kopiaErrorClass": "Unknown", "message": "x", "retryRecommended": false }
    }))
    .expect("valid claim record");
    let body = claim_merge_body(Some(&spent_with_mover_state), &fresh);
    for reset in ["resolved", "failure", "logTail", "observedAt"] {
        assert_eq!(
            body.get(reset),
            Some(&serde_json::Value::Null),
            "a re-arm must EXPLICITLY null `{reset}`: {body}"
        );
    }
    // The nulls are scoped to the re-arm: the SAME claimant's heartbeat still
    // never names a mover-owned key (the mover writes them; a controller pass
    // must not blank them), and keeps a pin it did not itself drop.
    let same_uid_next = RestoreClaimStatus {
        uid: Some("old-uid".into()),
        phase: Some(P::Populating),
        reason: Some(ClaimReason::PopulatingPrimePvc.as_str().into()),
        ..Default::default()
    };
    let body = claim_merge_body(Some(&spent_with_mover_state), &same_uid_next);
    for untouched in ["resolved", "failure", "logTail", "observedAt"] {
        assert!(
            body.get(untouched).is_none(),
            "same claimant: `{untouched}` must be left to its owner, got {body}"
        );
    }

    // A claim window with no record and no legacy top-level anchor opens at `now`,
    // so a claimant that appears an hour after its sibling gets its OWN full window.
    assert_eq!(
        claim_wait_window(None, 1_700_000_000),
        WaitWindow::Open(1_700_000_000)
    );
}
