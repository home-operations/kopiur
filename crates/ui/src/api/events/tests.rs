use super::*;

fn event(json: serde_json::Value) -> Event {
    serde_json::from_value(json).expect("a valid Event")
}

#[test]
fn the_field_selector_names_the_regarding_object() {
    assert_eq!(
        field_selector("Snapshot", "nightly-1"),
        "regarding.kind=Snapshot,regarding.name=nightly-1"
    );
}

#[test]
fn an_event_row_flattens_the_object_it_concerns() {
    let e = event(serde_json::json!({
        "apiVersion": "events.k8s.io/v1",
        "kind": "Event",
        "metadata": { "name": "nightly-1.17a", "namespace": "media" },
        "eventTime": "2026-09-08T02:00:00.000000Z",
        "type": "Warning",
        "reason": "MoverJobFailed",
        "note": "the mover exited 1",
        "regarding": { "kind": "Snapshot", "namespace": "media", "name": "nightly-1" }
    }));
    let row = event_row(&e);
    assert_eq!(row.regarding, "Snapshot/media/nightly-1");
    assert_eq!(row.r#type.as_deref(), Some("Warning"));
    assert_eq!(row.reason.as_deref(), Some("MoverJobFailed"));
    assert_eq!(row.message.as_deref(), Some("the mover exited 1"));
    assert!(
        row.time
            .as_deref()
            .is_some_and(|t| t.starts_with("2026-09-08T02:00:00")),
        "got {:?}",
        row.time
    );
}

#[test]
fn an_event_from_a_core_api_writer_still_has_a_time() {
    let e = event(serde_json::json!({
        "apiVersion": "events.k8s.io/v1",
        "kind": "Event",
        "metadata": {
            "name": "nas.17b",
            "namespace": "media",
            "creationTimestamp": "2026-09-08T01:00:00Z"
        },
        "deprecatedLastTimestamp": "2026-09-08T03:00:00Z",
        "regarding": { "kind": "Repository", "namespace": "media", "name": "nas" }
    }));
    let row = event_row(&e);
    assert!(
        row.time
            .as_deref()
            .is_some_and(|t| t.starts_with("2026-09-08T03:00:00")),
        "the last-seen time wins over the creation time: {:?}",
        row.time
    );
}

/// A repeating event keeps its first `eventTime`; only its series says it is
/// still happening. Read by its start, an ongoing warning looks old and sorts
/// under everything newer.
#[test]
fn a_repeating_event_is_dated_by_its_last_occurrence() {
    let e = event(serde_json::json!({
        "apiVersion": "events.k8s.io/v1",
        "kind": "Event",
        "metadata": { "name": "nas.17d", "namespace": "media" },
        "eventTime": "2026-09-08T01:00:00.000000Z",
        "series": { "count": 40, "lastObservedTime": "2026-09-08T04:00:00.250000Z" },
        "regarding": { "kind": "Repository", "namespace": "media", "name": "nas" }
    }));
    assert_eq!(
        event_row(&e).time.as_deref(),
        Some("2026-09-08T04:00:00.250+00:00")
    );
}

#[test]
fn an_event_note_is_redacted_like_every_other_passthrough_text() {
    let e = event(serde_json::json!({
        "apiVersion": "events.k8s.io/v1",
        "kind": "Event",
        "metadata": { "name": "nas.17c", "namespace": "media" },
        "note": "connect refused: AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI",
        "regarding": { "kind": "Repository", "namespace": "media", "name": "nas" }
    }));
    let message = event_row(&e).message.unwrap_or_default();
    assert!(
        !message.contains("wJalrXUtnFEMI"),
        "an event can quote the same kopia output a log tail does: {message}"
    );
}

#[test]
fn rows_are_newest_first_and_capped() {
    let rows: Vec<EventRow> = (0..MAX_EVENTS + 20)
        .map(|i| EventRow {
            time: Some(format!("2026-09-08T{:02}:00:00Z", i % 24)),
            r#type: None,
            reason: None,
            message: None,
            regarding: "Snapshot/media/nightly-1".into(),
        })
        .collect();
    let ordered = ordered(rows);
    assert_eq!(ordered.len(), MAX_EVENTS);
    assert!(
        ordered[0].time >= ordered[1].time,
        "newest first: {:?} then {:?}",
        ordered[0].time,
        ordered[1].time
    );
}

#[test]
fn an_event_with_no_time_sorts_last_rather_than_breaking_the_list() {
    let rows = vec![
        EventRow {
            time: None,
            r#type: None,
            reason: None,
            message: None,
            regarding: "Snapshot/media/a".into(),
        },
        EventRow {
            time: Some("2026-09-08T02:00:00Z".into()),
            r#type: None,
            reason: None,
            message: None,
            regarding: "Snapshot/media/b".into(),
        },
    ];
    let ordered = ordered(rows);
    assert_eq!(ordered[0].regarding, "Snapshot/media/b");
    assert_eq!(ordered[1].time, None);
}

#[test]
fn an_incomplete_query_is_refused_with_the_three_parameters_it_needs() {
    let err = incomplete_query();
    assert_eq!(err.0.status, 400);
    assert!(
        err.0.fix.contains("namespace") && err.0.fix.contains("kind") && err.0.fix.contains("name"),
        "got {}",
        err.0.fix
    );
}
