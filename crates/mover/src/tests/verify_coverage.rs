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
