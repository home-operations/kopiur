use super::*;

fn row(name: &str) -> SnapshotRow {
    serde_json::from_value(serde_json::json!({
        "namespace": "media",
        "name": name,
        "pinned": false,
    }))
    .expect("row fixture")
}

fn names(rows: &[SnapshotRow]) -> Vec<&str> {
    rows.iter().map(|r| r.name.as_str()).collect()
}

fn sort(raw: &str) -> Option<SnapshotSort> {
    parse_sort(Some(raw)).expect("a known key")
}

#[test]
fn a_key_is_the_tables_column_id_with_a_minus_for_descending() {
    assert_eq!(
        parse_sort(Some("-size")).unwrap(),
        Some(SnapshotSort {
            key: SnapshotSortKey::Size,
            descending: true
        })
    );
    assert_eq!(
        parse_sort(Some("snapshot")).unwrap(),
        Some(SnapshotSort {
            key: SnapshotSortKey::Name,
            descending: false
        })
    );
    assert_eq!(parse_sort(Some("  ")).unwrap(), None);
    assert_eq!(parse_sort(None).unwrap(), None);
    assert!(parse_sort(Some("identity")).is_err());
    assert!(parse_sort(Some("--size")).is_err());
}

#[test]
fn numbers_sort_as_numbers_and_empty_values_go_last_either_way() {
    let mut rows = vec![row("none"), row("big"), row("small")];
    rows[1].size_bytes = Some(10_000);
    rows[2].size_bytes = Some(9);
    sort_rows(&mut rows, sort("-size"));
    assert_eq!(names(&rows), ["big", "small", "none"]);
    sort_rows(&mut rows, sort("size"));
    assert_eq!(names(&rows), ["small", "big", "none"]);
}

#[test]
fn no_sort_and_ties_keep_the_order_the_rows_came_in() {
    let mut rows = vec![row("c"), row("a"), row("b")];
    sort_rows(&mut rows, None);
    assert_eq!(names(&rows), ["c", "a", "b"]);
    sort_rows(&mut rows, sort("-size"));
    assert_eq!(names(&rows), ["c", "a", "b"], "all empty: nothing moves");
}

#[test]
fn phase_sorts_worst_first() {
    let mut rows = vec![row("ok"), row("odd"), row("run"), row("bad")];
    rows[0].phase = Some(SnapshotPhaseView::Succeeded);
    rows[1].phase = Some(SnapshotPhaseView::Unknown {
        raw: "Weird".into(),
    });
    rows[2].phase = Some(SnapshotPhaseView::Running);
    rows[3].phase = Some(SnapshotPhaseView::Failed);
    sort_rows(&mut rows, sort("phase"));
    assert_eq!(names(&rows), ["bad", "run", "odd", "ok"]);
}

#[test]
fn times_and_durations_read_the_rows_instants() {
    let mut rows = vec![row("old"), row("new"), row("open")];
    rows[0].start_time = Some("2026-09-08T01:00:00Z".into());
    rows[0].end_time = Some("2026-09-08T01:30:00Z".into());
    rows[1].start_time = Some("2026-09-08T02:00:00Z".into());
    rows[1].end_time = Some("2026-09-08T02:01:00Z".into());
    rows[2].start_time = Some("2026-09-08T03:00:00Z".into());
    sort_rows(&mut rows, sort("-started"));
    assert_eq!(names(&rows), ["open", "new", "old"]);
    sort_rows(&mut rows, sort("-took"));
    assert_eq!(
        names(&rows),
        ["old", "new", "open"],
        "a run still going has no duration"
    );
}

#[test]
fn text_sorts_naturally_and_ignores_case_as_the_other_tables_do() {
    let mut rows = vec![row("photos-10"), row("Photos-3"), row("photos-2")];
    sort_rows(&mut rows, sort("snapshot"));
    assert_eq!(names(&rows), ["photos-2", "Photos-3", "photos-10"]);
    sort_rows(&mut rows, sort("-snapshot"));
    assert_eq!(names(&rows), ["photos-10", "Photos-3", "photos-2"]);
}

#[test]
fn names_then_namespaces_and_words_sort_as_text() {
    let mut rows = vec![row("b"), row("a"), row("c")];
    rows[0].origin = Some(OriginView::Scheduled);
    rows[1].origin = Some(OriginView::Manual);
    sort_rows(&mut rows, sort("-snapshot"));
    assert_eq!(names(&rows), ["c", "b", "a"]);
    sort_rows(&mut rows, sort("origin"));
    assert_eq!(
        names(&rows),
        ["a", "b", "c"],
        "Manual, Scheduled, then the empty one"
    );
}
