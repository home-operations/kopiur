//! Terminal failure reporting for the verify flow (MOV-3): the condition
//! carries the op-labelled `MoverError` text, and the error is returned so the
//! Job fails. Driven through `report_verify_terminal`'s injected patch seam —
//! no kube client is ever built.

use std::sync::Mutex;

use super::*;

fn policy_target() -> workspec::TargetRef {
    workspec::TargetRef {
        api_version: kopiur_api::consts::API_VERSION.to_string(),
        kind: "SnapshotPolicy".to_string(),
        name: "nightly".to_string(),
        namespace: "test-ns".to_string(),
        claim_key: None,
    }
}

fn verify_failure() -> MoverError {
    MoverError::Kopia {
        op: KopiaOp::SnapshotVerify,
        source: KopiaError::NonZeroExit {
            args: "snapshot verify".into(),
            code: Some(1),
            class: kopiur_kopia::KopiaErrorClass::AuthFailure,
            stderr_tail: "invalid repository password".into(),
        },
    }
}

#[tokio::test]
async fn verify_terminal_patches_mover_display_and_returns_err() {
    let patched: Mutex<Vec<(String, serde_json::Value)>> = Mutex::new(Vec::new());
    let patch = async |t: &workspec::TargetRef, body: &serde_json::Value| {
        patched.lock().unwrap().push((t.name.clone(), body.clone()));
    };
    let err = verify_failure();
    let message = err.to_string();
    let result = report_verify_terminal(&patch, &policy_target(), None, err, &message).await;

    match result {
        Err(MoverError::Kopia { op, .. }) => assert_eq!(op, KopiaOp::SnapshotVerify),
        other => panic!("the typed error must be returned, got {other:?}"),
    }
    let patched = patched.into_inner().unwrap();
    assert_eq!(patched.len(), 1, "exactly one status PATCH");
    assert_eq!(patched[0].0, "nightly");
    let body = patched[0].1.to_string();
    assert!(
        body.contains("snapshot verify failed (class AuthFailure)"),
        "the condition must carry the op-labelled MoverError text: {body}"
    );
}

/// A fan-out cell (stamp key set) must not write the shared conditions array,
/// but still returns the error so its Job fails.
#[tokio::test]
async fn verify_terminal_fan_out_cell_patches_nothing_but_still_fails() {
    let patched: Mutex<usize> = Mutex::new(0);
    let patch = async |_: &workspec::TargetRef, _: &serde_json::Value| {
        *patched.lock().unwrap() += 1;
    };
    let err = verify_failure();
    let message = err.to_string();
    let result = report_verify_terminal(
        &patch,
        &policy_target(),
        Some("repo-a/member-0"),
        err,
        &message,
    )
    .await;
    assert!(result.is_err());
    assert_eq!(
        *patched.lock().unwrap(),
        0,
        "a fan-out cell writes no status"
    );
}
