use super::*;

use kube::core::Status;

fn owner(name: &str) -> OwnerReference {
    OwnerReference {
        api_version: "kopiur.home-operations.com/v1alpha1".into(),
        kind: "Snapshot".into(),
        name: name.into(),
        uid: "uid-123".into(),
        controller: Some(true),
        block_owner_deletion: Some(false),
    }
}

fn ctx() -> CredsContext<'static> {
    CredsContext {
        secret_names: &[],
        repo_kind: "ClusterRepository",
        repo_name: "shared",
        repo_secret_namespace: Some("kopiur-system"),
    }
}

mod password_key;
mod projected_copies;
mod projection_gate;
mod reap;
