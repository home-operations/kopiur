//! #871 M4: an optional kind (`Maintenance`, `SnapshotReplication`) the caller
//! may not list (403) leaves its section out with a note — it does not fail
//! the whole `status` overview — while 404 (older operator) stays a silent
//! `None` and any other error stays fatal.

use super::*;
use crate::status::{forbidden_section_note, optional_list};

fn api_err(code: u16, reason: &str) -> kube::Error {
    kube::Error::Api(
        kube::core::Status::failure("denied", reason)
            .with_code(code)
            .boxed(),
    )
}

#[test]
fn forbidden_optional_kind_is_absent_with_a_note() {
    let (items, note) = optional_list::<()>(
        Err(api_err(403, "Forbidden")),
        "Maintenance",
        "maintenances",
        None,
    )
    .expect("403 must not fail the overview");
    assert!(items.is_none());
    let note = note.expect("a note names the omitted section");
    assert!(note.starts_with("maintenances (forbidden): "), "{note}");
    assert!(note.contains("Grant `list`"), "{note}");
    assert_eq!(note, forbidden_section_note("maintenances"));
}

#[test]
fn missing_crd_is_silently_absent_and_other_errors_stay_fatal() {
    let (items, note) = optional_list::<()>(
        Err(api_err(404, "NotFound")),
        "Maintenance",
        "maintenances",
        None,
    )
    .expect("404 is an older operator");
    assert!(items.is_none() && note.is_none());
    assert!(
        optional_list::<()>(
            Err(api_err(500, "InternalError")),
            "Maintenance",
            "maintenances",
            None
        )
        .is_err()
    );
    let (items, note) = optional_list(Ok(vec![1]), "Maintenance", "maintenances", None).unwrap();
    assert_eq!(items, Some(vec![1]));
    assert!(note.is_none());
}

#[test]
fn notes_travel_onto_the_report() {
    let inputs = StatusInputs {
        notes: vec![forbidden_section_note("maintenances")],
        ..StatusInputs::default()
    };
    let report = build_report(&inputs, None);
    assert_eq!(report.notes.len(), 1);
    let wire = serde_json::to_value(&report).unwrap();
    assert!(wire["notes"][0].as_str().unwrap().contains("maintenances"));
    let empty = serde_json::to_value(build_report(&StatusInputs::default(), None)).unwrap();
    assert!(empty.get("notes").is_none(), "absent when empty");
}
