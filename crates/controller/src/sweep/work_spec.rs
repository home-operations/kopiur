//! Orphaned mover work-spec ConfigMaps (#224): the kernel and the deletes.

use std::collections::HashSet;

use k8s_openapi::api::core::v1::ConfigMap;
use kube::{Api, ResourceExt};

use kopiur_mover::bootstrap::RESULT_CONFIGMAP_KEY;

use super::delete::{DeleteOutcome, delete_with_preconditions};
use crate::consts::{MANAGED_BY_LABEL, MANAGED_BY_VALUE};
use crate::jobs::WORK_SPEC_FILE;

/// Select the orphaned work-spec ConfigMaps out of `cms` (see the module doc
/// for the guard set). `live_jobs` is the `(namespace, name)` set of every
/// kopiur-managed Job; `now_unix` is the injected decision clock (unix seconds)
/// so the kernel unit-tests without a wall clock, mirroring
/// [`crate::io::classify_wedged_pods`].
pub fn sweep_candidates<'a>(
    cms: &'a [ConfigMap],
    live_jobs: &HashSet<(String, String)>,
    min_age_secs: i64,
    now_unix: i64,
) -> Vec<&'a ConfigMap> {
    cms.iter()
        .filter(|cm| {
            let managed = cm.metadata.labels.as_ref().is_some_and(|l| {
                l.get(MANAGED_BY_LABEL).map(String::as_str) == Some(MANAGED_BY_VALUE)
            });
            let Some(data) = cm.data.as_ref() else {
                return false;
            };
            let is_work_spec =
                data.contains_key(WORK_SPEC_FILE) && !data.contains_key(RESULT_CONFIGMAP_KEY);
            let key = (cm.namespace().unwrap_or_default(), cm.name_any());
            let age_secs = cm
                .metadata
                .creation_timestamp
                .as_ref()
                .map(|t| now_unix - t.0.as_second())
                // No creationTimestamp (only possible for hand-built test
                // objects; the apiserver always stamps one) → treat as brand
                // new, never eligible.
                .unwrap_or(0);
            managed && is_work_spec && !live_jobs.contains(&key) && age_secs >= min_age_secs
        })
        .collect()
}

/// Delete the classified work-spec ConfigMap orphans; returns the count
/// deleted. Per-item failures warn and skip (degrade, don't crash).
pub(super) async fn delete_cm_victims(client: &kube::Client, victims: Vec<&ConfigMap>) -> usize {
    let mut deleted = 0;
    for cm in victims {
        let ns = cm.namespace().unwrap_or_default();
        let name = cm.name_any();
        let api: Api<ConfigMap> = Api::namespaced(client.clone(), &ns);
        match delete_with_preconditions(&api, &name, cm.uid(), cm.resource_version()).await {
            Ok(DeleteOutcome::Deleted) => deleted += 1,
            Ok(DeleteOutcome::Spared) => {}
            // ConfigMap delete is an unconditional chart grant; a 403 here
            // means a hand-trimmed Role — surface it like any other failure.
            Ok(DeleteOutcome::Forbidden) => {
                tracing::warn!(configmap = %name, namespace = %ns,
                    "orphaned work-spec ConfigMap delete forbidden (skipped)");
            }
            Err(e) => {
                tracing::warn!(configmap = %name, namespace = %ns, error = %e,
                    "orphaned work-spec ConfigMap delete failed (skipped)");
            }
        }
    }
    deleted
}
