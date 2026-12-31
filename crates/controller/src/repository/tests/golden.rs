//! Golden pins of the bootstrap work-spec bodies, per repository kind (WI-26,
//! stage 0). Taken from the two hand-written builders BEFORE they were merged
//! into the one kind-aware builder, so the merge is proven byte-identical on the wire
//! for both kinds: any drift in a scope hook (hostname, target namespace,
//! lease owner, `scanCatalog`) fails here.

use super::*;
use crate::repository::bootstrap::work_spec::{BootstrapWorkSpecInputs, bootstrap_work_spec};
use kopiur_api::backend::Backend;
use kopiur_api::backend::FilesystemBackend;
use kopiur_mover::workspec::MoverWorkSpec;

fn backend() -> Backend {
    Backend::Filesystem(FilesystemBackend {
        path: "/repo".into(),
        volume: None,
    })
}

fn parameters() -> kopiur_api::repository::RepositoryParameters {
    serde_json::from_value(serde_json::json!({
        "epoch": { "minDuration": "6h" }
    }))
    .expect("parameters")
}

fn throttle() -> kopiur_mover::workspec::ThrottleSpec {
    kopiur_mover::workspec::ThrottleSpec {
        upload_bytes_per_second: Some(1024),
        ..Default::default()
    }
}

fn wire(spec: &MoverWorkSpec) -> serde_json::Value {
    serde_json::to_value(spec).expect("work spec serializes")
}

#[test]
fn golden_repository_bootstrap_work_spec() {
    let p = parameters();
    let spec = bootstrap_work_spec(
        &backend(),
        BootstrapWorkSpecInputs {
            kind: RepositoryKind::Repository,
            name: "nas",
            job_ns: "billing",
            auto_create: false,
            create_block: Some(kopiur_mover::workspec::CreateBlock::SpecDisabled),
            pinned_unique_id: Some("U1".into()),
            create_via_reinit_ack: false,
            probe_only: false,
            create: None,
            throttle: throttle(),
            cluster: Some("east"),
            foreign: ForeignSnapshots::Ignore,
            read_only: false,
            maintenance_enabled: true,
            foreign_maintenance: false,
            parameters: Some(&p),
            ca_bundle_pem: Some("PEM".into()),
            seed: None,
        },
    )
    .unwrap();
    assert_eq!(wire(&spec), golden_repository());
}

#[test]
fn golden_cluster_repository_bootstrap_work_spec() {
    let p = parameters();
    let spec = bootstrap_work_spec(
        &backend(),
        BootstrapWorkSpecInputs {
            kind: RepositoryKind::ClusterRepository,
            name: "shared",
            job_ns: "kopia-system",
            auto_create: false,
            create_block: Some(kopiur_mover::workspec::CreateBlock::SpecDisabled),
            pinned_unique_id: Some("U1".into()),
            create_via_reinit_ack: false,
            probe_only: false,
            create: None,
            throttle: throttle(),
            cluster: Some("east"),
            foreign: ForeignSnapshots::Ignore,
            read_only: false,
            maintenance_enabled: true,
            foreign_maintenance: false,
            parameters: Some(&p),
            ca_bundle_pem: Some("PEM".into()),
            seed: None,
        },
    )
    .unwrap();
    assert_eq!(wire(&spec), golden_cluster());
}

fn golden_repository() -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "operation": {
            "bootstrapRepository": {
                "autoCreate": false,
                "createBlock": "specDisabled",
                "pinnedUniqueId": "U1",
                "maintenanceOwner": "kopiur@kopiur.east.billing.nas",
                "scanCatalog": true,
                "probeOnly": false,
                "epochParameters": { "minDuration": "6h" },
                "catalogForeignPrefilterCluster": "east",
                "restampPolicy": "ownFormatsOnly",
                "maintenanceOwnerAliases": ["kopiur@kopiur-billing-nas"]
            }
        },
        "identity": {
            "username": "kopiur-bootstrap",
            "hostname": "billing",
            "sourcePath": ""
        },
        "repository": { "filesystem": { "path": "/repo" } },
        "targetRef": {
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "Repository",
            "name": "nas",
            "namespace": "billing"
        },
        "hookPlan": { "pre": [], "post": [] },
        "options": { "progressIntervalSecs": 5 },
        "cache": {},
        "throttle": { "uploadBytesPerSecond": 1024 }
    })
}

fn golden_cluster() -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "operation": {
            "bootstrapRepository": {
                "autoCreate": false,
                "createBlock": "specDisabled",
                "pinnedUniqueId": "U1",
                "maintenanceOwner": "kopiur@kopiur.east.clusterrepository.shared",
                "scanCatalog": true,
                "probeOnly": false,
                "epochParameters": { "minDuration": "6h" },
                "catalogForeignPrefilterCluster": "east",
                "restampPolicy": "ownFormatsOnly",
                "maintenanceOwnerAliases": ["kopiur@kopiur-clusterrepository-shared"]
            }
        },
        "identity": {
            "username": "kopiur-bootstrap",
            "hostname": "shared",
            "sourcePath": ""
        },
        "repository": { "filesystem": { "path": "/repo" } },
        "targetRef": {
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "ClusterRepository",
            "name": "shared",
            "namespace": "kopia-system"
        },
        "hookPlan": { "pre": [], "post": [] },
        "options": { "progressIntervalSecs": 5 },
        "cache": {},
        "throttle": { "uploadBytesPerSecond": 1024 }
    })
}
