//! #871 I4: VolSync's "one scheduled + one manual ReplicationSource per PVC"
//! pattern becomes ONE policy (carrying the manual token) plus one schedule —
//! never two policies backing up the same PVC. Both movers.

use super::*;
use crate::translate::{SourceUnit, merge_manual_companions};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mover {
    Restic,
    Kopia,
}

fn unit(
    mover: Mover,
    name: &str,
    pvc: &str,
    trigger: serde_json::Value,
    extra: serde_json::Value,
) -> SourceUnit<Mover> {
    let mut block = serde_json::json!({ "repository": "vs-secret" });
    if let (Some(b), Some(e)) = (block.as_object_mut(), extra.as_object()) {
        b.extend(e.clone());
    }
    let translation = match mover {
        Mover::Restic => {
            let spec = source_spec(
                serde_json::json!({ "sourcePVC": pvc, "trigger": trigger, "restic": block }),
            );
            translate_source(name, "media", &spec, &repo_ref()).unwrap()
        }
        Mover::Kopia => {
            let spec = source_spec(
                serde_json::json!({ "sourcePVC": pvc, "trigger": trigger, "kopia": block }),
            );
            crate::kopia::translate_source(name, "media", &spec, &repo_ref()).unwrap()
        }
    };
    SourceUnit {
        name: name.into(),
        namespace: "media".into(),
        key: mover,
        translation,
    }
}

fn kinds(u: &SourceUnit<Mover>) -> Vec<String> {
    u.translation
        .objects
        .iter()
        .map(|o| o["kind"].as_str().unwrap().to_string())
        .collect()
}

fn disposition<'a>(u: &'a SourceUnit<Mover>, field: &str) -> Option<&'a Disposition> {
    u.translation
        .notes
        .iter()
        .rev()
        .find(|n| n.field == field)
        .map(|n| &n.disposition)
}

#[test]
fn scheduled_plus_manual_on_one_pvc_merge_into_one_policy() {
    for mover in [Mover::Restic, Mover::Kopia] {
        let mut units = vec![
            unit(
                mover,
                "app",
                "data",
                serde_json::json!({ "schedule": "0 3 * * *" }),
                serde_json::json!({}),
            ),
            unit(
                mover,
                "app-manual",
                "data",
                serde_json::json!({ "manual": "v1.2.3" }),
                serde_json::json!({}),
            ),
        ];
        merge_manual_companions(&mut units);
        assert_eq!(
            kinds(&units[0]),
            ["SnapshotPolicy", "SnapshotSchedule"],
            "{mover:?}"
        );
        let policy = &units[0].translation.objects[0];
        assert_eq!(policy["metadata"]["name"], "app");
        assert_eq!(policy["spec"]["trigger"]["manual"], "v1.2.3");
        assert!(
            units[1].translation.objects.is_empty(),
            "no second policy: {mover:?}"
        );
        match disposition(&units[1], "spec.trigger.manual") {
            Some(Disposition::Mapped { to }) => {
                assert!(to.contains("SnapshotPolicy app"), "{to}");
                assert!(to.contains("merged"), "{to}");
            }
            other => panic!("merged trigger must be Mapped, got {other:?}"),
        }
        // The merged policy is a valid typed SnapshotPolicySpec.
        let _: kopiur_api::SnapshotPolicySpec =
            serde_json::from_value(policy["spec"].clone()).unwrap();
        assert!(!units[1].translation.has_unmappable);
    }
}

#[test]
fn incompatible_pair_is_not_merged_and_needs_review() {
    for mover in [Mover::Restic, Mover::Kopia] {
        let mut units = vec![
            unit(
                mover,
                "app",
                "data",
                serde_json::json!({ "schedule": "0 3 * * *" }),
                serde_json::json!({ "copyMethod": "Snapshot" }),
            ),
            unit(
                mover,
                "app-manual",
                "data",
                serde_json::json!({ "manual": "v1" }),
                serde_json::json!({ "copyMethod": "Clone" }),
            ),
        ];
        merge_manual_companions(&mut units);
        assert_eq!(kinds(&units[0]), ["SnapshotPolicy", "SnapshotSchedule"]);
        assert_eq!(kinds(&units[1]), ["SnapshotPolicy"], "left as-is");
        assert!(
            units[0].translation.objects[0]["spec"]
                .get("trigger")
                .is_none()
        );
        assert!(units[1].translation.has_unmappable);
        match disposition(&units[1], "spec.trigger.manual") {
            Some(Disposition::Unmappable { reason }) => {
                assert!(reason.contains("copyMethod"), "{reason}");
                assert!(reason.contains("app"), "{reason}");
                assert!(reason.contains("by hand"), "{reason}");
            }
            other => panic!("expected Unmappable, got {other:?}"),
        }
    }
    // Different movers (so different repositories/credentials) never merge.
    let mut units = vec![
        unit(
            Mover::Restic,
            "app",
            "data",
            serde_json::json!({ "schedule": "0 3 * * *" }),
            serde_json::json!({}),
        ),
        unit(
            Mover::Kopia,
            "app-manual",
            "data",
            serde_json::json!({ "manual": "v1" }),
            serde_json::json!({}),
        ),
    ];
    merge_manual_companions(&mut units);
    assert_eq!(kinds(&units[1]), ["SnapshotPolicy"]);
    assert!(matches!(
        disposition(&units[1], "spec.trigger.manual"),
        Some(Disposition::Unmappable { .. })
    ));
}

#[test]
fn single_sources_and_other_pvcs_are_unchanged() {
    for mover in [Mover::Restic, Mover::Kopia] {
        let mut units = vec![
            unit(
                mover,
                "app",
                "data",
                serde_json::json!({ "schedule": "0 3 * * *" }),
                serde_json::json!({}),
            ),
            unit(
                mover,
                "other",
                "logs",
                serde_json::json!({ "manual": "v1" }),
                serde_json::json!({}),
            ),
        ];
        let before: Vec<_> = units
            .iter()
            .map(|u| (u.translation.objects.clone(), u.translation.notes.len()))
            .collect();
        merge_manual_companions(&mut units);
        let after: Vec<_> = units
            .iter()
            .map(|u| (u.translation.objects.clone(), u.translation.notes.len()))
            .collect();
        assert_eq!(before, after);
    }
}

#[test]
fn the_merged_note_names_the_manual_sources_dropped_identity() {
    let mut units = vec![
        unit(
            Mover::Kopia,
            "app",
            "data",
            serde_json::json!({ "schedule": "0 3 * * *" }),
            serde_json::json!({}),
        ),
        unit(
            Mover::Kopia,
            "app-manual",
            "data",
            serde_json::json!({ "manual": "v1" }),
            serde_json::json!({ "sourcePathOverride": "/legacy" }),
        ),
    ];
    let manual_spec = units[1].translation.objects[0]["spec"].clone();
    let username = manual_spec["identity"]["username"]
        .as_str()
        .expect("fork pins identity")
        .to_string();
    let path = manual_spec["sources"][0]["sourcePathOverride"]
        .as_str()
        .expect("fork pins path")
        .to_string();
    merge_manual_companions(&mut units);
    let Some(Disposition::Mapped { to }) = disposition(&units[1], "spec.trigger.manual") else {
        panic!("expected Mapped");
    };
    assert!(to.contains(&username), "{to}");
    assert!(to.contains(&format!("sourcePathOverride {path}")), "{to}");
    assert!(to.contains("are dropped"), "{to}");
    assert!(to.contains("not adopted"), "{to}");
    // Restic pins no identity: nothing to name.
    let mut units = vec![
        unit(
            Mover::Restic,
            "app",
            "data",
            serde_json::json!({ "schedule": "0 3 * * *" }),
            serde_json::json!({}),
        ),
        unit(
            Mover::Restic,
            "app-manual",
            "data",
            serde_json::json!({ "manual": "v1" }),
            serde_json::json!({}),
        ),
    ];
    merge_manual_companions(&mut units);
    let Some(Disposition::Mapped { to }) = disposition(&units[1], "spec.trigger.manual") else {
        panic!("expected Mapped");
    };
    assert!(!to.contains("identity"), "{to}");
}
