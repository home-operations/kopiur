//! The server's fixed in-container layout (mount paths, files), object names,
//! and labels.

use std::collections::BTreeMap;

use crate::consts::{
    MANAGED_BY_LABEL, MANAGED_BY_VALUE, SERVER_COMPONENT_LABEL, SERVER_COMPONENT_VALUE,
    SERVER_INSTANCE_LABEL, SERVER_NAME_LABEL, SERVER_NAME_VALUE,
};

/// Mount path of the server work-spec ConfigMap.
pub const SERVER_SPEC_MOUNT: &str = "/etc/kopiur";
/// File name of the server work spec within the mount.
pub const SERVER_SPEC_FILE: &str = "server-spec.json";
/// Env var the mover `serve` entrypoint reads for the server-spec path. Single
/// source of truth lives in [`kopiur_mover::env`] so the controller↔mover env
/// contract can't drift.
pub const SERVER_SPEC_ENV: &str = kopiur_mover::env::SERVER_SPEC_PATH;
/// Writable kopia config dir (emptyDir) — distroless default `~/.config` is not writable.
pub const SERVER_CONFIG_DIR: &str = "/config";
/// kopia config file path inside [`SERVER_CONFIG_DIR`].
pub const SERVER_CONFIG_FILE: &str = "/config/repository.config";
/// Writable kopia cache dir (emptyDir).
pub const SERVER_CACHE_DIR: &str = "/cache";
/// kopia log dir, under [`SERVER_CACHE_DIR`] so it needs no volume of its own.
pub const SERVER_LOG_DIR: &str = "/cache/logs";

/// The `Deployment`/`Service`/`ConfigMap` name for a repository's server.
pub fn server_object_name(instance: &str) -> String {
    format!("{instance}-kopia-ui")
}

/// The operator-owned `Secret` name for `Generate` auth.
pub fn generated_secret_name(instance: &str) -> String {
    format!("{instance}-kopia-ui-auth")
}

/// The selector labels shared by the Deployment, its pods, and the Service. These
/// must be identical across all three for the Service to route to the pods.
pub fn selector_labels(instance: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        (SERVER_NAME_LABEL.to_string(), SERVER_NAME_VALUE.to_string()),
        (SERVER_INSTANCE_LABEL.to_string(), instance.to_string()),
        (
            SERVER_COMPONENT_LABEL.to_string(),
            SERVER_COMPONENT_VALUE.to_string(),
        ),
    ])
}

/// Full metadata labels: the selector labels, the `managed-by` label (so the
/// controller's label-scoped owned/child watches see these objects without
/// listing every Deployment/Service in the cluster), plus any back-reference
/// labels (used by `ClusterRepository` children, which have no ownerReference).
///
/// `managed-by` is added to the object metadata only — NOT to [`selector_labels`],
/// which the `Service` selector and `Deployment` matchLabels use for routing and
/// must stay stable.
pub(super) fn object_labels(
    instance: &str,
    extra: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut labels = selector_labels(instance);
    labels.insert(MANAGED_BY_LABEL.to_string(), MANAGED_BY_VALUE.to_string());
    for (k, v) in extra {
        labels.insert(k.clone(), v.clone());
    }
    labels
}
