use super::*;

/// Recorded values are exported only once the observers are registered — the
/// bound instruments have no exporter before that — and then immediately,
/// with nothing recorded twice.
#[test]
fn values_recorded_before_registration_are_exported_after_it() {
    let m = Metrics::new();
    let repo = with_uid(repository_cr("apps", "nas", "Ready"), "u");
    m.set_repo_size_bytes(&repo, 4096);
    assert!(lines(&text(&m), "kopiur_repo_size_bytes").is_empty());

    let mut w = World::registered(&m);
    apply(&mut w.repositories, &repo);
    let t = text(&m);
    let got = lines(&t, "kopiur_repo_size_bytes");
    assert_eq!(got.len(), 1, "{t}");
    assert_eq!(value(got[0]), "4096", "{t}");
}

/// Registering twice exports each bound metric once, not twice.
#[test]
fn a_second_registration_exports_nothing_twice() {
    let m = Metrics::new();
    let mut w = World::registered(&m);
    let _second = World::registered(&m);
    let repo = with_uid(repository_cr("apps", "nas", "Ready"), "u");
    apply(&mut w.repositories, &repo);
    m.set_repo_size_bytes(&repo, 1);
    let t = text(&m);
    assert_eq!(lines(&t, "kopiur_repo_size_bytes").len(), 1, "{t}");
}

/// A per-run object's series is pruned even if `/metrics` is never scraped:
/// recording keeps the map bounded by the live set, not by history. Here a
/// thousand Snapshots are refused and deleted one after another with no
/// collection in between; a single live one remains.
#[test]
fn the_map_stays_bounded_without_a_scrape() {
    let m = Metrics::new();
    let mut w = World::registered(&m);
    for i in 0..1000 {
        let snap = with_uid(
            snapshot_cr("apps", &format!("run-{i}"), None, serde_json::Value::Null),
            &format!("u-{i}"),
        );
        apply(&mut w.snapshots, &snap);
        m.inc_backup_refused(&snap, "RepositoryReadOnly");
        delete(&mut w.snapshots, &snap);
    }
    let survivor = with_uid(
        snapshot_cr("apps", "live", None, serde_json::Value::Null),
        "u-live",
    );
    apply(&mut w.snapshots, &survivor);
    m.inc_backup_refused(&survivor, "RepositoryReadOnly");

    assert!(
        m.refusal_points_for_test() < 200,
        "the per-run map grew with history: {}",
        m.refusal_points_for_test()
    );
    let t = text(&m);
    let got = lines(&t, "kopiur_snapshot_refusals_total");
    assert_eq!(got.len(), 1, "{t}");
    assert!(got[0].contains("name=\"live\""), "{t}");
}
