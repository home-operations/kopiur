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

/// Suffix of the `Deployment`/`Service`/`ConfigMap` name.
const OBJECT_SUFFIX: &str = "-kopia-ui";
/// Suffix of the generated-auth `Secret` name.
const GENERATED_SECRET_SUFFIX: &str = "-kopia-ui-auth";
/// Suffix stem of the mirrored-credentials `Secret` names (`-{idx}` appended
/// past slot 0).
const MIRRORED_CREDS_SUFFIX: &str = "-kopia-ui-repo-creds";

/// The suffix of the `idx`-th mirrored-credentials `Secret`: slot 0 keeps the
/// exact pre-#416 single-mirror suffix, higher slots append `-{idx}`.
pub(super) fn mirrored_creds_suffix(idx: usize) -> String {
    match idx {
        0 => MIRRORED_CREDS_SUFFIX.to_string(),
        n => format!("{MIRRORED_CREDS_SUFFIX}-{n}"),
    }
}

/// Whether `instance`'s historic server names are still used verbatim: its
/// `Service` name `<instance>-kopia-ui` fits the 63-character DNS-label limit
/// (instances of at most 54 characters). Such a server works today, so NONE of
/// its object names may change — least of all the generated password Secret,
/// whose rename would mint a new password (#887).
fn historic_names_fit(instance: &str) -> bool {
    instance.len() + OBJECT_SUFFIX.len() <= 63
}

/// One server child name: `<instance><suffix>` verbatim when the server's
/// historic names fit ([`historic_names_fit`]); otherwise
/// [`kopiur_api::naming::bounded_name`] to 63 —
/// `<instance-head>-<short_hash(instance)><suffix>`, suffix preserved, stem
/// truncated, deterministic, and distinct for two long instances sharing a head.
/// The bounded branch only ever applies to a server that could not have worked
/// (its Service name was invalid), so it renames nothing in service.
pub(super) fn server_child_name(instance: &str, suffix: &str) -> String {
    if historic_names_fit(instance) {
        return format!("{instance}{suffix}");
    }
    // Every suffix is at least `-kopia-ui`, so an instance that does not fit
    // above always overflows 63 here and takes the bounded form.
    kopiur_api::naming::bounded_name(instance, suffix, 63)
}

/// The `Deployment`/`Service`/`ConfigMap` name for a repository's server:
/// `<instance>-kopia-ui`, bounded to 63 characters for a long instance (#887).
pub fn server_object_name(instance: &str) -> String {
    server_child_name(instance, OBJECT_SUFFIX)
}

/// The operator-owned `Secret` name for `Generate` auth:
/// `<instance>-kopia-ui-auth`, bounded like [`server_object_name`].
pub fn generated_secret_name(instance: &str) -> String {
    server_child_name(instance, GENERATED_SECRET_SUFFIX)
}

/// The names a server's objects had before #887, for an instance whose names
/// changed AND whose old objects could have been created — see
/// [`legacy_server_names`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyServerNames {
    /// The old `Deployment`/`ConfigMap` (and never-valid `Service`) name.
    pub object: String,
    /// The old generated-auth `Secret` name.
    pub generated_secret: String,
    /// The old mirrored-credentials `Secret` names, slot by slot.
    pub mirrored_creds: Vec<String>,
}

/// The pre-#887 names of `instance`'s server objects, when they differ from
/// today's and may exist: `Some` only for an instance of 55 to 63 characters.
///
/// There `<instance>-kopia-ui` (64–72 characters) was a valid Deployment and
/// ConfigMap name but never a valid Service name, so a Deployment could be
/// running with no Service in front of it; those objects are reaped under
/// these names. Past 63 characters the instance LABEL alone was invalid, so
/// nothing was ever created; at 54 or fewer nothing was renamed.
pub fn legacy_server_names(instance: &str) -> Option<LegacyServerNames> {
    if historic_names_fit(instance) || instance.len() > 63 {
        return None;
    }
    Some(LegacyServerNames {
        object: format!("{instance}{OBJECT_SUFFIX}"),
        generated_secret: format!("{instance}{GENERATED_SECRET_SUFFIX}"),
        mirrored_creds: (0..=kopiur_api::creds::MAX_CREDS_IDX)
            .map(|idx| format!("{instance}{}", mirrored_creds_suffix(idx)))
            .collect(),
    })
}

/// The selector labels shared by the Deployment, its pods, and the Service. These
/// must be identical across all three for the Service to route to the pods.
pub fn selector_labels(instance: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        (SERVER_NAME_LABEL.to_string(), SERVER_NAME_VALUE.to_string()),
        // Bounded (#887): identical to the instance up to 63 characters, and a
        // longer instance could never have had a Deployment, so the immutable
        // matchLabels of every live server are unchanged.
        (
            SERVER_INSTANCE_LABEL.to_string(),
            kopiur_api::naming::label_value(instance),
        ),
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
pub(crate) fn object_labels(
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
