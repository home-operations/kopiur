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
    serde_json::from_value(serde_json::json!({
        "id": id,
        "source": { "userName": "pg", "host": "db", "path": "/stream/postgres.sql" },
        "startTime": "2024-01-01T00:00:00Z",
        "endTime": "2024-01-01T00:01:00Z",
        "rootEntry": { "name": "postgres.sql", "obj": obj, "type": "d" },
    }))
    .expect("a valid SnapshotListEntry")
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
