//! The stream restore's root-object resolution (#451): listing scope and
//! the root entry's object id.

use super::*;

// --- #451: the stream restore's root-object resolution -------------------

fn stream_anchor(path: &str, start: Option<&str>) -> SnapshotAnchor {
    SnapshotAnchor {
        source_path: path.to_string(),
        start_time: start.map(str::to_string),
        username: Some("pg".to_string()),
        hostname: Some("db".to_string()),
    }
}

/// The listing MUST be scoped to the snapshot's own identity rather than
/// `snapshot_list_all()`: on a shared repository holding thousands of
/// manifests, resolving one root object used to decode every one of them, so
/// the cost of a stream restore depended on OTHER policies' history.
#[test]
fn a_complete_anchor_scopes_the_stream_listing() {
    let filter = anchor_source_filter(&stream_anchor("/stream/postgres.sql", None))
        .expect("a complete anchor yields a filter");
    assert_eq!(filter.user_name, "pg");
    assert_eq!(filter.host, "db");
    assert_eq!(filter.path, "/stream/postgres.sql");
}

/// And it fails OPEN to the unscoped listing for an incomplete anchor. A
/// `SnapshotSource` built from a partial anchor would filter on an EMPTY
/// username/hostname and match NOTHING, turning a cost optimization into a
/// restore that cannot find a snapshot that is right there.
#[test]
fn an_incomplete_anchor_falls_back_to_the_unscoped_listing() {
    // No path at all (a pre-feature work spec).
    assert!(anchor_source_filter(&stream_anchor("", None)).is_none());
    // Path but no recorded identity (an anchor captured before identity was).
    let mut partial = stream_anchor("/stream/postgres.sql", None);
    partial.username = None;
    assert!(anchor_source_filter(&partial).is_none());
    partial = stream_anchor("/stream/postgres.sql", None);
    partial.hostname = None;
    assert!(anchor_source_filter(&partial).is_none());
}

fn listed_entry(id: &str, obj: &str) -> kopiur_kopia::SnapshotListEntry {
    kopiur_kopia::testutil::entry(id)
        .source("pg", "db", "/stream/postgres.sql")
        .start("2024-01-01T00:00:00Z")
        .end("2024-01-01T00:01:00Z")
        .root("postgres.sql", obj)
        .build()
}

/// The sub-path form (`<root>/<name>`) needs the ROOT ENTRY object id; a
/// manifest id fails with "parent is not a directory". Pin the extraction,
/// including the two misses that make the self-heal necessary.
#[test]
fn the_root_object_is_read_off_the_matching_entry_only() {
    let listed = vec![listed_entry("kaaa", "k111"), listed_entry("kbbb", "k222")];
    assert_eq!(root_object_of(&listed, "kbbb").as_deref(), Some("k222"));
    // A STALE id — what kopia leaves behind after rewriting a manifest on pin
    // — finds nothing, which is what drives the anchor self-heal.
    assert_eq!(root_object_of(&listed, "kold"), None);
    // An entry with no root entry cannot be addressed either.
    let mut rootless = listed_entry("kccc", "k333");
    rootless.root_entry = None;
    assert_eq!(root_object_of(&[rootless], "kccc"), None);
}

// --- MOV-1: the stream heal goes through the same start-time gate ---------

#[cfg(unix)]
#[tokio::test]
async fn stream_root_object_without_start_time_refuses_the_path_only_match() {
    use super::restore_selection::{heal_restore_op, heal_shim, touched_other};
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    let s = heal_shim(&log);
    let op = heal_restore_op("/data", None, &[]);
    let err = stream_root_object(&s.session(), &op, "stale-id", "postgres.sql")
        .await
        .expect_err("no start_time: the not-found error must surface");
    assert!(
        matches!(err, MoverError::StreamExecFailed { .. }),
        "{err:?}"
    );
    let msg = err.to_string();
    assert!(
        msg.contains("snapshot `stale-id` no longer exists"),
        "{msg}"
    );
    assert!(msg.contains("nothing was sent to the command"), "{msg}");
    super::restore_selection::assert_why(&msg, HealRefusal::NoStartTime);
    assert!(!touched_other(&log));
}

#[cfg(unix)]
#[tokio::test]
async fn stream_root_object_with_matching_start_time_heals() {
    use super::restore_selection::{HEAL_START, heal_restore_op, heal_shim};
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    let s = heal_shim(&log);
    let op = heal_restore_op("/data", Some(HEAL_START), &[]);
    let (id, root) = stream_root_object(&s.session(), &op, "stale-id", "postgres.sql")
        .await
        .expect("a start-time anchor heals to the pinned rewrite");
    assert_eq!((id.as_str(), root.as_str()), ("other", "kroot"));
}

#[cfg(unix)]
#[tokio::test]
async fn stream_root_object_with_no_matching_snapshot_reports_it_gone() {
    use super::restore_selection::{heal_restore_op, heal_shim};
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    let s = heal_shim(&log);
    let op = heal_restore_op("/data", Some("2020-01-01T00:00:00Z"), &[]);
    let err = stream_root_object(&s.session(), &op, "stale-id", "postgres.sql")
        .await
        .expect_err("no snapshot started at the anchor's time");
    super::restore_selection::assert_why(&err.to_string(), HealRefusal::NoMatch);
}

// --- MOV-2: both restore arms share selector resolution and strict asOf ---

fn selector(as_of: Option<&str>, offset: i64) -> RestoreSelector {
    serde_json::from_value(serde_json::json!({
        "username": "pg",
        "hostname": "db",
        "sourcePath": "/stream/postgres.sql",
        "asOf": as_of,
        "offset": offset,
        "onMissing": "Fail",
    }))
    .unwrap()
}

#[test]
fn parse_as_of_rejects_invalid_timestamp() {
    let err = parse_as_of(&selector(Some("yesterday"), 0)).unwrap_err();
    match &err {
        MoverError::Restore(RestoreError::RestoreAsOfInvalid { as_of, .. }) => {
            assert_eq!(as_of, "yesterday")
        }
        other => panic!("expected RestoreAsOfInvalid, got {other:?}"),
    }
    assert!(!err.retry_recommended(), "a bad asOf never fixes itself");
    assert_eq!(parse_as_of(&selector(None, 0)).unwrap(), None);
    assert_eq!(
        parse_as_of(&selector(Some("2024-01-02T00:00:00+02:00"), 0))
            .unwrap()
            .map(|t| t.to_rfc3339()),
        Some("2024-01-01T22:00:00+00:00".to_string())
    );
}

#[test]
fn pick_selected_applies_cutoff_then_offset() {
    let at = |id: &str, end: &str| {
        kopiur_kopia::testutil::entry(id)
            .source("pg", "db", "/stream/postgres.sql")
            .start(end)
            .end(end)
            .build()
    };
    // Deliberately NOT newest-first: pick_selected sorts before cutting.
    let list = || {
        vec![
            at("k1", "2024-01-01T00:00:00Z"),
            at("k4", "2024-01-04T00:00:00Z"),
            at("k2", "2024-01-02T00:00:00Z"),
            at("k3", "2024-01-03T00:00:00Z"),
        ]
    };
    let cutoff = chrono::DateTime::parse_from_rfc3339("2024-01-03T12:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let id = |e: Option<kopiur_kopia::SnapshotListEntry>| e.map(|e| e.id);
    assert_eq!(id(pick_selected(list(), None, 0)), Some("k4".into()));
    // The cutoff drops k4 FIRST, then the offset counts back from k3.
    assert_eq!(
        id(pick_selected(list(), Some(cutoff), 0)),
        Some("k3".into())
    );
    assert_eq!(
        id(pick_selected(list(), Some(cutoff), 1)),
        Some("k2".into())
    );
    assert_eq!(id(pick_selected(list(), Some(cutoff), 3)), None);
}

/// The stream arm used to parse `asOf` leniently and silently restore the
/// LATEST dump on a bad value. It must now fail terminally before kopia is
/// ever asked for a listing.
#[cfg(unix)]
#[tokio::test]
async fn stream_restore_with_invalid_as_of_fails_before_listing() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    let s = shim(&format!(
        "#!/bin/sh\necho \"$*\" >> \"{}\"\necho '[]'\nexit 0\n",
        log.display()
    ));
    let op = RestoreOp {
        source: RestoreSelection::Resolve(selector(Some("not-a-time"), 0)),
        ..super::restore_selection::heal_restore_op("/data", None, &[])
    };
    let consumer: kopiur_mover::workspec::StreamExecSpec =
        serde_json::from_value(serde_json::json!({
            "namespace": "db",
            "podSelector": "app=pg",
            "command": ["psql"],
            "fileName": "postgres.sql",
            "timeoutSeconds": 60,
        }))
        .unwrap();
    let err = restore_stream(&s.session(), &op, &consumer)
        .await
        .expect_err("an invalid asOf is terminal");
    assert!(
        matches!(
            err,
            MoverError::Restore(RestoreError::RestoreAsOfInvalid { .. })
        ),
        "{err:?}"
    );
    assert!(!log.exists(), "no kopia call may run before the asOf check");
}
