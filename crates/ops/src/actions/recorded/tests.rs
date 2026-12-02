use super::*;

#[test]
fn restore_recorded_tails_per_claim_when_claims_nonempty() {
    let status: RestoreStatus = serde_json::from_value(serde_json::json!({
        "phase": "Failed",
        "logTail": "top-level is a direct restore's, ignored here",
        "claims": {
            "data": { "phase": "Populated", "logTail": "data tail" },
            "logs": {
                "phase": "Failed",
                "failure": { "kopiaErrorClass": "PermissionDenied",
                             "message": "cannot write /data",
                             "retryRecommended": false },
                "logTail": "logs tail"
            }
        }
    }))
    .unwrap();
    let tails = restore_recorded_tails(Some(&status));
    assert_eq!(tails.len(), 2);
    assert_eq!(tails[0].scope.as_deref(), Some("data"));
    assert_eq!(tails[0].log_tail.as_deref(), Some("data tail"));
    assert_eq!(tails[0].failure, None);
    assert_eq!(tails[1].scope.as_deref(), Some("logs"));
    assert_eq!(
        tails[1].failure.as_ref().map(|f| f.message.as_str()),
        Some("cannot write /data")
    );

    // No claims: the top-level pair, unscoped.
    let direct: RestoreStatus =
        serde_json::from_value(serde_json::json!({ "phase": "Failed", "logTail": "direct" }))
            .unwrap();
    let tails = restore_recorded_tails(Some(&direct));
    assert_eq!(tails.len(), 1);
    assert_eq!(tails[0].scope, None);
    assert_eq!(tails[0].log_tail.as_deref(), Some("direct"));

    // No status: one empty top-level entry, never an empty list.
    assert_eq!(
        restore_recorded_tails(None),
        vec![RecordedTail {
            scope: None,
            log_tail: None,
            failure: None
        }]
    );
}

#[test]
fn snapshot_recorded_tails_is_the_single_top_level_pair() {
    let status: SnapshotStatus =
        serde_json::from_value(serde_json::json!({ "phase": "Failed", "logTail": "t" })).unwrap();
    let tails = snapshot_recorded_tails(Some(&status));
    assert_eq!(tails.len(), 1);
    assert_eq!(tails[0].scope, None);
    assert_eq!(tails[0].log_tail.as_deref(), Some("t"));
    assert_eq!(snapshot_recorded_tails(None).len(), 1);
}
