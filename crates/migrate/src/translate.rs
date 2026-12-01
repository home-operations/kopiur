//! Pure VolSync→kopiur translation. Every VolSync field the translator reads
//! lands in an explicit [`Disposition`] — `Mapped`, `Unmappable`, or `Ignored`
//! with a reason — so nothing is ever silently dropped. CONFIG ONLY: a restic
//! repository is not a kopia repository; no data moves.

use serde::Serialize;

use super::volsync_types::{ReplicationDestinationSpec, ReplicationSourceSpec};

/// What happened to one VolSync field. Closed enum.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", tag = "disposition")]
pub enum Disposition {
    /// Translated into the kopiur object(s); `to` names the kopiur field.
    Mapped {
        /// The kopiur destination field.
        to: String,
    },
    /// Has NO kopiur equivalent; carries the why.
    Unmappable {
        /// Why there is no equivalent, and what to do instead.
        reason: String,
    },
    /// Deliberately not carried over; carries the why.
    Ignored {
        /// Why it is not needed in kopiur.
        reason: String,
    },
}

/// One accounting line: `field` (VolSync path) → what happened.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldNote {
    /// The VolSync field path.
    pub field: String,
    /// Its disposition.
    #[serde(flatten)]
    pub disposition: Disposition,
}

/// Translation result for one VolSync object.
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Translation {
    /// The kopiur manifests (plain JSON values; rendered as YAML docs).
    pub objects: Vec<serde_json::Value>,
    /// Per-field accounting — review this before applying.
    pub notes: Vec<FieldNote>,
    /// True when any field was `Unmappable` (drives `--strict`).
    pub has_unmappable: bool,
}

impl Translation {
    pub(super) fn mapped(&mut self, field: &str, to: &str) {
        self.notes.push(FieldNote {
            field: field.into(),
            disposition: Disposition::Mapped { to: to.into() },
        });
    }
    pub(super) fn unmappable(&mut self, field: &str, reason: &str) {
        self.has_unmappable = true;
        self.notes.push(FieldNote {
            field: field.into(),
            disposition: Disposition::Unmappable {
                reason: reason.into(),
            },
        });
    }
    pub(super) fn ignored(&mut self, field: &str, reason: &str) {
        self.notes.push(FieldNote {
            field: field.into(),
            disposition: Disposition::Ignored {
                reason: reason.into(),
            },
        });
    }
}

/// Map a VolSync `accessModes` list onto `target.pvc.accessModes`, refusing any
/// non-canonical mode up front: kopiur's CRD schema is a closed enum
/// ([`kopiur_api::common::PvcAccessMode`]), so passing a bogus value through would
/// only fail later, at `kubectl apply`. A refused list is recorded `Unmappable`
/// (drives `--strict`) and the emitted Restore omits `accessModes` entirely — the
/// created PVC then defaults to `ReadWriteOnce`.
pub(crate) fn map_access_modes(
    t: &mut Translation,
    pvc: &mut serde_json::Value,
    field: &str,
    modes: &[String],
) {
    let bad: Vec<&str> = modes
        .iter()
        .filter(|m| kopiur_api::common::PvcAccessMode::parse(m).is_none())
        .map(String::as_str)
        .collect();
    if bad.is_empty() {
        pvc["accessModes"] = serde_json::json!(modes);
        t.mapped(field, "Restore.spec.target.pvc.accessModes");
    } else {
        t.unmappable(
            field,
            &format!(
                "{bad:?} is not a Kubernetes access mode (valid: {}), so accessModes was \
                 dropped and the new PVC defaults to ReadWriteOnce. Fix the VolSync value \
                 and re-run, or set target.pvc.accessModes by hand.",
                kopiur_api::common::PvcAccessMode::CANONICAL.join(", ")
            ),
        );
    }
}

/// Translate one restic ReplicationSource into a SnapshotPolicy (+ optional
/// SnapshotSchedule). `repository_ref` is the kopiur repository the policy
/// should point at (an existing one via `--repository`, or the one
/// `--resolve-secrets`/`--emit-repository` emits).
pub fn translate_source(
    name: &str,
    namespace: &str,
    spec: &ReplicationSourceSpec,
    repository_ref: &serde_json::Value,
) -> Result<Translation, String> {
    let restic = spec
        .restic
        .as_ref()
        .ok_or_else(|| format!("ReplicationSource {namespace}/{name} has no spec.restic block (non-restic mover); only restic sources are supported here"))?;
    let mut t = Translation::default();

    // --- SnapshotPolicy ---
    let source_pvc = spec.source_pvc.clone().ok_or_else(|| {
        format!("ReplicationSource {namespace}/{name} has no spec.sourcePVC; nothing to back up")
    })?;
    t.mapped("spec.sourcePVC", "SnapshotPolicy.spec.sources[0].pvc.name");

    let mut policy_spec = serde_json::json!({
        "repository": repository_ref,
        "sources": [ { "pvc": { "name": source_pvc } } ],
    });

    // copyMethod: ALWAYS emit an explicit value in the translated output — never leave
    // it absent, which would instead pick up kopiur's OWN copyMethod default (which can
    // change independently of what this VolSync source actually needs; it defaults to
    // `Snapshot` as of this release). VolSync `Snapshot`/`Clone` map 1:1; VolSync
    // `Direct`, `None`, and an absent field all mean "read the live PVC" in VolSync, so
    // they all translate to an explicit kopiur `Direct` — preserving the exact
    // VolSync-era behavior regardless of kopiur's current default.
    let raw_copy_method = restic.copy_method.as_deref();
    let kopiur_method = match raw_copy_method {
        Some("Snapshot") => "Snapshot",
        Some("Clone") => "Clone",
        Some("Direct") | Some("None") | None => "Direct",
        Some(other) => {
            t.unmappable(
                "spec.restic.copyMethod",
                &format!(
                    "unknown VolSync copyMethod {other:?}; set to an explicit copyMethod: Direct. \
                     Change it to Snapshot or Clone if this source needs CSI staging"
                ),
            );
            "Direct"
        }
    };
    policy_spec["copyMethod"] = serde_json::json!(kopiur_method);
    match raw_copy_method {
        // Recognized explicit value — a plain field mapping.
        Some("Snapshot") | Some("Clone") | Some("Direct") | Some("None") => {
            t.mapped("spec.restic.copyMethod", "SnapshotPolicy.spec.copyMethod");
        }
        // Absent — VolSync's implicit live-read default, pinned explicitly so the
        // translated manifest is immune to kopiur's own copyMethod default changing.
        None => {
            t.mapped(
                "spec.restic.copyMethod (absent; VolSync default is a live read)",
                "SnapshotPolicy.spec.copyMethod: Direct (set explicitly)",
            );
        }
        // Unknown value — already recorded as Unmappable above.
        Some(_) => {}
    }
    if let Some(class) = &restic.volume_snapshot_class_name {
        policy_spec["volumeSnapshotClassName"] = serde_json::json!(class);
        t.mapped(
            "spec.restic.volumeSnapshotClassName",
            "SnapshotPolicy.spec.volumeSnapshotClassName",
        );
    }

    // Retention: restic forget → kopiur GFS. `last` IS keepLatest; `within`
    // has no kopia equivalent.
    if let Some(retain) = &restic.retain {
        let mut retention = serde_json::Map::new();
        let mut map = |t: &mut Translation, vs: &str, val: Option<u32>, kopiur: &str| {
            if let Some(v) = val {
                retention.insert(kopiur.to_string(), serde_json::json!(v));
                t.mapped(
                    &format!("spec.restic.retain.{vs}"),
                    &format!("SnapshotPolicy.spec.retention.{kopiur}"),
                );
            }
        };
        map(&mut t, "last", retain.last, "keepLatest");
        map(&mut t, "hourly", retain.hourly, "keepHourly");
        map(&mut t, "daily", retain.daily, "keepDaily");
        map(&mut t, "weekly", retain.weekly, "keepWeekly");
        map(&mut t, "monthly", retain.monthly, "keepMonthly");
        map(&mut t, "yearly", retain.yearly, "keepAnnual");
        if let Some(within) = &retain.within {
            t.unmappable(
                "spec.restic.retain.within",
                &format!(
                    "kopia has no keep-within ({within:?}); use keepHourly/keepDaily counts that \
                     cover the same window"
                ),
            );
        }
        if !retention.is_empty() {
            policy_spec["retention"] = serde_json::Value::Object(retention);
        }
    }

    // Mover knobs.
    let mut mover = serde_json::Map::new();
    if let Some(cap) = &restic.cache_capacity {
        mover.entry("cache").or_insert(serde_json::json!({}))["capacity"] = serde_json::json!(cap);
        t.mapped(
            "spec.restic.cacheCapacity",
            "SnapshotPolicy.spec.mover.cache.capacity",
        );
    }
    if let Some(class) = &restic.cache_storage_class_name {
        mover.entry("cache").or_insert(serde_json::json!({}))["storageClassName"] =
            serde_json::json!(class);
        t.mapped(
            "spec.restic.cacheStorageClassName",
            "SnapshotPolicy.spec.mover.cache.storageClassName",
        );
    }
    if let Some(resources) = &restic.mover_resources {
        mover.insert("resources".into(), resources.clone());
        t.mapped(
            "spec.restic.moverResources",
            "SnapshotPolicy.spec.mover.resources",
        );
    }
    if let Some(sc) = &restic.mover_security_context {
        mover.insert("podSecurityContext".into(), sc.clone());
        t.mapped(
            "spec.restic.moverSecurityContext",
            "SnapshotPolicy.spec.mover.podSecurityContext",
        );
    }
    if !mover.is_empty() {
        policy_spec["mover"] = serde_json::Value::Object(mover);
    }

    // Deliberately not carried.
    if restic.prune_interval_days.is_some() {
        t.ignored(
            "spec.restic.pruneIntervalDays",
            "kopiur runs maintenance per repository (quick every 6h, full daily); tune the \
             Repository's spec.maintenance instead",
        );
    }
    if restic.unlock.is_some() {
        t.ignored(
            "spec.restic.unlock",
            "kopia has no restic-style repo lock to clear",
        );
    }
    if restic.mover_service_account.is_some() {
        t.unmappable(
            "spec.restic.moverServiceAccount",
            "kopiur creates its own least-privilege mover ServiceAccount per namespace",
        );
    }
    if restic.custom_ca.is_some() {
        t.unmappable(
            "spec.restic.customCA",
            "set the kopiur Repository's backend tls.caBundleRef (S3) instead",
        );
    }
    if let Some(class) = &restic.storage_class_name {
        t.unmappable(
            "spec.restic.storageClassName",
            &format!(
                "kopiur stages Snapshot/Clone copies with the source PVC's StorageClass; \
                 there is no per-policy override (was {class:?})"
            ),
        );
    }
    if restic.access_modes.is_some() {
        t.unmappable(
            "spec.restic.accessModes",
            "kopiur derives staging access modes from the source PVC",
        );
    }
    if restic.cache_access_modes.is_some() {
        t.unmappable(
            "spec.restic.cacheAccessModes",
            "the kopiur mover cache has no access-mode setting",
        );
    }

    t.objects.push(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "SnapshotPolicy",
        "metadata": { "name": name, "namespace": namespace },
        "spec": policy_spec,
    }));

    // --- SnapshotSchedule (cron trigger only) ---
    match spec.trigger.as_ref() {
        Some(trigger) if trigger.schedule.is_some() => {
            let cron = trigger.schedule.clone().expect("checked");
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
        Some(trigger) if trigger.manual.is_some() => {
            t.ignored(
                "spec.trigger.manual",
                "manual triggers map to `kubectl kopiur snapshot now --policy <name>`; \
                 no SnapshotSchedule emitted",
            );
        }
        _ => {
            t.ignored(
                "spec.trigger",
                "no trigger: no SnapshotSchedule emitted (run manually or add one later)",
            );
        }
    }

    Ok(t)
}

/// Translate one restic ReplicationDestination into a kopiur Restore
/// (deploy-or-restore: `source.fromPolicy` + `onMissingSnapshot: Continue`).
/// `policy_name` is the translated SnapshotPolicy the restore resolves through.
pub fn translate_destination(
    name: &str,
    namespace: &str,
    spec: &ReplicationDestinationSpec,
    policy_name: &str,
) -> Result<Translation, String> {
    let restic = spec.restic.as_ref().ok_or_else(|| {
        format!("ReplicationDestination {namespace}/{name} has no spec.restic block")
    })?;
    let mut t = Translation::default();

    let mut source = serde_json::json!({ "fromPolicy": { "name": policy_name } });
    if let Some(as_of) = &restic.restore_as_of {
        source["fromPolicy"]["asOf"] = serde_json::json!(as_of);
        t.mapped(
            "spec.restic.restoreAsOf",
            "Restore.spec.source.fromPolicy.asOf",
        );
    }
    if let Some(previous) = restic.previous {
        source["fromPolicy"]["offset"] = serde_json::json!(previous);
        t.mapped(
            "spec.restic.previous",
            "Restore.spec.source.fromPolicy.offset",
        );
    }

    let target = match (&restic.destination_pvc, &restic.capacity) {
        (Some(existing), _) => {
            t.mapped(
                "spec.restic.destinationPVC",
                "Restore.spec.target.pvcRef.name",
            );
            // Provisioning knobs are moot when restoring into an existing PVC.
            for (field, present) in [
                ("capacity", restic.capacity.is_some()),
                ("accessModes", restic.access_modes.is_some()),
                ("storageClassName", restic.storage_class_name.is_some()),
            ] {
                if present {
                    t.ignored(
                        &format!("spec.restic.{field}"),
                        "destinationPVC wins; the restore writes into that existing PVC",
                    );
                }
            }
            serde_json::json!({ "pvcRef": { "name": existing } })
        }
        (None, Some(capacity)) => {
            let mut pvc = serde_json::json!({
                "name": format!("{name}-restored"),
                "capacity": capacity,
            });
            t.mapped("spec.restic.capacity", "Restore.spec.target.pvc.capacity");
            if let Some(modes) = &restic.access_modes {
                map_access_modes(&mut t, &mut pvc, "spec.restic.accessModes", modes);
            }
            if let Some(class) = &restic.storage_class_name {
                pvc["storageClassName"] = serde_json::json!(class);
                t.mapped(
                    "spec.restic.storageClassName",
                    "Restore.spec.target.pvc.storageClassName",
                );
            }
            serde_json::json!({ "pvc": pvc })
        }
        (None, None) => {
            return Err(format!(
                "ReplicationDestination {namespace}/{name} has neither destinationPVC nor \
                 capacity; set one so kopiur knows where to restore"
            ));
        }
    };

    if let Some(method) = &restic.copy_method {
        t.ignored(
            "spec.restic.copyMethod",
            &format!(
                "kopiur restores write straight into the target PVC, so copyMethod \
                 ({method:?}) is not needed"
            ),
        );
    }
    // restic --delete ⇒ exact-mirror restore.
    let options = restic.enable_file_deletion.map(|enabled| {
        t.mapped(
            "spec.restic.enableFileDeletion",
            "Restore.spec.options.enableFileDeletion",
        );
        serde_json::json!({ "enableFileDeletion": enabled })
    });
    if spec.trigger.is_some() {
        t.ignored(
            "spec.trigger",
            "a kopiur Restore runs once; create a new Restore each time you restore",
        );
    }

    let mut restore_spec = serde_json::json!({
        "source": source,
        "target": target,
        "policy": { "onMissingSnapshot": "Continue" }
    });
    if let Some(options) = options {
        restore_spec["options"] = options;
    }
    t.objects.push(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Restore",
        "metadata": { "name": name, "namespace": namespace },
        "spec": restore_spec,
    }));
    Ok(t)
}

/// The placeholder a `--resolve-secrets` password Secret carries. A restic
/// password CANNOT initialize a kopia repository's encryption — the user must
/// choose a NEW kopia password; `--apply` refuses to create this value.
pub const PASSWORD_PLACEHOLDER: &str = "REPLACE_ME-choose-a-new-kopia-password";

/// Which backend a `RESTIC_REPOSITORY` URL maps to. Closed enum — the
/// credential carry-over below `match`es it exhaustively.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendScheme {
    /// `s3:…`
    S3,
    /// `b2:bucket[:prefix]`
    B2,
    /// `azure:container[:path]`
    Azure,
    /// `gs:bucket[:path]`
    Gcs,
    /// A local/absolute path.
    Filesystem,
}

/// Parse a `RESTIC_REPOSITORY` URL into a kopiur Backend JSON + its scheme.
/// Supported: `s3:`/`b2:`/`azure:`/`gs:`/local paths; anything else is an
/// error naming the scheme. kopia prefixes are LITERAL strings — the kopiur
/// convention is a trailing slash, normalized here for every scheme.
pub fn backend_from_restic_repository(
    url: &str,
    creds_secret: &str,
) -> Result<(serde_json::Value, BackendScheme), String> {
    let prefixify = |p: &str| -> Option<String> {
        let trimmed = p.trim_matches('/');
        (!trimmed.is_empty()).then(|| format!("{trimmed}/"))
    };
    if let Some(rest) = url.strip_prefix("s3:") {
        // Forms: s3:https://endpoint/bucket/prefix… or s3:s3.amazonaws.com/bucket/prefix…
        let (endpoint, path) = if let Some(stripped) = rest
            .strip_prefix("https://")
            .or_else(|| rest.strip_prefix("http://"))
        {
            let insecure = rest.starts_with("http://");
            let (host, path) = stripped.split_once('/').ok_or_else(|| {
                format!("RESTIC_REPOSITORY {url:?}: no bucket after the endpoint")
            })?;
            ((host.to_string(), insecure), path)
        } else {
            let (host, path) = rest.split_once('/').ok_or_else(|| {
                format!("RESTIC_REPOSITORY {url:?}: no bucket after the endpoint")
            })?;
            ((host.to_string(), false), path)
        };
        let (bucket, prefix) = match path.split_once('/') {
            Some((b, p)) => (b.to_string(), prefixify(p)),
            None => (path.trim_end_matches('/').to_string(), None),
        };
        let mut s3 = serde_json::json!({
            "bucket": bucket,
            "endpoint": endpoint.0,
            "auth": { "secretRef": { "name": creds_secret } }
        });
        if let Some(p) = prefix {
            s3["prefix"] = serde_json::json!(p);
        }
        if endpoint.1 {
            s3["tls"] = serde_json::json!({ "disableTls": true });
        }
        Ok((serde_json::json!({ "s3": s3 }), BackendScheme::S3))
    } else if let Some(rest) = url.strip_prefix("b2:") {
        let (bucket, prefix) = match rest.split_once(':') {
            Some((b, p)) => (b.to_string(), prefixify(p)),
            None => (rest.to_string(), None),
        };
        let mut b2 = serde_json::json!({
            "bucket": bucket,
            "auth": { "secretRef": { "name": creds_secret } }
        });
        if let Some(p) = prefix {
            b2["prefix"] = serde_json::json!(p);
        }
        Ok((serde_json::json!({ "b2": b2 }), BackendScheme::B2))
    } else if let Some(rest) = url.strip_prefix("azure:") {
        let (container, prefix) = match rest.split_once(':') {
            Some((c, p)) => (c.to_string(), prefixify(p)),
            None => (rest.to_string(), None),
        };
        let mut azure = serde_json::json!({
            "container": container,
            "auth": { "secretRef": { "name": creds_secret } }
        });
        if let Some(p) = prefix {
            azure["prefix"] = serde_json::json!(p);
        }
        Ok((serde_json::json!({ "azure": azure }), BackendScheme::Azure))
    } else if let Some(rest) = url.strip_prefix("gs:") {
        let (bucket, prefix) = match rest.split_once(':') {
            Some((b, p)) => (b.to_string(), prefixify(p)),
            None => (rest.trim_end_matches('/').to_string(), None),
        };
        let mut gcs = serde_json::json!({
            "bucket": bucket,
            "auth": { "secretRef": { "name": creds_secret } }
        });
        if let Some(p) = prefix {
            gcs["prefix"] = serde_json::json!(p);
        }
        Ok((serde_json::json!({ "gcs": gcs }), BackendScheme::Gcs))
    } else if url.starts_with('/') {
        Ok((
            serde_json::json!({ "filesystem": { "path": url } }),
            BackendScheme::Filesystem,
        ))
    } else {
        let scheme = url.split(':').next().unwrap_or(url);
        Err(format!(
            "RESTIC_REPOSITORY {url:?}: scheme {scheme:?} is not translatable (supported: \
             s3/b2/azure/gcs/filesystem); write the kopiur Repository by hand"
        ))
    }
}

/// How one restic credential key carries into the kopiur world.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredCarry {
    /// Copy the VALUE into the kopiur creds Secret under `to` (kopia's env
    /// names differ from restic's for several backends).
    Env {
        /// The restic Secret key to read.
        from: &'static str,
        /// The kopia env key to write.
        to: &'static str,
    },
    /// The VALUE belongs in a backend FIELD, not the Secret.
    BackendField {
        /// The restic Secret key to read.
        from: &'static str,
        /// JSON pointer into the backend object (e.g. `/azure/storageAccount`).
        pointer: &'static str,
    },
}

/// The credential plan per scheme — what kopiur's OWN mover actually reads
/// (`crates/mover/src/credentials.rs` / kopia env contract), which is NOT
/// restic's env surface for B2/Azure/GCS.
pub fn cred_plan(scheme: BackendScheme) -> Vec<CredCarry> {
    match scheme {
        BackendScheme::S3 => vec![
            CredCarry::Env {
                from: "AWS_ACCESS_KEY_ID",
                to: "AWS_ACCESS_KEY_ID",
            },
            CredCarry::Env {
                from: "AWS_SECRET_ACCESS_KEY",
                to: "AWS_SECRET_ACCESS_KEY",
            },
            CredCarry::Env {
                from: "AWS_SESSION_TOKEN",
                to: "AWS_SESSION_TOKEN",
            },
            // kopia takes the region as a backend field, not this env var.
            CredCarry::BackendField {
                from: "AWS_DEFAULT_REGION",
                pointer: "/s3/region",
            },
        ],
        BackendScheme::B2 => vec![
            // restic names vs kopia names differ.
            CredCarry::Env {
                from: "B2_ACCOUNT_ID",
                to: "B2_KEY_ID",
            },
            CredCarry::Env {
                from: "B2_ACCOUNT_KEY",
                to: "B2_KEY",
            },
        ],
        BackendScheme::Azure => vec![
            CredCarry::Env {
                from: "AZURE_ACCOUNT_KEY",
                to: "AZURE_STORAGE_KEY",
            },
            // kopia takes the account NAME as a backend field.
            CredCarry::BackendField {
                from: "AZURE_ACCOUNT_NAME",
                pointer: "/azure/storageAccount",
            },
        ],
        // GCS has no carry: restic's GOOGLE_APPLICATION_CREDENTIALS is a file
        // PATH inside the VolSync pod; kopiur needs the JSON CONTENT under
        // KOPIA_GCS_CREDENTIALS. Surfaced as an Unmappable note by the caller.
        BackendScheme::Gcs => vec![],
        BackendScheme::Filesystem => vec![],
    }
}

#[cfg(test)]
mod tests;
