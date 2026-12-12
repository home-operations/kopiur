//! Mover-shared VolSync mapping (restic + fork-kopia).
//!
//! Both VolSync movers carry the same field shapes under different prefixes
//! (`spec.restic` / `spec.kopia`). Each helper takes that prefix and records
//! exactly the notes either translator recorded before they were merged, so
//! the two translators cannot drift apart again.

use super::{Translation, map_access_modes};
use crate::volsync_types::Trigger;

/// The `customCA` Unmappable reason, for sources and destinations alike.
pub(crate) const CUSTOM_CA_REASON: &str =
    "set the kopiur Repository's backend tls.caBundleRef (S3; a ConfigMap) instead";

/// Map VolSync `copyMethod` and return the kopiur value to emit. ALWAYS an
/// explicit value — never left absent, which would instead pick up kopiur's
/// OWN copyMethod default (which can change independently of what the VolSync
/// source needs). `Snapshot`/`Clone` map 1:1; `Direct`, `None` and an absent
/// field all mean "read the live PVC" in VolSync, so they all translate to an
/// explicit `Direct`. An unknown value is Unmappable and also becomes `Direct`.
pub(crate) fn map_copy_method(
    t: &mut Translation,
    prefix: &str,
    raw: Option<&str>,
) -> &'static str {
    let field = format!("{prefix}.copyMethod");
    let method = match raw {
        Some("Snapshot") => "Snapshot",
        Some("Clone") => "Clone",
        Some("Direct" | "None") | None => "Direct",
        Some(other) => {
            t.unmappable(
                &field,
                &format!(
                    "unknown VolSync copyMethod {other:?}; set to an explicit copyMethod: Direct. \
                     Change it to Snapshot or Clone if this source needs CSI staging"
                ),
            );
            return "Direct";
        }
    };
    match raw {
        // Recognized explicit value — a plain field mapping.
        Some(_) => t.mapped(&field, "SnapshotPolicy.spec.copyMethod"),
        // Absent — VolSync's implicit live-read default, pinned explicitly so
        // the manifest is immune to kopiur's own copyMethod default changing.
        None => t.mapped(
            &format!("{field} (absent; VolSync default is a live read)"),
            "SnapshotPolicy.spec.copyMethod: Direct (set explicitly)",
        ),
    }
    method
}

/// Carry `volumeSnapshotClassName` onto the policy spec.
pub(crate) fn map_volume_snapshot_class(
    t: &mut Translation,
    prefix: &str,
    class: Option<&str>,
    policy_spec: &mut serde_json::Value,
) {
    if let Some(class) = class {
        policy_spec["volumeSnapshotClassName"] = serde_json::json!(class);
        t.mapped(
            &format!("{prefix}.volumeSnapshotClassName"),
            "SnapshotPolicy.spec.volumeSnapshotClassName",
        );
    }
}

/// Map retention counts, given as `(volsync key, value, kopiur key)` rows, onto
/// a `SnapshotPolicy.spec.retention` object; `None` when no row was set.
pub(crate) fn map_retention(
    t: &mut Translation,
    prefix: &str,
    rows: &[(&str, Option<u32>, &str)],
) -> Option<serde_json::Value> {
    let mut retention = serde_json::Map::new();
    for (vs, val, kopiur) in rows {
        if let Some(v) = val {
            retention.insert(kopiur.to_string(), serde_json::json!(v));
            t.mapped(
                &format!("{prefix}.retain.{vs}"),
                &format!("SnapshotPolicy.spec.retention.{kopiur}"),
            );
        }
    }
    (!retention.is_empty()).then_some(serde_json::Value::Object(retention))
}

/// The VolSync `MoverConfig` pod knobs kopiur's per-recipe `mover` can carry.
#[derive(Default, Clone, Copy)]
pub(crate) struct MoverPod<'a> {
    /// `moverResources` → `mover.resources`.
    pub resources: Option<&'a serde_json::Value>,
    /// `moverSecurityContext` (pod-level) → `mover.podSecurityContext`.
    pub security_context: Option<&'a serde_json::Value>,
    /// `moverAffinity` → `mover.affinity` (a whole value, like VolSync's).
    pub affinity: Option<&'a serde_json::Value>,
}

/// Carry `moverResources` / `moverSecurityContext` / `moverAffinity` into the
/// translated `target` kind's (`SnapshotPolicy` or `Restore`) `spec.mover`.
pub(crate) fn map_mover_pod(
    t: &mut Translation,
    prefix: &str,
    target: &str,
    pod: MoverPod<'_>,
    mover: &mut serde_json::Map<String, serde_json::Value>,
) {
    for (field, key, value) in [
        ("moverResources", "resources", pod.resources),
        (
            "moverSecurityContext",
            "podSecurityContext",
            pod.security_context,
        ),
        ("moverAffinity", "affinity", pod.affinity),
    ] {
        if let Some(value) = value {
            mover.insert(key.into(), value.clone());
            t.mapped(
                &format!("{prefix}.{field}"),
                &format!("{target}.spec.mover.{key}"),
            );
        }
    }
}

/// `moverPodLabels` has no per-recipe kopiur equivalent (`moverDefaults.podLabels`
/// is repository-wide).
pub(crate) fn note_mover_pod_labels(t: &mut Translation, prefix: &str, present: bool) {
    if present {
        t.unmappable(
            &format!("{prefix}.moverPodLabels"),
            "kopiur has no per-recipe mover pod labels; set them repository-wide on the \
             Repository's spec.moverDefaults.podLabels",
        );
    }
}

/// `moverServiceAccount` has no kopiur equivalent.
pub(crate) fn note_mover_service_account(t: &mut Translation, prefix: &str, present: bool) {
    if present {
        t.unmappable(
            &format!("{prefix}.moverServiceAccount"),
            "kopiur creates its own least-privilege mover ServiceAccount per namespace",
        );
    }
}

/// The source knobs both movers share that have no kopiur equivalent.
pub(crate) struct SharedKnobs<'a> {
    /// `customCA` is set.
    pub custom_ca: bool,
    /// `storageClassName`, if set.
    pub storage_class_name: Option<&'a str>,
    /// `accessModes` is set.
    pub access_modes: bool,
    /// `cacheAccessModes` is set.
    pub cache_access_modes: bool,
}

/// Record the [`SharedKnobs`] that are set as Unmappable, in a fixed order.
pub(crate) fn note_shared_unmappables(t: &mut Translation, prefix: &str, k: SharedKnobs<'_>) {
    if k.custom_ca {
        t.unmappable(&format!("{prefix}.customCA"), CUSTOM_CA_REASON);
    }
    if let Some(class) = k.storage_class_name {
        t.unmappable(
            &format!("{prefix}.storageClassName"),
            &format!(
                "kopiur stages Snapshot/Clone copies with the source PVC's StorageClass; \
                 there is no per-policy override (was {class:?})"
            ),
        );
    }
    if k.access_modes {
        t.unmappable(
            &format!("{prefix}.accessModes"),
            "kopiur derives staging access modes from the source PVC",
        );
    }
    if k.cache_access_modes {
        t.unmappable(
            &format!("{prefix}.cacheAccessModes"),
            "the kopiur mover cache has no access-mode setting",
        );
    }
}

/// Push the SnapshotPolicy, then a SnapshotSchedule for a cron trigger.
///
/// The two halves of a VolSync trigger map independently:
/// - `trigger.manual: <token>` → `SnapshotPolicy.spec.trigger.manual: <token>`
///   (kopiur's GitOps trigger: each new token value runs the policy once, the
///   same "change the value to request a run" contract VolSync's manual token
///   has). `onNoSources`/`concurrency` are emitted explicitly at kopiur's
///   defaults (`Defer`/`Wait`), so a later default change cannot alter a
///   migrated policy. A token kopiur's admission would refuse (empty, or over
///   the byte limit) is `Unmappable` and left out, so the emitted policy still
///   applies.
/// - `trigger.schedule: <cron>` → a `SnapshotSchedule` (unchanged).
///
/// VolSync rejects a trigger carrying both; were one to appear, both halves
/// are translated. An absent (or empty) trigger is noted, not emitted.
pub(crate) fn emit_policy_and_schedule(
    t: &mut Translation,
    name: &str,
    namespace: &str,
    trigger: Option<&Trigger>,
    mut policy_spec: serde_json::Value,
) {
    let (schedule, manual) = match trigger {
        Some(Trigger { schedule, manual }) => (schedule.as_deref(), manual.as_deref()),
        None => (None, None),
    };
    if let Some(token) = manual {
        map_manual_trigger(t, token, &mut policy_spec);
    }
    t.objects.push(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "SnapshotPolicy",
        "metadata": { "name": name, "namespace": namespace },
        "spec": policy_spec,
    }));
    match (schedule, manual) {
        (Some(cron), _) => {
            t.mapped(
                "spec.trigger.schedule",
                "SnapshotSchedule.spec.schedule.cron",
            );
            t.objects.push(serde_json::json!({
                "apiVersion": kopiur_api::consts::API_VERSION,
                "kind": "SnapshotSchedule",
                "metadata": { "name": name, "namespace": namespace },
                "spec": {
                    "policyRef": { "name": name },
                    "schedule": { "cron": cron }
                }
            }));
        }
        // Manual-only: the policy carries the trigger; no SnapshotSchedule.
        (None, Some(_)) => {}
        (None, None) => {
            t.ignored(
                "spec.trigger",
                "no trigger: no SnapshotSchedule emitted (run manually or add one later)",
            );
        }
    }
}

/// Map a VolSync manual token onto `policy_spec.trigger`, or record it
/// `Unmappable` when kopiur's admission would refuse it.
fn map_manual_trigger(t: &mut Translation, token: &str, policy_spec: &mut serde_json::Value) {
    const FIELD: &str = "spec.trigger.manual";
    match kopiur_api::validate::validate_trigger_token(token) {
        Ok(()) => {
            let spec = kopiur_api::snapshot_policy::TriggerSpec {
                manual: Some(token.to_string()),
                ..Default::default()
            };
            match serde_json::to_value(spec) {
                Ok(trigger) => {
                    policy_spec["trigger"] = trigger;
                    t.mapped(FIELD, "SnapshotPolicy.spec.trigger.manual");
                }
                // Unreachable for a plain struct of strings/enums, but never a
                // panic in a translator: report it and emit no trigger.
                Err(e) => t.unmappable(
                    FIELD,
                    &format!(
                        "could not build spec.trigger ({e}), so the policy is emitted without \
                         it. Fix: add spec.trigger.manual to the translated policy by hand"
                    ),
                ),
            }
        }
        // The validator's own reason already ends in its single `Fix:`
        // sentence; wrapping it in a second fix contradicted it (#871).
        Err(err) => {
            let reason = match &err {
                kopiur_api::ValidationError::InvalidFieldValue { reason, .. } => {
                    format!("the token {reason}")
                }
                other => other.to_string(),
            };
            t.unmappable(
                FIELD,
                &format!(
                    "kopiur's admission would refuse this token, so the policy is emitted \
                     without spec.trigger: {reason}"
                ),
            )
        }
    }
}

/// Build a `source.fromPolicy` object against `policy_name`, carrying
/// `restoreAsOf` → `asOf` and `previous` → `offset`.
pub(crate) fn map_from_policy(
    t: &mut Translation,
    prefix: &str,
    policy_name: &str,
    as_of: Option<&str>,
    previous: Option<i64>,
) -> serde_json::Value {
    let mut from_policy = serde_json::json!({ "name": policy_name });
    if let Some(as_of) = as_of {
        from_policy["asOf"] = serde_json::json!(as_of);
        t.mapped(
            &format!("{prefix}.restoreAsOf"),
            "Restore.spec.source.fromPolicy.asOf",
        );
    }
    if let Some(previous) = previous {
        from_policy["offset"] = serde_json::json!(previous);
        t.mapped(
            &format!("{prefix}.previous"),
            "Restore.spec.source.fromPolicy.offset",
        );
    }
    from_policy
}

/// The destination knobs that decide a Restore's target.
pub(crate) struct TargetKnobs<'a> {
    /// `destinationPVC`: restore into this existing PVC.
    pub destination_pvc: Option<&'a str>,
    /// `capacity`: provision a new `<name>-restored` PVC of this size.
    pub capacity: Option<&'a str>,
    /// `accessModes` for a provisioned PVC.
    pub access_modes: Option<&'a [String]>,
    /// `storageClassName` for a provisioned PVC.
    pub storage_class_name: Option<&'a str>,
}

/// Map a destination onto `Restore.spec.target`: an existing PVC wins (the
/// provisioning knobs are then Ignored), else a new PVC from `capacity`;
/// neither is an error naming the object.
pub(crate) fn map_restore_target(
    t: &mut Translation,
    prefix: &str,
    name: &str,
    namespace: &str,
    k: TargetKnobs<'_>,
) -> Result<serde_json::Value, String> {
    match (k.destination_pvc, k.capacity) {
        (Some(existing), _) => {
            t.mapped(
                &format!("{prefix}.destinationPVC"),
                "Restore.spec.target.pvcRef.name",
            );
            // Provisioning knobs are moot when restoring into an existing PVC.
            for (field, present) in [
                ("capacity", k.capacity.is_some()),
                ("accessModes", k.access_modes.is_some()),
                ("storageClassName", k.storage_class_name.is_some()),
            ] {
                if present {
                    t.ignored(
                        &format!("{prefix}.{field}"),
                        "destinationPVC wins; the restore writes into that existing PVC",
                    );
                }
            }
            Ok(serde_json::json!({ "pvcRef": { "name": existing } }))
        }
        (None, Some(capacity)) => {
            let mut pvc = serde_json::json!({
                "name": format!("{name}-restored"),
                "capacity": capacity,
            });
            t.mapped(
                &format!("{prefix}.capacity"),
                "Restore.spec.target.pvc.capacity",
            );
            if let Some(modes) = k.access_modes {
                map_access_modes(t, &mut pvc, &format!("{prefix}.accessModes"), modes);
            }
            if let Some(class) = k.storage_class_name {
                pvc["storageClassName"] = serde_json::json!(class);
                t.mapped(
                    &format!("{prefix}.storageClassName"),
                    "Restore.spec.target.pvc.storageClassName",
                );
            }
            Ok(serde_json::json!({ "pvc": pvc }))
        }
        (None, None) => Err(format!(
            "ReplicationDestination {namespace}/{name} has neither destinationPVC nor \
             capacity; set one so kopiur knows where to restore"
        )),
    }
}

/// kopia prefixes are literal strings; a missing trailing slash concatenates
/// the prefix with object names, so every prefix is normalized to the kopiur
/// convention `a/b/`. The fork's `entry.sh` appends one for S3 ("Added
/// trailing slash to S3 prefix for proper directory separation") — this MUST
/// match it, or adoption points at the wrong blobs. All-slash is no prefix.
pub(crate) fn prefixify(p: &str) -> Option<String> {
    let trimmed = p.trim_matches('/');
    (!trimmed.is_empty()).then(|| format!("{trimmed}/"))
}

/// Split `bucket[/path…]` into (bucket, [`prefixify`]d prefix).
pub(crate) fn split_bucket_path(rest: &str) -> (String, Option<String>) {
    match rest.split_once('/') {
        Some((b, p)) => (b.to_string(), prefixify(p)),
        None => (rest.trim_end_matches('/').to_string(), None),
    }
}
