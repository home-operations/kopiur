//! Fork ReplicationSource → SnapshotPolicy (+ SnapshotSchedule).

use super::cache::{ForkCache, map_mover_cache};
use super::identity::{FORK_DEFAULT_SOURCE_PATH, fork_identity};
use crate::translate::{
    SharedKnobs, Translation, emit_policy_and_schedule, map_copy_method, map_mover_pod,
    map_retention, map_volume_snapshot_class, note_mover_service_account, note_shared_unmappables,
};
use crate::volsync_types::ReplicationSourceSpec;

/// Translate one fork-kopia ReplicationSource into a SnapshotPolicy (+ optional
/// SnapshotSchedule), pinning the fork's snapshot identity so history continues
/// in the adopted repository. `repository_ref` is the kopiur repository the
/// policy points at.
pub fn translate_source(
    name: &str,
    namespace: &str,
    spec: &ReplicationSourceSpec,
    repository_ref: &serde_json::Value,
) -> Result<Translation, String> {
    let kopia = spec
        .kopia
        .as_ref()
        .ok_or_else(|| format!("ReplicationSource {namespace}/{name} has no spec.kopia block"))?;
    let mut t = Translation::default();

    let source_pvc = spec.source_pvc.clone().ok_or_else(|| {
        format!("ReplicationSource {namespace}/{name} has no spec.sourcePVC; nothing to back up")
    })?;
    t.mapped("spec.sourcePVC", "SnapshotPolicy.spec.sources[0].pvc.name");

    // --- identity continuity (the load-bearing part of kopia adoption) ---
    let (username, hostname) = fork_identity(
        name,
        namespace,
        kopia.username.as_deref(),
        kopia.hostname.as_deref(),
    );
    if kopia.username.as_deref().is_some_and(|u| !u.is_empty()) {
        t.mapped(
            "spec.kopia.username",
            "SnapshotPolicy.spec.identity.username (verbatim, as the fork used it)",
        );
    }
    if kopia.hostname.as_deref().is_some_and(|h| !h.is_empty()) {
        t.mapped(
            "spec.kopia.hostname",
            "SnapshotPolicy.spec.identity.hostname (verbatim, as the fork used it)",
        );
    }
    let source_path = kopia
        .source_path_override
        .clone()
        .unwrap_or_else(|| FORK_DEFAULT_SOURCE_PATH.to_string());
    if kopia.source_path_override.is_some() {
        t.mapped(
            "spec.kopia.sourcePathOverride",
            "SnapshotPolicy.spec.sources[0].sourcePathOverride",
        );
    }
    t.mapped(
        "(fork snapshot identity)",
        &format!(
            "SnapshotPolicy.spec.identity + sources[0].sourcePathOverride set to \
             {username}@{hostname}:{source_path}, so the existing snapshot history continues"
        ),
    );

    let mut policy_spec = serde_json::json!({
        "repository": repository_ref,
        "identity": { "username": username, "hostname": hostname },
        "sources": [ { "pvc": { "name": source_pvc }, "sourcePathOverride": source_path } ],
    });

    const P: &str = "spec.kopia";
    let method = map_copy_method(&mut t, P, kopia.copy_method.as_deref());
    policy_spec["copyMethod"] = serde_json::json!(method);
    map_volume_snapshot_class(
        &mut t,
        P,
        kopia.volume_snapshot_class_name.as_deref(),
        &mut policy_spec,
    );

    // Retention: the fork's counts are already kopia GFS semantics.
    if let Some(retain) = &kopia.retain
        && let Some(retention) = map_retention(
            &mut t,
            P,
            &[
                ("latest", retain.latest, "keepLatest"),
                ("hourly", retain.hourly, "keepHourly"),
                ("daily", retain.daily, "keepDaily"),
                ("weekly", retain.weekly, "keepWeekly"),
                ("monthly", retain.monthly, "keepMonthly"),
                ("yearly", retain.yearly, "keepAnnual"),
            ],
        )
    {
        policy_spec["retention"] = retention;
    }

    if let Some(compression) = &kopia.compression {
        policy_spec["compression"] = serde_json::json!({ "compressor": compression });
        t.mapped(
            "spec.kopia.compression",
            "SnapshotPolicy.spec.compression.compressor",
        );
    }
    if let Some(parallel) = kopia.parallelism {
        // The fork passes `kopia snapshot create --parallel=N` — kopia's
        // file-read parallelism, i.e. the upload policy's maxParallelFileReads.
        policy_spec["upload"] = serde_json::json!({ "maxParallelFileReads": parallel });
        t.mapped(
            "spec.kopia.parallelism",
            "SnapshotPolicy.spec.upload.maxParallelFileReads",
        );
    }
    if let Some(args) = &kopia.additional_args
        && !args.is_empty()
    {
        // #708: the webhook refuses an escape-hatch flag Kopiur models, owns or
        // forbids, so emitting one would only fail at `kubectl apply`. Refuse the
        // list up front with kopia-flag-table reasons instead.
        let refused = kopiur_api::kopia_flags::check_extra_args(
            kopiur_api::kopia_flags::KopiaCommand::PolicySet,
            args,
        );
        if refused.is_empty() {
            policy_spec["extraArgs"] = serde_json::json!(args);
            t.mapped("spec.kopia.additionalArgs", "SnapshotPolicy.spec.extraArgs");
        } else {
            let why: Vec<String> = refused.into_iter().map(|v| v.message).collect();
            t.unmappable(
                "spec.kopia.additionalArgs",
                &format!(
                    "dropped: kopiur refuses some of these kopia flags, so the list was not \
                     copied to SnapshotPolicy.spec.extraArgs: {}. Re-add the accepted ones by \
                     hand.",
                    why.join("; ")
                ),
            );
        }
    }

    // Mover knobs.
    let mut mover = serde_json::Map::new();
    let cache = map_mover_cache(
        &mut t,
        "SnapshotPolicy",
        ForkCache {
            capacity: kopia.cache_capacity.as_deref(),
            storage_class: kopia.cache_storage_class_name.as_deref(),
            metadata_mb: kopia.metadata_cache_size_limit_mb,
            content_mb: kopia.content_cache_size_limit_mb,
        },
    );
    if !cache.is_empty() {
        mover.insert("cache".into(), serde_json::Value::Object(cache));
    }
    map_mover_pod(
        &mut t,
        P,
        kopia.mover_resources.as_ref(),
        kopia.mover_security_context.as_ref(),
        &mut mover,
    );
    if !mover.is_empty() {
        policy_spec["mover"] = serde_json::Value::Object(mover);
    }

    // No kopiur equivalent / deliberately not carried.
    if let Some(actions) = &kopia.actions {
        for (field, present) in [
            ("beforeSnapshot", actions.before_snapshot.is_some()),
            ("afterSnapshot", actions.after_snapshot.is_some()),
        ] {
            if present {
                t.unmappable(
                    &format!("spec.kopia.actions.{field}"),
                    "the fork runs this in its mover pod; kopiur hooks (SnapshotPolicy.spec.hooks) \
                     run in the workload pod or as a Job, so rewrite it by hand",
                );
            }
        }
    }
    if kopia.policy_config.is_some() {
        t.unmappable(
            "spec.kopia.policyConfig",
            "kopiur has no raw policy-file passthrough; move the file's settings into \
             SnapshotPolicy fields (retention, compression, files, upload, extraArgs)",
        );
    }
    note_mover_service_account(&mut t, P, kopia.mover_service_account.is_some());
    if kopia.mover_pod_labels.is_some() {
        t.unmappable(
            "spec.kopia.moverPodLabels",
            "kopiur has no per-policy mover pod labels",
        );
    }
    if kopia.mover_affinity.is_some() {
        t.unmappable(
            "spec.kopia.moverAffinity",
            "set mover affinity on the Repository's spec.moverDefaults instead (it is \
             repository-wide)",
        );
    }
    if kopia.mover_volumes.is_some() {
        t.ignored(
            "spec.kopia.moverVolumes",
            "kopiur movers mount only source, cache, and repository volumes; a filesystem:// \
             repository PVC is carried into Repository.spec.backend.filesystem.volume",
        );
    }
    note_shared_unmappables(
        &mut t,
        P,
        SharedKnobs {
            custom_ca: kopia.custom_ca.is_some(),
            storage_class_name: kopia.storage_class_name.as_deref(),
            access_modes: kopia.access_modes.is_some(),
            cache_access_modes: kopia.cache_access_modes.is_some(),
        },
    );
    if kopia.cleanup_cache_pvc.is_some() {
        t.ignored(
            "spec.kopia.cleanupCachePVC",
            "use mover.cache.mode instead (Ephemeral by default, or Persistent for a warm \
             cache)",
        );
    }

    emit_policy_and_schedule(&mut t, name, namespace, spec.trigger.as_ref(), policy_spec);

    Ok(t)
}
