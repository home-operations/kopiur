//! Action receipts: serialization, created references, suspend and delete notes.

use super::*;

// --- receipts -----------------------------------------------------------

#[test]
fn a_receipt_serializes_camel_case_and_omits_what_was_not_set() {
    let receipt = ActionReceipt {
        kind: "Snapshot".to_string(),
        created: vec![SnapshotRefView {
            namespace: "prod".to_string(),
            name: "nightly-1".to_string(),
        }],
        requested_at: None,
        note: None,
    };
    assert_eq!(
        serde_json::to_value(&receipt).expect("serializes"),
        serde_json::json!({
            "kind": "Snapshot",
            "created": [{ "namespace": "prod", "name": "nightly-1" }],
        })
    );
}

#[test]
fn a_requested_receipt_carries_requested_at_in_camel_case() {
    let receipt = requested(
        "Maintenance",
        "2026-09-08T12:00:00Z".to_string(),
        Some("held".to_string()),
    );
    assert_eq!(
        serde_json::to_value(&receipt).expect("serializes"),
        serde_json::json!({
            "kind": "Maintenance",
            "created": [],
            "requestedAt": "2026-09-08T12:00:00Z",
            "note": "held",
        })
    );
}

fn bare_snapshot() -> Snapshot {
    Snapshot::new(
        "nightly-1",
        kopiur_api::SnapshotSpec {
            policy_ref: None,
            repository: None,
            source: None,
            tags: None,
            failure_policy: None,
            deletion_policy: None,
            on_schedule_delete: None,
            pin: false,
            mover: None,
            description: None,
        },
    )
}

#[test]
fn a_created_reference_falls_back_to_the_namespace_the_action_ran_in() {
    let mut snapshot = bare_snapshot();
    assert_eq!(
        created_ref(&snapshot, "prod").expect("named").namespace,
        "prod"
    );
    snapshot.metadata.namespace = Some("backups".to_string());
    assert_eq!(
        created_ref(&snapshot, "prod").expect("named").namespace,
        "backups"
    );
}

#[test]
fn the_same_helper_serves_every_created_kind() {
    // One generic, so `Snapshot` and `Restore` cannot drift apart.
    let restore = kopiur_api::Restore::new(
        "restore-1",
        kopiur_api::RestoreSpec {
            repository: None,
            source: RestoreSource::SnapshotRef(ObjectRef {
                name: "nightly-1".to_string(),
                namespace: None,
            }),
            target: RestoreTarget::PvcRef(ObjectRef {
                name: "data".to_string(),
                namespace: None,
            }),
            options: None,
            selection: None,
            policy: None,
            credential_projection: None,
            mover: None,
            failure_policy: None,
        },
    );
    let view = created_ref(&restore, "prod").expect("named");
    assert_eq!(
        (view.namespace.as_str(), view.name.as_str()),
        ("prod", "restore-1")
    );
}

#[test]
fn a_created_object_with_no_name_is_an_internal_problem_not_an_empty_link() {
    // Unreachable against a real apiserver, which always echoes a name. The
    // point is that the one impossible state fails loudly instead of handing
    // the SPA `{"name": ""}`, a link that resolves to nothing.
    let mut snapshot = bare_snapshot();
    snapshot.metadata.name = None;

    let error = created_ref(&snapshot, "prod").expect_err("must not degrade");
    assert_eq!(error.status(), Status::INTERNAL_SERVER_ERROR);
    assert_eq!(error.0.r#type, "urn:kopiur:problem:internal");
    assert!(error.0.what.contains("Snapshot"), "{}", error.0.what);
    assert!(!error.0.fix.is_empty());
}

#[test]
fn the_suspend_note_distinguishes_a_change_from_an_idempotent_no_op() {
    let report = |previous: bool, desired: bool, namespace: Option<&str>| SuspendReport {
        meta: suspend::kind_meta(SuspendableKind::Policy),
        kind: "SnapshotPolicy",
        name: "nightly".to_string(),
        namespace: namespace.map(str::to_string),
        previous,
        desired,
        object: serde_json::Value::Null,
    };

    let changed = suspend_note(&report(false, true, Some("prod")));
    assert!(changed.contains("is now suspended"), "{changed}");
    assert!(changed.contains("in namespace prod"), "{changed}");

    let noop = suspend_note(&report(true, true, Some("prod")));
    assert!(noop.contains("was already suspended"), "{noop}");
    assert!(noop.contains("nothing was changed"), "{noop}");

    let resumed = suspend_note(&report(true, false, None));
    assert!(resumed.contains("is now resumed"), "{resumed}");
    assert!(
        !resumed.contains("namespace"),
        "a cluster-scoped object has no namespace to name: {resumed}"
    );
}

/// The delete receipt's `note` is the SPA's answer to "I deleted it, why is
/// it still there?". A `DELETE` answers `202` whether or not the breaker is
/// holding, so a receipt that lost this string would leave the UI saying
/// "deleted" about a snapshot that is very much not gone.
#[test]
fn the_delete_receipt_carries_the_mass_deletion_breaker_text_when_it_holds() {
    let held: Snapshot = kopiur_api::testutil::from_yaml(&format!(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata: {{ name: nightly-1, namespace: media }}
spec: {{}}
status:
  phase: Deleting
  conditions:
    - type: {DELETION_HELD_CONDITION}
      status: "True"
      reason: MassDeletionThresholdExceeded
      message: "37 snapshots would be deleted; the threshold is 10"
      lastTransitionTime: "2026-09-08T12:00:00Z"
"#
    ));
    let note = hold_note(&held).expect("a held deletion must explain itself");
    assert!(
        note.contains("mass-deletion breaker"),
        "the note must name the thing that is holding it: {note}"
    );
    assert!(
        note.contains("allow-mass-deletion"),
        "and the annotation that releases it: {note}"
    );

    // The receipt is what the SPA actually reads, so assert the shape it
    // lands in — a 202 whose `created` is empty and whose `note` explains.
    let receipt = ActionReceipt {
        kind: "Snapshot".to_string(),
        created: Vec::new(),
        requested_at: None,
        note: Some(note),
    };
    let body = serde_json::to_value(&receipt).expect("a receipt serializes");
    assert!(
        body["note"]
            .as_str()
            .is_some_and(|n| n.contains("allow-mass-deletion")),
        "{body}"
    );
}

/// …and the handler actually puts it on the receipt.
///
/// `deletion_hold_note` takes an `Api<Snapshot>` and re-reads the object, so
/// the wiring itself needs a cluster and the tests above can only cover the
/// pure decision — a refactor that dropped the `note:` line would leave them
/// green while the SPA lost the only string that explains why a deleted
/// snapshot is still there. This reads the handler's own source instead, the
/// same technique `api::me` uses to check its route coverage.
#[test]
fn the_delete_handler_puts_the_hold_note_on_the_receipt() {
    let source = include_str!("../handlers.rs");
    let at = source
        .find("async fn delete_snapshot(")
        .expect("the delete handler is still called delete_snapshot");
    let body = &source[at..];
    let end = body.find("\n}").map(|e| e + 1).unwrap_or(body.len());
    let body = &body[..end];
    assert!(
        body.contains("note: deletion_hold_note("),
        "the delete receipt must carry the mass-deletion-breaker note; \
             delete_snapshot's body no longer builds it:\n{body}"
    );
    assert!(
        body.contains("StatusCode::ACCEPTED"),
        "and it must stay a 202 — the CR delete is accepted, the kopia \
             snapshot is not yet gone"
    );
}

/// An ABSENT note means nothing at all — see `delete_snapshot`'s own docs.
/// It is not evidence the snapshot is unheld, so these two fixtures assert
/// only that nothing is *invented*.
#[test]
fn a_snapshot_with_no_hold_condition_gets_no_note() {
    let unheld: Snapshot = kopiur_api::testutil::from_yaml(&format!(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata: {{ name: nightly-1, namespace: media }}
spec: {{}}
status:
  phase: Deleting
  conditions:
    - type: {DELETION_HELD_CONDITION}
      status: "False"
      reason: BelowThreshold
      message: ""
      lastTransitionTime: "2026-09-08T12:00:00Z"
"#
    ));
    assert_eq!(hold_note(&unheld), None, "the breaker is not holding");

    let bare: Snapshot = kopiur_api::testutil::from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata: { name: nightly-1, namespace: media }
spec: {}
"#,
    );
    assert_eq!(
        hold_note(&bare),
        None,
        "a status the controller has not written yet says nothing either way"
    );
}
