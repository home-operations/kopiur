//! #887: the default `Restore` name the CLI and the console derive is bounded,
//! so the controller can name the mover Job after it.

use super::*;
use chrono::TimeZone;
use kopiur_api::common::ObjectRef;

/// The snapshot name from the #887 report: a `SnapshotReplication` copy,
/// `<replication>-copy-<hash>-<hash>`, already 44 characters.
const REPORTER_SNAPSHOT: &str = "primary-to-r2-copy-708106a99fb1e68b-88a67726";

fn request(snapshot: &str) -> RestoreRequest {
    RestoreRequest {
        source: RestoreSource::SnapshotRef(ObjectRef {
            name: snapshot.into(),
            namespace: None,
        }),
        target: RestoreTarget::PvcRef(ObjectRef {
            name: "data".into(),
            namespace: None,
        }),
        repository: None,
        options: None,
        selection: None,
        policy: None,
        credential_projection: false,
        failure_policy: None,
        name: None,
    }
}

fn at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 21, 12, 0, 0).unwrap()
}

#[test]
fn the_reporters_snapshot_name_yields_a_job_sized_restore_name() {
    let restore = build_restore(&request(REPORTER_SNAPSHOT), "kopiur-system", at());
    let name = restore.metadata.name.expect("a default name");
    assert!(
        name.len() <= kopiur_api::consts::JOB_NAME_MAX,
        "{name} is {} chars (was 67 before #887)",
        name.len()
    );
    // Pinned: the docs (`cli/backup-restore.md`) quote this exact name.
    assert_eq!(
        name,
        "restore-primary-to-r2-copy-708106-3a22eeb8-20261221120000"
    );
    // Deterministic: the same request at the same instant names the same CR.
    let again = build_restore(&request(REPORTER_SNAPSHOT), "kopiur-system", at());
    assert_eq!(again.metadata.name.as_deref(), Some(name.as_str()));
}

#[test]
fn a_short_source_keeps_the_historic_name_byte_for_byte() {
    let restore = build_restore(&request("snap1"), "media", at());
    assert_eq!(
        restore.metadata.name.as_deref(),
        Some("restore-snap1-20261221120000")
    );
}

#[test]
fn an_explicit_name_is_never_rewritten() {
    let long = "n".repeat(70);
    let r = RestoreRequest {
        name: Some(long.clone()),
        ..request(REPORTER_SNAPSHOT)
    };
    assert_eq!(build_restore(&r, "media", at()).metadata.name, Some(long));
}
