//! The collision guard's identity path rule (X-5 arbiter verdict): a
//! path-derivation error resolves a PATHLESS identity — it does not skip the
//! check — and no `/data` fallback is applied.

use super::*;

#[test]
fn derivation_error_gives_a_pathless_identity_not_a_skip() {
    let err = api::ValidationError::InvalidFieldValue {
        field: "spec.source.sourceIndex".into(),
        reason: "out of range".into(),
    };
    assert_eq!(pathless_on_derivation_error(Err(err)), None);
    assert_eq!(
        pathless_on_derivation_error(Ok(Some("/pvc/data".into()))).as_deref(),
        Some("/pvc/data")
    );

    // A pathless resolution is still an identity (Some) — the guard checks it.
    let spec: SnapshotPolicySpec = serde_json::from_value(serde_json::json!({
        "repository": {"kind": "Repository", "name": "nas"},
        "sources": [],
    }))
    .unwrap();
    let id = resolve_policy_identity("pg", "db", &spec, None, None, None)
        .expect("a pathless identity, not a skipped check");
    assert_eq!(
        id.source_path, None,
        "no /data fallback at the collision guard"
    );
    assert_eq!(api::identity_string(&id), "pg@db");
}
