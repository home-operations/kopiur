use super::*;

mod bootstrap_declined;
mod cache_volume;
mod delete_batch_reporting;
mod identity_retention;
mod restore_selection;
mod session_ready;
mod stream_restore;
mod verify_coverage;

// --- #374: the repository throttle every own-connect flow now applies ---

#[cfg(unix)]
mod throttle_tests;

// --- delete_one / delete_batch against a fake kopia binary ---
#[cfg(unix)]
mod delete_shim_tests;

// --- a fake kopia binary, shared by the shim-driven test modules below ---
//
// Mirrors `crates/kopia/tests/fake_shim.rs`: a tiny shell script stands in
// for kopia so a code path is exercised through the real `KopiaClient`
// subprocess path with no real kopia binary.
#[cfg(unix)]
struct Shim {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

#[cfg(unix)]
fn shim(script: &str) -> Shim {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kopia-shim.sh");
    kopiur_kopia::testutil::write_executable(&path, script);
    Shim { _dir: dir, path }
}

#[cfg(unix)]
fn client_for(shim: &Shim) -> KopiaClient {
    KopiaClient::builder().binary(shim.path.clone()).build()
}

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
