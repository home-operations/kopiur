//! VolSync `spec.trigger` → kopiur: a cron schedule becomes a
//! `SnapshotSchedule`, a manual token becomes `SnapshotPolicy.spec.trigger.manual`.
//! Both movers share the mapping, so every case runs against restic AND the
//! fork-kopia translator.

use super::*;

/// Translate a source carrying `trigger` with both movers.
fn both_movers(trigger: serde_json::Value) -> [Translation; 2] {
    let restic = source_spec(serde_json::json!({
        "sourcePVC": "data",
        "trigger": trigger,
        "restic": { "repository": "vs-secret" }
    }));
    let kopia = source_spec(serde_json::json!({
        "sourcePVC": "data",
        "trigger": trigger,
        "kopia": { "repository": "vs-secret" }
    }));
    [
        translate_source("app", "media", &restic, &repo_ref()).unwrap(),
        crate::kopia::translate_source("app", "media", &kopia, &repo_ref()).unwrap(),
    ]
}

fn typed_policy(t: &Translation) -> kopiur_api::SnapshotPolicySpec {
    assert_eq!(t.objects[0]["kind"], "SnapshotPolicy");
    serde_json::from_value(t.objects[0]["spec"].clone()).expect("valid SnapshotPolicySpec")
}

fn note<'a>(t: &'a Translation, field: &str) -> Option<&'a Disposition> {
    t.notes
        .iter()
        .find(|n| n.field == field)
        .map(|n| &n.disposition)
}

#[test]
fn volsync_manual_trigger_maps_to_policy_trigger() {
    for t in both_movers(serde_json::json!({ "manual": "once" })) {
        let policy = typed_policy(&t);
        let trigger = policy.trigger.expect("policy carries spec.trigger");
        assert_eq!(trigger.manual.as_deref(), Some("once"));
        assert_eq!(
            trigger.on_no_sources,
            kopiur_api::snapshot_policy::OnNoSources::Defer
        );
        assert_eq!(
            trigger.concurrency,
            kopiur_api::snapshot_policy::TriggerConcurrency::Wait
        );
        // Manual-only: a policy and no SnapshotSchedule.
        assert_eq!(t.objects.len(), 1, "{:?}", t.objects);
        match note(&t, "spec.trigger.manual") {
            Some(Disposition::Mapped { to }) => {
                assert_eq!(to, "SnapshotPolicy.spec.trigger.manual");
            }
            other => panic!("spec.trigger.manual must be Mapped, got {other:?}"),
        }
        // Nothing about the trigger is reported as unmappable or ignored.
        assert!(
            !t.notes.iter().any(|n| n.field.starts_with("spec.trigger")
                && !matches!(n.disposition, Disposition::Mapped { .. })),
            "{:?}",
            t.notes
        );
    }
}

#[test]
fn volsync_schedule_trigger_unchanged() {
    for t in both_movers(serde_json::json!({ "schedule": "0 3 * * *" })) {
        assert!(typed_policy(&t).trigger.is_none());
        assert_eq!(t.objects.len(), 2);
        let schedule = &t.objects[1];
        assert_eq!(schedule["kind"], "SnapshotSchedule");
        assert_eq!(schedule["spec"]["schedule"]["cron"], "0 3 * * *");
        assert_eq!(schedule["spec"]["policyRef"]["name"], "app");
        assert!(matches!(
            note(&t, "spec.trigger.schedule"),
            Some(Disposition::Mapped { .. })
        ));
        assert!(note(&t, "spec.trigger.manual").is_none());
    }
}

#[test]
fn volsync_absent_trigger_is_still_noted() {
    for t in both_movers(serde_json::Value::Null) {
        assert!(typed_policy(&t).trigger.is_none());
        assert_eq!(t.objects.len(), 1);
        assert!(matches!(
            note(&t, "spec.trigger"),
            Some(Disposition::Ignored { .. })
        ));
    }
}

#[test]
fn volsync_invalid_manual_token_is_unmappable_not_emitted() {
    for token in [String::new(), "a".repeat(254)] {
        for t in both_movers(serde_json::json!({ "manual": token })) {
            // The emitted policy must still pass admission: no bad token in it.
            assert!(typed_policy(&t).trigger.is_none());
            assert!(t.has_unmappable);
            match note(&t, "spec.trigger.manual") {
                Some(Disposition::Unmappable { reason }) => {
                    assert!(reason.contains("Fix:"), "{reason}");
                }
                other => panic!("invalid token must be Unmappable, got {other:?}"),
            }
        }
    }
}

#[test]
fn invalid_token_message_carries_exactly_one_fix() {
    for t in both_movers(serde_json::json!({ "manual": "" })) {
        let Some(Disposition::Unmappable { reason }) = note(&t, "spec.trigger.manual") else {
            panic!("expected Unmappable");
        };
        assert_eq!(reason.matches("Fix:").count(), 1, "{reason}");
        assert!(!reason.contains("Then add the trigger by hand"), "{reason}");
        assert!(reason.contains("without spec.trigger"), "{reason}");
    }
}

#[test]
fn a_trigger_with_both_schedule_and_manual_maps_both_halves() {
    for t in both_movers(serde_json::json!({ "schedule": "0 3 * * *", "manual": "v1" })) {
        let policy = typed_policy(&t);
        assert_eq!(
            policy.trigger.and_then(|tr| tr.manual).as_deref(),
            Some("v1")
        );
        assert_eq!(t.objects.len(), 2, "{:?}", t.objects);
        assert_eq!(t.objects[1]["kind"], "SnapshotSchedule");
        assert!(matches!(
            note(&t, "spec.trigger.schedule"),
            Some(Disposition::Mapped { .. })
        ));
        assert!(matches!(
            note(&t, "spec.trigger.manual"),
            Some(Disposition::Mapped { .. })
        ));
    }
}
