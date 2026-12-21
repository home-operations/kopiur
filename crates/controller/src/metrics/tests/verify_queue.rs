//! #892: `kopiur_snapshot_verify_waiting_for_slot`, the store-backed gauge of
//! policies whose due verification waits behind a repository's verify cap.

use super::*;

use kopiur_api::SnapshotPolicy;

use super::super::observers::verify::verify_waiting_for_slot;

fn policy(ns: &str, name: &str, queued: Option<&str>) -> SnapshotPolicy {
    let conditions = match queued {
        Some(status) => serde_json::json!([{
            "type": "VerificationQueued",
            "status": status,
            "reason": "WaitingForVerifySlot",
            "message": "m",
            "lastTransitionTime": "2026-01-01T00:00:00Z",
        }]),
        None => serde_json::json!([]),
    };
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": name, "namespace": ns },
        "spec": {
            "repository": { "name": "nas" },
            "sources": [{ "pvc": { "name": "data" } }],
        },
        "status": { "conditions": conditions },
    }))
    .expect("policy fixture")
}

#[test]
fn the_predicate_keys_on_the_condition_being_true() {
    assert!(verify_waiting_for_slot(&policy("apps", "a", Some("True"))));
    assert!(!verify_waiting_for_slot(&policy(
        "apps",
        "a",
        Some("False")
    )));
    assert!(!verify_waiting_for_slot(&policy("apps", "a", None)));
}

#[test]
fn one_series_per_queued_policy_and_absent_once_healed() {
    let m = Metrics::new();
    let (reader, mut writer) = reflector::store::<SnapshotPolicy>();
    let q1 = policy("apps", "q1", Some("True"));
    for cr in [
        q1.clone(),
        policy("apps", "q2", Some("True")),
        policy("apps", "healed", Some("False")),
        policy("apps", "never", None),
    ] {
        writer.apply_watcher_event(&watcher::Event::Apply(cr));
    }
    m.register_resource_observers(ResourceStores {
        policies: reader,
        ..ResourceStores::empty()
    });
    let text = String::from_utf8(m.gather()).unwrap();
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("kopiur_snapshot_verify_waiting_for_slot{"))
        .collect();
    assert_eq!(lines.len(), 2, "one series per queued policy: {text}");
    for l in &lines {
        assert!(l.contains("namespace=\"apps\""), "{l}");
        assert!(l.trim_end().ends_with(" 1"), "{l}");
    }
    assert!(!text.contains("name=\"healed\""), "{text}");

    writer.apply_watcher_event(&watcher::Event::Delete(q1));
    let text = String::from_utf8(m.gather()).unwrap();
    assert!(!text.contains("name=\"q1\""), "absent, not 0: {text}");
}

/// A suspended policy is not waiting for anything, whatever a stale
/// condition says, so it is never counted.
#[test]
fn a_suspended_policy_is_never_counted_as_waiting() {
    let mut p = policy("apps", "s", Some("True"));
    p.spec.suspend = true;
    assert!(!verify_waiting_for_slot(&p));
}
