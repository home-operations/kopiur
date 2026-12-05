//! Fork ReplicationDestination → Restore.

use super::cache::{ForkCache, map_mover_cache};
use super::identity::{FORK_DEFAULT_SOURCE_PATH, sanitize_hostname, sanitize_username};
use crate::translate::{
    CUSTOM_CA_REASON, MoverPod, TargetKnobs, Translation, map_from_policy, map_mover_pod,
    map_restore_target, note_mover_pod_labels, note_mover_service_account,
};
use crate::volsync_types::ReplicationDestinationSpec;

/// Translate one fork-kopia ReplicationDestination into a kopiur Restore.
/// Prefers a raw-identity source (`source.identity`, which needs
/// `spec.repository`) — the fork's `sourceIdentity` / explicit
/// `username`+`hostname` map directly. Without either, falls back to
/// `source.fromPolicy` against `policy_name` (the caller pairs it via the
/// shared Secret, exactly like the restic path).
pub fn translate_destination(
    name: &str,
    namespace: &str,
    spec: &ReplicationDestinationSpec,
    repository_ref: &serde_json::Value,
    policy_name: &str,
) -> Result<Translation, String> {
    let kopia = spec.kopia.as_ref().ok_or_else(|| {
        format!("ReplicationDestination {namespace}/{name} has no spec.kopia block")
    })?;
    let mut t = Translation::default();

    // --- pick the restore source form ---
    enum SourceForm {
        Identity {
            username: String,
            hostname: String,
            source_path: String,
        },
        FromPolicy,
    }
    let form = if let Some(si) = kopia
        .source_identity
        .as_ref()
        .filter(|si| si.source_name.as_deref().is_some_and(|n| !n.is_empty()))
    {
        let source_name = si.source_name.as_deref().expect("checked");
        let source_ns = si.source_namespace.as_deref().unwrap_or(namespace);
        let source_path = si
            .source_path_override
            .clone()
            .unwrap_or_else(|| FORK_DEFAULT_SOURCE_PATH.to_string());
        t.mapped(
            "spec.kopia.sourceIdentity",
            "Restore.spec.source.identity (fork-sanitized username/hostname + sourcePath)",
        );
        if si.source_pvc_name.is_some() {
            t.ignored(
                "spec.kopia.sourceIdentity.sourcePVCName",
                "only used by the fork to infer the path; kopiur sets sourcePath explicitly",
            );
        }
        SourceForm::Identity {
            username: sanitize_username(source_name),
            hostname: sanitize_hostname(source_ns, source_name),
            source_path,
        }
    } else {
        let user = kopia.username.as_deref().filter(|s| !s.is_empty());
        let host = kopia.hostname.as_deref().filter(|s| !s.is_empty());
        match (user, host) {
            (Some(u), Some(h)) => {
                t.mapped(
                    "spec.kopia.username/hostname",
                    "Restore.spec.source.identity (verbatim, as the fork used them)",
                );
                SourceForm::Identity {
                    username: u.to_string(),
                    hostname: h.to_string(),
                    source_path: FORK_DEFAULT_SOURCE_PATH.to_string(),
                }
            }
            (Some(_), None) | (None, Some(_)) => {
                t.unmappable(
                    "spec.kopia.username/hostname",
                    "the fork needs both username and hostname but only one is set; using \
                     fromPolicy instead",
                );
                SourceForm::FromPolicy
            }
            (None, None) => SourceForm::FromPolicy,
        }
    };

    let mut restore_spec = serde_json::json!({});
    match form {
        SourceForm::Identity {
            username,
            hostname,
            source_path,
        } => {
            let mut identity = serde_json::json!({
                "username": username,
                "hostname": hostname,
                "sourcePath": source_path,
            });
            if let Some(as_of) = &kopia.restore_as_of {
                identity["asOf"] = serde_json::json!(as_of);
                t.mapped(
                    "spec.kopia.restoreAsOf",
                    "Restore.spec.source.identity.asOf",
                );
            }
            if let Some(previous) = kopia.previous {
                identity["offset"] = serde_json::json!(previous);
                t.mapped("spec.kopia.previous", "Restore.spec.source.identity.offset");
            }
            // A raw-identity source REQUIRES spec.repository.
            restore_spec["repository"] = repository_ref.clone();
            restore_spec["source"] = serde_json::json!({ "identity": identity });
            // Fail-closed default for onMissingSnapshot: an explicit identity
            // restore should not silently no-op.
        }
        SourceForm::FromPolicy => {
            let from_policy = map_from_policy(
                &mut t,
                "spec.kopia",
                policy_name,
                kopia.restore_as_of.as_deref(),
                kopia.previous,
            );
            restore_spec["source"] = serde_json::json!({ "fromPolicy": from_policy });
            restore_spec["policy"] = serde_json::json!({ "onMissingSnapshot": "Continue" });
        }
    }

    // --- target (same shape as the restic path) ---
    let target = map_restore_target(
        &mut t,
        "spec.kopia",
        name,
        namespace,
        TargetKnobs {
            destination_pvc: kopia.destination_pvc.as_deref(),
            capacity: kopia.capacity.as_deref(),
            access_modes: kopia.access_modes.as_deref(),
            storage_class_name: kopia.storage_class_name.as_deref(),
        },
    )?;
    restore_spec["target"] = target;

    if let Some(enabled) = kopia.enable_file_deletion {
        restore_spec["options"] = serde_json::json!({ "enableFileDeletion": enabled });
        t.mapped(
            "spec.kopia.enableFileDeletion",
            "Restore.spec.options.enableFileDeletion",
        );
    }
    if let Some(shallow) = kopia.shallow {
        t.unmappable(
            "spec.kopia.shallow",
            &format!(
                "kopiur has no shallow restore (was {shallow}); pick the snapshot with \
                 asOf/offset or snapshotID instead"
            ),
        );
    }
    if let Some(method) = &kopia.copy_method {
        t.ignored(
            "spec.kopia.copyMethod",
            &format!(
                "kopiur restores write straight into the target PVC, so copyMethod \
                 ({method:?}) is not needed"
            ),
        );
    }

    // Destination mover cache knobs carry to the restore's mover.
    let cache = map_mover_cache(
        &mut t,
        "Restore",
        ForkCache {
            capacity: kopia.cache_capacity.as_deref(),
            storage_class: kopia.cache_storage_class_name.as_deref(),
            metadata_mb: kopia.metadata_cache_size_limit_mb,
            content_mb: kopia.content_cache_size_limit_mb,
        },
    );
    let mut mover = serde_json::Map::new();
    if !cache.is_empty() {
        mover.insert("cache".into(), serde_json::Value::Object(cache));
    }
    // VolSync `MoverConfig` on the destination → the Restore's own mover.
    map_mover_pod(
        &mut t,
        "spec.kopia",
        "Restore",
        MoverPod {
            resources: kopia.mover_resources.as_ref(),
            security_context: kopia.mover_security_context.as_ref(),
            affinity: kopia.mover_affinity.as_ref(),
        },
        &mut mover,
    );
    note_mover_service_account(&mut t, "spec.kopia", kopia.mover_service_account.is_some());
    note_mover_pod_labels(&mut t, "spec.kopia", kopia.mover_pod_labels.is_some());
    if !mover.is_empty() {
        restore_spec["mover"] = serde_json::Value::Object(mover);
    }
    if kopia.cleanup_cache_pvc.is_some() {
        t.ignored(
            "spec.kopia.cleanupCachePVC",
            "kopiur restore caches last one run (Ephemeral by default)",
        );
    }
    if kopia.custom_ca.is_some() {
        t.unmappable("spec.kopia.customCA", CUSTOM_CA_REASON);
    }
    if spec.trigger.is_some() {
        t.ignored(
            "spec.trigger",
            "a kopiur Restore runs once; create a new Restore each time you restore",
        );
    }

    t.objects.push(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Restore",
        "metadata": { "name": name, "namespace": namespace },
        "spec": restore_spec,
    }));
    Ok(t)
}
