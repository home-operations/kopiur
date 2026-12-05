//! #832: VolSync's `moverAffinity` (and, on destinations, the whole
//! `MoverConfig`) maps onto the translated object's own per-recipe `mover`,
//! now that `MoverSpec` has placement — for both movers, both directions. What
//! still has no kopiur equivalent is reported, never silently dropped.

use super::*;

fn affinity() -> serde_json::Value {
    serde_json::json!({ "nodeAffinity": { "requiredDuringSchedulingIgnoredDuringExecution": {
        "nodeSelectorTerms": [{ "matchExpressions": [{
            "key": "kubernetes.io/hostname", "operator": "In", "values": ["node-a"]
        }]}]
    }}})
}

fn mover_config() -> serde_json::Value {
    serde_json::json!({
        "moverAffinity": affinity(),
        "moverResources": { "limits": { "memory": "512Mi" } },
        "moverSecurityContext": { "fsGroup": 2000 },
        "moverServiceAccount": "custom-sa",
        "moverPodLabels": { "team": "storage" }
    })
}

fn with_mover_config(mut block: serde_json::Value) -> serde_json::Value {
    let extra = mover_config();
    for (k, v) in extra.as_object().expect("object") {
        block[k] = v.clone();
    }
    block
}

fn disposition<'t>(t: &'t Translation, field: &str) -> &'t Disposition {
    &t.notes
        .iter()
        .find(|n| n.field == field)
        .unwrap_or_else(|| panic!("no note for {field}: {:?}", t.notes))
        .disposition
}

fn assert_mapped(t: &Translation, field: &str, to: &str) {
    assert_eq!(
        disposition(t, field),
        &Disposition::Mapped { to: to.into() },
        "{field}"
    );
}

fn assert_unmappable(t: &Translation, field: &str) {
    assert!(
        matches!(disposition(t, field), Disposition::Unmappable { .. }),
        "{field} must be reported, not dropped"
    );
}

/// The mover block, checked against the real kopiur type.
fn typed_mover(obj: &serde_json::Value) -> kopiur_api::common::MoverSpec {
    serde_json::from_value(obj["spec"]["mover"].clone()).expect("valid MoverSpec")
}

fn assert_pod_knobs(obj: &serde_json::Value) {
    assert_eq!(obj["spec"]["mover"]["affinity"], affinity());
    assert_eq!(
        obj["spec"]["mover"]["resources"]["limits"]["memory"],
        "512Mi"
    );
    assert_eq!(obj["spec"]["mover"]["podSecurityContext"]["fsGroup"], 2000);
    assert!(typed_mover(obj).affinity.is_some());
}

#[test]
fn fork_source_mover_affinity_maps_onto_the_policy_mover() {
    let spec = source_spec(serde_json::json!({
        "sourcePVC": "data",
        "kopia": with_mover_config(serde_json::json!({ "repository": "vs-secret" }))
    }));
    let t = translate_source("app", "media", &spec, &repo_ref()).unwrap();
    assert_pod_knobs(&t.objects[0]);
    assert_mapped(
        &t,
        "spec.kopia.moverAffinity",
        "SnapshotPolicy.spec.mover.affinity",
    );
    assert_unmappable(&t, "spec.kopia.moverServiceAccount");
    assert_unmappable(&t, "spec.kopia.moverPodLabels");
}

#[test]
fn restic_source_mover_affinity_maps_onto_the_policy_mover() {
    let spec = source_spec(serde_json::json!({
        "sourcePVC": "data",
        "restic": with_mover_config(serde_json::json!({ "repository": "restic-secret" }))
    }));
    let t = crate::translate::translate_source("app", "media", &spec, &repo_ref()).unwrap();
    assert_pod_knobs(&t.objects[0]);
    assert_mapped(
        &t,
        "spec.restic.moverAffinity",
        "SnapshotPolicy.spec.mover.affinity",
    );
    // Previously not even modeled, so silently dropped.
    assert_unmappable(&t, "spec.restic.moverPodLabels");
}

#[test]
fn fork_destination_mover_config_maps_onto_the_restore_mover() {
    let spec = dest_spec(serde_json::json!({
        "kopia": with_mover_config(serde_json::json!({
            "repository": "vs-secret",
            "destinationPVC": "data",
            "cacheCapacity": "1Gi"
        }))
    }));
    let t = translate_destination("app-dst", "media", &spec, &repo_ref(), "app").unwrap();
    let restore = &t.objects[0];
    assert_pod_knobs(restore);
    assert_eq!(
        restore["spec"]["mover"]["cache"]["capacity"], "1Gi",
        "the cache knobs still ride alongside"
    );
    assert_mapped(
        &t,
        "spec.kopia.moverAffinity",
        "Restore.spec.mover.affinity",
    );
    assert_mapped(
        &t,
        "spec.kopia.moverResources",
        "Restore.spec.mover.resources",
    );
    assert_mapped(
        &t,
        "spec.kopia.moverSecurityContext",
        "Restore.spec.mover.podSecurityContext",
    );
    assert_unmappable(&t, "spec.kopia.moverServiceAccount");
    assert_unmappable(&t, "spec.kopia.moverPodLabels");
    let _typed: kopiur_api::RestoreSpec =
        serde_json::from_value(restore["spec"].clone()).expect("valid RestoreSpec");
}

#[test]
fn restic_destination_mover_config_maps_onto_the_restore_mover() {
    let spec = dest_spec(serde_json::json!({
        "restic": with_mover_config(serde_json::json!({
            "repository": "restic-secret",
            "destinationPVC": "data"
        }))
    }));
    let t = crate::translate::translate_destination("app-dst", "media", &spec, "app").unwrap();
    let restore = &t.objects[0];
    assert_pod_knobs(restore);
    assert_mapped(
        &t,
        "spec.restic.moverAffinity",
        "Restore.spec.mover.affinity",
    );
    assert_unmappable(&t, "spec.restic.moverServiceAccount");
    assert_unmappable(&t, "spec.restic.moverPodLabels");
    let _typed: kopiur_api::RestoreSpec =
        serde_json::from_value(restore["spec"].clone()).expect("valid RestoreSpec");
}

#[test]
fn a_destination_without_mover_config_emits_no_mover() {
    let spec = dest_spec(serde_json::json!({
        "restic": { "repository": "restic-secret", "destinationPVC": "data" }
    }));
    let t = crate::translate::translate_destination("app-dst", "media", &spec, "app").unwrap();
    assert!(t.objects[0]["spec"].get("mover").is_none());
}
