use super::*;

mod bootstrap_declined;
mod cache_volume;
mod delete_batch_reporting;
mod identity_retention;
mod override_source;
mod restore_selection;
mod session_ready;
mod stream_restore;
mod terminal_reports;
mod verify_coverage;

// --- #374: the repository throttle every own-connect flow now applies ---

#[cfg(unix)]
mod throttle_tests;

// --- delete_one / delete_batch against a fake kopia binary ---
#[cfg(unix)]
mod delete_shim_tests;

// --- a fake kopia binary, shared by the shim-driven test modules below ---
//
// The shared `kopiur_kopia::testutil` shim: a tiny shell script stands in for
// kopia so a code path is exercised through the real `KopiaClient` subprocess
// path with no real kopia binary. `Shim::client()` points a client at it.
#[cfg(unix)]
use kopiur_kopia::testutil::{Shim, shim};

fn anchor_without_start_time(source_path: &str) -> SnapshotAnchor {
    SnapshotAnchor {
        source_path: source_path.into(),
        start_time: None,
        username: None,
        hostname: None,
    }
}

fn anchor_with_start_time(source_path: &str, start_time: &str) -> SnapshotAnchor {
    SnapshotAnchor {
        source_path: source_path.into(),
        start_time: Some(start_time.into()),
        username: None,
        hostname: None,
    }
}
