//! `RepositoryReplication` / `SnapshotReplication` validators and the destination
//! collision checks they share.

use crate::error::{ReplicationError, ValidationError};
use crate::repository_replication::RepositoryReplicationSpec;
use crate::snapshot_replication::{Pruning, SnapshotReplicationSpec, validate_component_glob};
use crate::validate::*;

/// Validate a `RepositoryReplication` spec, accumulating all problems (ADR-0005
/// §13(d)): the `sourceRef` is well-formed, the schedule cron parses, the
/// destination backend's content is valid, and (when a mover is set) it's
/// well-formed. The "destination differs from source" rule needs the resolved
/// source backend, which this pure validator cannot fetch — the webhook resolves it
/// and calls [`replication_destination_differs`] separately.
pub fn validate_repository_replication(spec: &RepositoryReplicationSpec) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    if let Err(e) = validate_repository_ref(&spec.source_ref) {
        errs.push(e);
    }
    if let Err(e) = validate_cron(&spec.schedule.cron) {
        errs.push(e);
    }
    if let Err(e) = validate_timezone(spec.schedule.timezone.as_deref()) {
        errs.push(e);
    }
    if let Err(e) = validate_direct_backend(&spec.destination) {
        errs.push(e);
    }
    if let Some(m) = &spec.mover {
        if let Err(e) = validate_mover(m, "RepositoryReplication mover") {
            errs.push(e);
        }
        // A replication mover copies blobs repo→repo and never touches a workload's files, so
        // `repository_replication.rs` never resolves inheritance — it passes the explicit
        // contexts straight to `resolve_mover`. The field was therefore ACCEPTED and silently
        // dropped: the manifest claimed the mover ran as the workload, and it did not. Reject
        // it instead of ignoring it.
        if let Err(e) = forbid_inherit(
            m,
            "RepositoryReplication spec",
            "does not apply to a replication mover (there is no workload). Fix: remove it; \
             set mover.securityContext if the destination needs a particular UID/GID",
        ) {
            errs.push(e);
        }
    }
    if let Some(sync) = &spec.sync {
        if let Some(p) = sync.parallel
            && let Some(e) = require_min(
                "RepositoryReplication spec.sync.parallel",
                p.into(),
                NumericBound::Count,
            )
        {
            errs.push(e);
        }
        if let Some(s) = sync.max_download_speed_bytes_per_second
            && let Some(e) = require_min(
                "RepositoryReplication spec.sync.maxDownloadSpeedBytesPerSecond",
                s,
                NumericBound::RatePerSecond,
            )
        {
            errs.push(e);
        }
        if let Some(s) = sync.max_upload_speed_bytes_per_second
            && let Some(e) = require_min(
                "RepositoryReplication spec.sync.maxUploadSpeedBytesPerSecond",
                s,
                NumericBound::RatePerSecond,
            )
        {
            errs.push(e);
        }
    }
    errs
}

/// Validate a `SnapshotReplication` spec, accumulating all problems (issue
/// #368): both repository refs are well-formed and not literally the same
/// reference, the schedule cron/timezone/jitter parse, every identity matcher
/// sets at least one component and every set component is a compilable glob,
/// `migrate.parallel` is >= 1, a `retention` pruning keeps at least something,
/// and (when a mover is set) it's well-formed and does not claim
/// `inheritSecurityContextFrom`. The "two different refs resolving to the same
/// storage" rule needs both resolved backends, which this pure validator cannot
/// fetch — the webhook resolves them and compares [`backend_target_key`]s.
pub fn validate_snapshot_replication(spec: &SnapshotReplicationSpec) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    for r in [&spec.source_ref, &spec.destination_ref] {
        if let Err(e) = validate_repository_ref(r) {
            errs.push(e);
        }
    }
    // Literal self-target: same kind + name + namespace *field*. Two None
    // namespaces both resolve to this CR's own namespace, so they are equal too;
    // a None-vs-Some pair MAY still collide (Some(ns) == the CR's namespace) but
    // deciding that needs the CR's metadata, which a spec-only validator does
    // not have — the webhook's backend_target_key comparison backstops it.
    if spec.source_ref.kind == spec.destination_ref.kind
        && spec.source_ref.name == spec.destination_ref.name
        && spec.source_ref.namespace == spec.destination_ref.namespace
    {
        errs.push(
            ReplicationError::SnapshotReplicationSelfTarget {
                kind: spec.source_ref.kind.kind_str().to_string(),
                name: spec.source_ref.name.clone(),
            }
            .into(),
        );
    }
    if let Err(e) = validate_cron(&spec.schedule.cron) {
        errs.push(e);
    }
    if let Err(e) = validate_timezone(spec.schedule.timezone.as_deref()) {
        errs.push(e);
    }
    if let Err(e) = validate_jitter(
        "SnapshotReplication spec.schedule.jitter",
        spec.schedule.jitter.as_deref(),
    ) {
        errs.push(e);
    }
    if let Some(m) = &spec.mover {
        if let Err(e) = validate_mover(m, "SnapshotReplication mover") {
            errs.push(e);
        }
        // Same accepted-then-ignored hazard as the RepositoryReplication arm
        // above: a snapshot-replication mover copies snapshot manifests
        // repo-to-repo and never reads a workload's files, so there is no
        // workload identity to inherit and the reconciler never resolves the
        // field. Reject it instead of ignoring it.
        if let Err(e) = forbid_inherit(
            m,
            "SnapshotReplication spec",
            "does not apply to a snapshot-replication mover (there is no workload). Fix: \
             remove it; set mover.securityContext if a repository needs a particular UID/GID",
        ) {
            errs.push(e);
        }
    }
    if let Some(ids) = spec.selection.as_ref().and_then(|s| s.identities.as_ref()) {
        for (list_name, list) in [("include", &ids.include), ("exclude", &ids.exclude)] {
            for (i, m) in list.iter().enumerate() {
                let field =
                    format!("SnapshotReplication spec.selection.identities.{list_name}[{i}]");
                if m.username.is_none() && m.hostname.is_none() && m.source_path.is_none() {
                    errs.push(ReplicationError::EmptyIdentityMatcher { field }.into());
                    continue;
                }
                for (comp, val) in [
                    ("username", &m.username),
                    ("hostname", &m.hostname),
                    ("sourcePath", &m.source_path),
                ] {
                    if let Some(pattern) = val
                        && let Err(reason) = validate_component_glob(pattern)
                    {
                        errs.push(ValidationError::InvalidFieldValue {
                            field: format!("{field}.{comp}"),
                            reason,
                        });
                    }
                }
            }
        }
    }
    if let Some(migrate) = spec.migrate.as_ref() {
        if let Some(p) = migrate.parallel
            && let Some(e) = require_min(
                "SnapshotReplication spec.migrate.parallel",
                p.into(),
                NumericBound::Count,
            )
        {
            errs.push(e);
        }
        // Per-side migrate caps: the same "a rate is >= 1" rule the throttle
        // knobs carry everywhere, applied to each side independently so a
        // message names the side that is wrong.
        if let Some(throttle) = migrate.throttle.as_ref() {
            for (side, block) in [
                ("source", throttle.source.as_ref()),
                ("destination", throttle.destination.as_ref()),
            ] {
                if let Some(block) = block {
                    errs.extend(validate_throttle(
                        &format!("SnapshotReplication spec.migrate.throttle.{side}"),
                        block,
                    ));
                }
            }
        }
    }
    if let Some(pruning) = &spec.pruning {
        // Exhaustive: a new pruning mode cannot compile without deciding its
        // admission rule here.
        match pruning {
            Pruning::None(_) | Pruning::MirrorSource(_) => {}
            Pruning::Retention(r) => {
                let keeps_any = [
                    r.keep_latest,
                    r.keep_hourly,
                    r.keep_daily,
                    r.keep_weekly,
                    r.keep_monthly,
                    r.keep_annual,
                ]
                .iter()
                .any(Option::is_some);
                if !keeps_any {
                    errs.push(ReplicationError::RetentionKeepsNothing.into());
                }
            }
        }
    }
    errs
}

/// Whether a replication's `destination` backend differs from its source
/// repository's backend (ADR-0005 §13(d)). Replicating a repository to *itself* is a
/// no-op (or a loop), so the webhook rejects it. Pure so the decision is unit-tested;
/// the webhook resolves the source backend (it has a client) and calls this. A
/// "same" destination is detected structurally by [`backend_target_key`]: same
/// backend kind AND the same identifying target — which for S3 includes the
/// endpoint and region (not just bucket+prefix), for Azure the storage account,
/// and for a filesystem the backing volume, so two distinct providers that share
/// a bucket/container/path name are NOT mistaken for the same repository (#248).
///
/// ```
/// use kopiur_api::backend::{Backend, FilesystemBackend, S3Backend};
/// use kopiur_api::validate::replication_destination_differs;
///
/// let fs_a = Backend::Filesystem(FilesystemBackend { path: "/a".into(), volume: None });
/// let fs_b = Backend::Filesystem(FilesystemBackend { path: "/b".into(), volume: None });
/// // Different paths → differ.
/// assert!(replication_destination_differs(&fs_a, &fs_b));
/// // Same path → same target (would be a self-replication).
/// assert!(!replication_destination_differs(&fs_a, &fs_a));
/// // Different backend kinds always differ.
/// let s3 = Backend::S3(S3Backend { bucket: "b".into(), prefix: None, endpoint: None, region: None, auth: None, tls: None });
/// assert!(replication_destination_differs(&fs_a, &s3));
/// // Same bucket name at two DIFFERENT S3 endpoints → distinct targets (#248).
/// let s3_nas = Backend::S3(S3Backend { bucket: "kopiur".into(), prefix: None, endpoint: Some("nas.example:3000".into()), region: None, auth: None, tls: None });
/// let s3_e2 = Backend::S3(S3Backend { bucket: "kopiur".into(), prefix: None, endpoint: Some("t3u7.fra3.idrivee2-58.com".into()), region: Some("eu-central-2".into()), auth: None, tls: None });
/// assert!(replication_destination_differs(&s3_nas, &s3_e2));
/// ```
pub fn replication_destination_differs(
    source: &crate::backend::Backend,
    dest: &crate::backend::Backend,
) -> bool {
    backend_target_key(source) != backend_target_key(dest)
}

/// Two DISTINCT filesystem repositories that share the same in-pod
/// `backend.path` cannot ride one replication mover pod: the Job mounts each
/// repo's volume at its own `path`, and two volumeMounts at one `mountPath`
/// make the pod spec invalid — a failure that would otherwise surface only as
/// a reconcile-time Job-create error. [`backend_target_key`] deliberately keys
/// filesystem targets by (path, volume) so this pair PASSES the self-target
/// check (different volumes = genuinely different repos); the mount collision
/// is a separate, mover-topology constraint, so it gets its own guard.
///
/// Returns the shared path when both backends are filesystem-backed and their
/// `path`s are equal (regardless of volume); `None` otherwise. Callers deny at
/// admission and defensively re-check at Job-spawn time.
///
/// ```
/// use kopiur_api::backend::Backend;
/// use kopiur_api::validate::replication_filesystem_mount_collision;
/// let fs = |path: &str, pvc: &str| -> Backend {
///     serde_json::from_value(serde_json::json!({
///         "filesystem": { "path": path, "volume": { "pvc": { "name": pvc } } }
///     }))
///     .unwrap()
/// };
/// let a = fs("/repo", "a");
/// assert_eq!(
///     replication_filesystem_mount_collision(&a, &fs("/repo", "b")),
///     Some("/repo".to_string())
/// );
/// assert_eq!(replication_filesystem_mount_collision(&a, &fs("/repo-dst", "b")), None);
/// ```
pub fn replication_filesystem_mount_collision(
    source: &crate::backend::Backend,
    dest: &crate::backend::Backend,
) -> Option<String> {
    match (source.filesystem(), dest.filesystem()) {
        (Some(s), Some(d)) => (s.path == d.path).then(|| s.path.clone()),
        (Some(_), None) | (None, Some(_)) | (None, None) => None,
    }
}

/// A structural identity key for a backend (kind + identifying target), used by
/// [`replication_destination_differs`] to decide whether two backends point at the
/// same storage. Exhaustive over [`crate::backend::Backend`] so a new backend cannot
/// compile until its key is defined.
///
/// Each arm must fold in EVERY field that distinguishes the storage *target*
/// (never credentials) — dropping one makes two genuinely-distinct destinations
/// collide onto the same key, so [`replication_destination_differs`] wrongly
/// reports a self-replication and the webhook rejects a valid `RepositoryReplication`
/// (issue #248): two different S3 providers sharing the bucket name `kopiur`
/// resolved to the same `s3:kopiur/` key when only `bucket`+`prefix` were keyed.
/// Fields are labelled (`endpoint=…;region=…`) so distinct tuples can't concatenate
/// into an identical string. Auth/TLS are deliberately excluded: the same bucket
/// reached with different credentials is still the same storage.
fn backend_target_key(backend: &crate::backend::Backend) -> String {
    use crate::backend::{BackendParts, DirectParts, RepoVolume, ServerUrl};
    let kind = backend.kind_str();
    let direct = match backend.parts() {
        BackendParts::Direct(direct) => direct,
        // Normalized, so two spellings of one server are one target.
        BackendParts::Server(server) => {
            let url = ServerUrl::parse(&server.url)
                .map_or_else(|_| server.url.clone(), |url| url.to_string());
            return format!("{kind}:url={url}");
        }
    };
    let target = match direct {
        DirectParts::Filesystem(f) => {
            // `path` is a mount path INSIDE the mover pod and is commonly the
            // same default (`/repo`) across repositories, so the backing volume
            // (a distinct PVC or NFS export) is what actually distinguishes two
            // filesystem targets.
            let vol = match &f.volume {
                None => "none".to_string(),
                Some(RepoVolume::Pvc(p)) => format!("pvc={}", p.name),
                Some(RepoVolume::Nfs(n)) => format!("nfs={}:{}", n.server, n.path),
            };
            format!("path={};volume={vol}", f.path)
        }
        DirectParts::S3(s) => format!(
            "endpoint={};region={};bucket={};prefix={}",
            s.endpoint.clone().unwrap_or_default(),
            s.region.clone().unwrap_or_default(),
            s.bucket,
            s.prefix.clone().unwrap_or_default(),
        ),
        DirectParts::Azure(a) => format!(
            "account={};container={};prefix={}",
            a.storage_account.clone().unwrap_or_default(),
            a.container,
            a.prefix.clone().unwrap_or_default(),
        ),
        // GCS/B2 bucket names are globally unique (no endpoint/account to key),
        // so bucket+prefix is the complete target identity.
        DirectParts::Gcs(g) => format!(
            "bucket={};prefix={}",
            g.bucket,
            g.prefix.clone().unwrap_or_default()
        ),
        DirectParts::B2(b) => format!(
            "bucket={};prefix={}",
            b.bucket,
            b.prefix.clone().unwrap_or_default()
        ),
        DirectParts::Sftp(s) => format!(
            "host={};port={};path={}",
            s.host,
            s.port.map(|p| p.to_string()).unwrap_or_default(),
            s.path,
        ),
        DirectParts::WebDav(w) => format!("url={}", w.url),
        DirectParts::Rclone(r) => format!("remotePath={}", r.remote_path),
        DirectParts::Gdrive(g) => format!("folderId={}", g.folder_id),
    };
    format!("{kind}:{target}")
}
