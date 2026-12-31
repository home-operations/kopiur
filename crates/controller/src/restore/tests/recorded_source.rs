use super::*;

// --- §3.6 CR-catalog search: select_recorded_source ---------------------------

/// Build a Snapshot CR row for the selector: name, identity triple, optional
/// kopia id / endTime / recorded uid. `recorded: None` models a pre-feature row.
fn catalog_row(
    name: &str,
    username: &str,
    hostname: &str,
    source_path: Option<&str>,
    kopia_id: &str,
    end_time: Option<&str>,
    recorded_uid: Option<Option<i64>>,
) -> Snapshot {
    let mut status = serde_json::json!({
        "snapshot": {
            "kopiaSnapshotID": kopia_id,
            "identity": { "username": username, "hostname": hostname },
        },
    });
    if let Some(p) = source_path {
        status["snapshot"]["identity"]["sourcePath"] = serde_json::json!(p);
    }
    if let Some(t) = end_time {
        status["timing"] = serde_json::json!({ "endTime": t });
    }
    if let Some(uid) = recorded_uid {
        let mut rec = serde_json::json!({ "schema": 1, "src": "explicit" });
        if let Some(u) = uid {
            rec["uid"] = serde_json::json!(u);
        }
        status["recorded"] = rec;
    }
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": name, "namespace": "app" },
        "spec": {},
        "status": status,
    }))
    .expect("catalog row fixture")
}

/// What a policy with this identity looks for on direct storage.
fn triple(username: &str, hostname: &str, source_path: Option<&str>) -> RecordedLookup {
    let identity = ResolvedIdentity {
        username: username.into(),
        hostname: hostname.into(),
        source_path: source_path.map(String::from),
    };
    let route = crate::test_fixtures::direct_repo().route().unwrap();
    RecordedLookup::for_policy(&route, &identity).unwrap()
}

fn cutoff(s: &str) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339(s)
        .unwrap()
        .with_timezone(&chrono::Utc)
}

#[test]
fn select_recorded_source_picks_the_newest_matching_row() {
    let rows = vec![
        catalog_row(
            "old",
            "pg",
            "app",
            Some("/data"),
            "k1",
            Some("2026-06-01T00:00:00Z"),
            Some(Some(3001)),
        ),
        catalog_row(
            "new",
            "pg",
            "app",
            Some("/data"),
            "k3",
            Some("2026-06-03T00:00:00Z"),
            Some(Some(3003)),
        ),
        catalog_row(
            "mid",
            "pg",
            "app",
            Some("/data"),
            "k2",
            Some("2026-06-02T00:00:00Z"),
            Some(Some(3002)),
        ),
    ];
    let row = select_recorded_source(&triple("pg", "app", Some("/data")), None, 0, None, &rows)
        .expect("a match");
    assert_eq!(row.name, "new");
    assert_eq!(row.meta.uid, Some(3003));
    // COHERENCE (the P1 rule): the selected row carries ITS OWN kopia id, so the
    // caller pins the restored data to the same snapshot the identity came from.
    assert_eq!(row.kopia_snapshot_id, "k3");
    assert_eq!(row.identity.username, "pg");
}

#[test]
fn select_recorded_source_matches_identity_exactly_and_source_path_any_when_absent() {
    let rows = vec![
        catalog_row(
            "other-user",
            "redis",
            "app",
            Some("/data"),
            "k1",
            Some("2026-06-03T00:00:00Z"),
            Some(Some(1)),
        ),
        catalog_row(
            "other-host",
            "pg",
            "media",
            Some("/data"),
            "k2",
            Some("2026-06-03T00:00:00Z"),
            Some(Some(2)),
        ),
        catalog_row(
            "other-path",
            "pg",
            "app",
            Some("/other"),
            "k3",
            Some("2026-06-02T00:00:00Z"),
            Some(Some(3)),
        ),
        catalog_row(
            "match",
            "pg",
            "app",
            Some("/data"),
            "k4",
            Some("2026-06-01T00:00:00Z"),
            Some(Some(4)),
        ),
    ];
    // An explicit sourcePath in the triple must match exactly.
    let row = select_recorded_source(&triple("pg", "app", Some("/data")), None, 0, None, &rows)
        .expect("a match");
    assert_eq!(row.name, "match");
    // An absent sourcePath matches any path for the identity (the mover's own
    // selector semantics) — newest of /other (June 2) vs /data (June 1) wins.
    let row =
        select_recorded_source(&triple("pg", "app", None), None, 0, None, &rows).expect("a match");
    assert_eq!(row.name, "other-path");
    // No identity match at all -> None (the MissingRecordedIdentity hold).
    assert!(select_recorded_source(&triple("nope", "app", None), None, 0, None, &rows).is_none());
}

#[test]
fn select_recorded_source_requires_status_recorded() {
    // The newest row matches the identity but predates the kopiur-meta feature
    // (no status.recorded): it must be SKIPPED, not returned meta-less.
    let rows = vec![
        catalog_row(
            "bare-newest",
            "pg",
            "app",
            Some("/data"),
            "k2",
            Some("2026-06-03T00:00:00Z"),
            None,
        ),
        catalog_row(
            "recorded-older",
            "pg",
            "app",
            Some("/data"),
            "k1",
            Some("2026-06-01T00:00:00Z"),
            Some(Some(3001)),
        ),
    ];
    let row = select_recorded_source(&triple("pg", "app", Some("/data")), None, 0, None, &rows)
        .expect("the recorded row");
    assert_eq!(row.name, "recorded-older");
    assert_eq!(row.meta.uid, Some(3001));
    assert_eq!(
        row.kopia_snapshot_id, "k1",
        "the id pinned as data must be the recorded row's own"
    );
    // Only bare rows -> None.
    let bare = vec![catalog_row(
        "bare",
        "pg",
        "app",
        Some("/data"),
        "k2",
        Some("2026-06-03T00:00:00Z"),
        None,
    )];
    assert!(
        select_recorded_source(&triple("pg", "app", Some("/data")), None, 0, None, &bare).is_none()
    );
}

#[test]
fn select_recorded_source_pins_by_snapshot_id() {
    let rows = vec![
        catalog_row(
            "new",
            "pg",
            "app",
            Some("/data"),
            "k3",
            Some("2026-06-03T00:00:00Z"),
            Some(Some(3003)),
        ),
        catalog_row(
            "old",
            "pg",
            "app",
            Some("/data"),
            "k1",
            Some("2026-06-01T00:00:00Z"),
            Some(Some(3001)),
        ),
    ];
    // The pin wins over "newest".
    let row = select_recorded_source(
        &triple("pg", "app", Some("/data")),
        None,
        0,
        Some("k1"),
        &rows,
    )
    .expect("the pinned row");
    assert_eq!(row.name, "old");
    assert_eq!(row.meta.uid, Some(3001));
    assert_eq!(row.kopia_snapshot_id, "k1", "pinned id round-trips");
    // A pin that matches no row -> None.
    assert!(
        select_recorded_source(
            &triple("pg", "app", Some("/data")),
            None,
            0,
            Some("kX"),
            &rows
        )
        .is_none()
    );
    // A pinned row must still match the identity triple (a foreign row with the
    // same manifest id in the namespace cannot be picked up).
    assert!(
        select_recorded_source(&triple("redis", "app", None), None, 0, Some("k1"), &rows).is_none()
    );
}

#[test]
fn select_recorded_source_honors_as_of_and_offset_like_the_mover_selection() {
    let rows = vec![
        catalog_row(
            "k3",
            "pg",
            "app",
            Some("/data"),
            "k3",
            Some("2026-06-03T00:00:00Z"),
            Some(Some(3)),
        ),
        catalog_row(
            "k2",
            "pg",
            "app",
            Some("/data"),
            "k2",
            Some("2026-06-02T00:00:00Z"),
            Some(Some(2)),
        ),
        catalog_row(
            "k1",
            "pg",
            "app",
            Some("/data"),
            "k1",
            Some("2026-06-01T00:00:00Z"),
            Some(Some(1)),
        ),
    ];
    let t = triple("pg", "app", Some("/data"));
    // asOf keeps rows at-or-before the cutoff (mirrors filter_as_of).
    let row =
        select_recorded_source(&t, Some(cutoff("2026-06-02T12:00:00Z")), 0, None, &rows).unwrap();
    assert_eq!(row.name, "k2");
    // Exactly AT an endTime keeps it.
    let row =
        select_recorded_source(&t, Some(cutoff("2026-06-02T00:00:00Z")), 0, None, &rows).unwrap();
    assert_eq!(row.name, "k2");
    // asOf composes with offset ("the previous one as of just after k2").
    let row =
        select_recorded_source(&t, Some(cutoff("2026-06-02T12:00:00Z")), 1, None, &rows).unwrap();
    assert_eq!(row.name, "k1");
    // Before everything -> None.
    assert!(
        select_recorded_source(&t, Some(cutoff("2026-05-01T00:00:00Z")), 0, None, &rows).is_none()
    );
    // offset semantics mirror pick_offset: out-of-range None, negative clamps.
    let row = select_recorded_source(&t, None, 2, None, &rows).unwrap();
    assert_eq!(row.name, "k1");
    assert!(select_recorded_source(&t, None, 3, None, &rows).is_none());
    let row = select_recorded_source(&t, None, -1, None, &rows).unwrap();
    assert_eq!(row.name, "k3");
}

#[test]
fn select_recorded_source_undated_rows_sort_last_and_are_excluded_under_a_cutoff() {
    let rows = vec![
        catalog_row(
            "undated",
            "pg",
            "app",
            Some("/data"),
            "kU",
            None,
            Some(Some(9)),
        ),
        catalog_row(
            "dated",
            "pg",
            "app",
            Some("/data"),
            "k1",
            Some("2026-06-01T00:00:00Z"),
            Some(Some(1)),
        ),
    ];
    let t = triple("pg", "app", Some("/data"));
    // Newest-first puts the dated row first; the undated one is still reachable.
    let row = select_recorded_source(&t, None, 0, None, &rows).unwrap();
    assert_eq!(row.name, "dated");
    let row = select_recorded_source(&t, None, 1, None, &rows).unwrap();
    assert_eq!(row.name, "undated");
    // Under a cutoff an undated row cannot prove membership -> excluded.
    let got = select_recorded_source(&t, Some(cutoff("2026-06-02T00:00:00Z")), 1, None, &rows);
    assert!(
        got.is_none(),
        "undated row must be excluded under asOf, got {got:?}"
    );
}

#[test]
fn snapshot_inherit_active_matches_only_the_snapshot_variant() {
    use kopiur_api::common::{InheritSecurityContextFrom, MoverSpec, SnapshotInherit};
    let with_inherit = |i: Option<InheritSecurityContextFrom>| -> Restore {
        serde_json::from_value(serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "Restore",
            "metadata": { "name": "r", "namespace": "app" },
            "spec": {
                "source": { "snapshotRef": { "name": "s" } },
                "target": { "pvcRef": { "name": "dst" } },
                "mover": serde_json::to_value(MoverSpec {
                    inherit_security_context_from: i,
                    ..Default::default()
                }).unwrap(),
            }
        }))
        .expect("restore fixture")
    };
    // The gate for the P1 coherence rule: only the `snapshot` variant makes
    // `resolve_snapshot` pin data + identity from one CR-catalog row.
    assert!(snapshot_inherit_active(&with_inherit(Some(
        InheritSecurityContextFrom::Snapshot(SnapshotInherit {})
    ))));
    assert!(!snapshot_inherit_active(&with_inherit(None)));
    assert!(!snapshot_inherit_active(&with_inherit(Some(
        InheritSecurityContextFrom::WorkloadSelector(kopiur_api::PodSelector {
            pod_selector: Default::default(),
            container: None,
        })
    ))));
}
