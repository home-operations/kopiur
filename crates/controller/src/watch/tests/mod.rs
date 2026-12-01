use super::*;
use kopiur_api::backend::{BackendAuth, FilesystemBackend, S3Backend};
use kopiur_api::common::{SecretKeyRef, SecretRef};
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
