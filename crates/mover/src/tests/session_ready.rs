//! The `kopiur-mover ready` probe mode: the pure marker decision.

use super::*;

// --- `kopiur-mover ready` probe mode: the pure marker decision ---

#[test]
fn session_ready_is_true_iff_the_marker_exists() {
    let dir = std::env::temp_dir().join(format!("kopiur-ready-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let marker = dir.join(".kopiur-session-ready");

    // No marker yet → the probe must fail (pod stays NotReady).
    assert!(!session_ready(&marker));

    // Marker written (what run_browse_session_flow does after a successful
    // read-only connect) → the probe passes.
    std::fs::write(&marker, b"ready").unwrap();
    assert!(session_ready(&marker));

    std::fs::remove_dir_all(&dir).ok();
}
