//! The quick verify tier's coverage verdict (#456).

use super::*;

// --- #456: the quick tier's coverage verdict -----------------------------

#[test]
fn a_quick_verify_that_covered_no_snapshot_is_a_terminal_failure_not_a_pass() {
    // #456's actual defect. `kopia snapshot verify --sources <spec>` exits 0
    // when its filter matches ZERO manifests, so the quick arm's old `_ =>`
    // catch-all stamped `status.lastVerified` for a source path the
    // repository holds no snapshot for. The arm now returns this error; the
    // guarantees it must keep are that it is TERMINAL (a retry cannot make
    // a missing snapshot appear) and that it NAMES the path, since "which
    // path?" is the whole diagnosis.
    let err = MoverError::from(VerifyError::VerifyNoSnapshot {
        source_path: "/pvc/data-b".into(),
    });
    assert!(
        err.to_string().contains("/pvc/data-b"),
        "the message must name the derived path: {err}"
    );
    assert!(
        !err.retry_recommended(),
        "a missing snapshot cannot be retried into existence, so a blind re-run \
             must not be recommended"
    );
}

/// A quick verify whose `snapshot verify` PASSED but whose coverage listing
/// failed must say the LISTING failed — labelling it `snapshot verify` would
/// send the reader after an integrity problem that does not exist.
#[cfg(unix)]
#[tokio::test]
async fn a_failed_quick_verify_listing_is_labelled_as_the_listing() {
    use crate::flow::verify::run_quick_tier;
    let s = shim(
        r#"#!/bin/sh
case "$*" in
  "snapshot verify"*) exit 0 ;;
  "snapshot list"*) echo "listing exploded" 1>&2; exit 1 ;;
  *) echo "unexpected argv: $*" 1>&2; exit 9 ;;
esac
"#,
    );
    let spec: MoverWorkSpec = serde_json::from_value(serde_json::json!({
        "version": 1,
        "operation": { "verify": { "tier": { "quick": {} } } },
        "identity": { "username": "mydb", "hostname": "prod", "sourcePath": "/pvc/mydb" },
        "repository": { "filesystem": { "path": "/repo" } },
        "targetRef": {
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "SnapshotPolicy",
            "name": "nightly",
            "namespace": "prod",
        },
    }))
    .expect("verify work spec decodes");
    let Err(failure) = run_quick_tier(&s.session(), &spec, &workspec::QuickVerify::default()).await
    else {
        panic!("a failed listing must not pass the quick tier");
    };
    let condition = failure.condition_message();
    assert!(
        condition.starts_with("quick verify snapshot list failed"),
        "the condition must name the listing: {condition}"
    );
    assert!(
        !condition.starts_with("snapshot verify"),
        "a passing verify must not be blamed: {condition}"
    );
}
