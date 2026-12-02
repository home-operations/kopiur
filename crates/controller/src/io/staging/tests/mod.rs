use super::*;

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::{
    PersistentVolume, PersistentVolumeClaim, PersistentVolumeClaimSpec, VolumeResourceRequirements,
};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use kube::core::ObjectMeta;

use kopiur_api::{CopyMethod, StagingSpec};

fn class(name: &str, driver: &str, default: bool) -> ClassInfo {
    ClassInfo {
        name: name.into(),
        driver: driver.into(),
        is_default: default,
    }
}

/// A source PVC with the common `fast`/RWO/Filesystem shape, for the override tests.
fn override_test_source() -> PersistentVolumeClaim {
    PersistentVolumeClaim {
        spec: Some(PersistentVolumeClaimSpec {
            access_modes: Some(vec!["ReadWriteOnce".into()]),
            storage_class_name: Some("fast".into()),
            volume_mode: Some("Filesystem".into()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn storage(driver: Option<&str>, class_provisions_driver: bool) -> SourceStorage {
    SourceStorage {
        driver: driver.map(str::to_string),
        class_provisions_driver,
        bound: true,
    }
}

fn pin(class: &str, inferred: bool) -> StagedClassPin {
    StagedClassPin {
        class: class.into(),
        inferred,
    }
}

// --- vs_wait_outcome: the issue-#198 decision (error ≠ failure; deadline is) ---

fn t0() -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339("2026-07-04T18:30:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc)
}

fn obs(ready: bool, error: Option<&str>, age: Option<std::time::Duration>) -> VsObservation {
    VsObservation {
        ready,
        restore_size: Some("5Gi".into()),
        error: error.map(str::to_string),
        created_at: age.map(|a| t0() - chrono::Duration::from_std(a).unwrap()),
    }
}

const TEN_MIN: Option<std::time::Duration> = Some(std::time::Duration::from_secs(600));

mod class_decision;
mod class_inference;
mod class_preflight;
mod pvc_bind;
mod snapshot_wait;
mod staged_pvc_shape;
