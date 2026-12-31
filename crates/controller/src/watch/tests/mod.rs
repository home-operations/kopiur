use super::*;

// Formerly in scope via the flat `watch.rs`.
use k8s_openapi::api::core::v1::{ConfigMap, Namespace, Secret};
use kube::core::PartialObjectMeta;

use kopiur_api::backend::Backend;
use kopiur_api::common::{Encryption, PolicyRef, RepositoryKind, RepositoryRef};
use kopiur_api::{
    ClusterRepository, Repository, RepositoryReplication, Restore, Snapshot, SnapshotPolicy,
    SnapshotReplication,
};

use kopiur_api::backend::{BackendAuth, DirectBackend, FilesystemBackend, S3Backend};
use kopiur_api::common::{SecretKeyRef, SecretRef};
mod labeled_owner;
mod references;
mod replication_mappers;
mod restore_and_snapshot_mappers;

fn rref(kind: RepositoryKind, name: &str, ns: Option<&str>) -> RepositoryRef {
    RepositoryRef {
        kind,
        name: name.into(),
        namespace: ns.map(Into::into),
    }
}
