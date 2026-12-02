use super::*;

// Formerly in scope via the flat `sweep.rs`.
use std::collections::HashSet;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::ConfigMap;
use kube::ResourceExt;

use kopiur_api::restore::Restore;
use kopiur_api::snapshot::{Snapshot, SnapshotPhase};
use kopiur_mover::bootstrap::RESULT_CONFIGMAP_KEY;

use crate::consts::{
    MANAGED_BY_LABEL, MANAGED_BY_VALUE, PROJECTED_AT_ANNOTATION, SNAPSHOT_CLEANUP_FINALIZER,
};
use crate::jobs::WORK_SPEC_FILE;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{OwnerReference, Time};
use kube::core::ObjectMeta;
use std::collections::BTreeMap;

// --- legacy projected credential Secrets (#231) --------------------------

use crate::consts::PROJECTED_FROM_ANNOTATION;
use crate::consts::{COMPONENT_LABEL, CREDS_COMPONENT, CREDS_SCOPE_CR, CREDS_SCOPE_LABEL};

// --- batch delete-Job leak backstop (M5a) --------------------------------

use crate::consts::{DELETE_MEMBERS_ANNOTATION, OP_LABEL, OP_SNAPSHOT_DELETE_BATCH};
use k8s_openapi::api::batch::v1::{JobCondition, JobStatus};
mod batch_jobs;
mod legacy_and_restore_copies;
mod snapshot_copies;
mod work_spec_configmaps;

const NOW: i64 = 1_700_000_000;
const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;

/// A fully legacy-shaped projected credential Secret in `ns` created
/// `age_secs` ago: managed-by + component labels, projected-from
/// annotation, NO scope marker, NO ownerRef. Tests mutate it into the control
/// shapes. Metadata-only, exactly as the sweep lists it.
fn legacy_secret(ns: &str, name: &str, age_secs: i64) -> SecretMeta {
    let labels = BTreeMap::from([
        (MANAGED_BY_LABEL.to_string(), MANAGED_BY_VALUE.to_string()),
        (COMPONENT_LABEL.to_string(), CREDS_COMPONENT.to_string()),
    ]);
    let annotations = BTreeMap::from([(
        PROJECTED_FROM_ANNOTATION.to_string(),
        "kopiur-system/repo-pw".to_string(),
    )]);
    SecretMeta {
        types: None,
        metadata: ObjectMeta {
            name: Some(name.to_string()),
            namespace: Some(ns.to_string()),
            labels: Some(labels),
            annotations: Some(annotations),
            creation_timestamp: Some(Time(
                k8s_openapi::jiff::Timestamp::from_second(NOW - age_secs).unwrap(),
            )),
            ..Default::default()
        },
        _phantom: std::marker::PhantomData,
    }
}

/// A stable per-CR copy: the legacy shape plus the scope marker and a
/// controller ownerRef to a `Snapshot` of our API group — i.e. what
/// `build_projected_secret` writes today. `age_secs` is applied to
/// `projected-at` (the re-stamped clock), not `creationTimestamp`, mirroring a
/// copy refreshed in place.
fn stable_secret(ns: &str, name: &str, owner_uid: &str, age_secs: i64) -> SecretMeta {
    let mut s = legacy_secret(ns, name, 400 * DAY);
    s.metadata
        .labels
        .as_mut()
        .unwrap()
        .insert(CREDS_SCOPE_LABEL.to_string(), CREDS_SCOPE_CR.to_string());
    s.metadata.annotations.as_mut().unwrap().insert(
        PROJECTED_AT_ANNOTATION.to_string(),
        chrono::DateTime::from_timestamp(NOW - age_secs, 0)
            .unwrap()
            .to_rfc3339(),
    );
    s.metadata.owner_references = Some(vec![owner_ref("Snapshot", owner_uid, kopiur_api::GROUP)]);
    s
}

fn owner_ref(kind: &str, uid: &str, group: &str) -> OwnerReference {
    OwnerReference {
        api_version: format!("{group}/v1alpha1"),
        kind: kind.to_string(),
        name: "owner".to_string(),
        uid: uid.to_string(),
        controller: Some(true),
        block_owner_deletion: Some(false),
    }
}

fn secret_names(picked: &[&SecretMeta]) -> Vec<String> {
    picked.iter().map(|s| s.name_any()).collect()
}

fn uids(list: &[&str]) -> HashSet<String> {
    list.iter().map(|s| s.to_string()).collect()
}
