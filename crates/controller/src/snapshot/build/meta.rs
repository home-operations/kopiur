//! Run metadata: the snapshot tags and recorded description a run writes, the
//! policy args, the run / Job labels, and the Job limits.

use std::collections::BTreeMap;

use kopiur_api::{Origin, Snapshot, SnapshotPolicy};
use kube::ResourceExt;

use crate::consts::{CONFIG_LABEL, ORIGIN_LABEL};
use crate::jobs::JobLimits;

/// Snapshot tags for a run: the user's `Snapshot.spec.tags` (invalid keys
/// defensively SKIPPED with a warning — a stored pre-validator object must
/// never fail its backup over a tag), then the reserved operator tags inserted
/// LAST so they always win. Admission ([`kopiur_api::validate::validate_snapshot_tags`])
/// rejects the same keys on new objects; this skip is the defensive layer for
/// already-persisted ones.
pub(in crate::snapshot) fn tags_for(
    backup: &Snapshot,
    config: &SnapshotPolicy,
) -> BTreeMap<String, String> {
    let mut tags = BTreeMap::new();
    if let Some(user) = &backup.spec.tags {
        for (key, value) in user {
            if tags.len() >= kopiur_api::validate::MAX_SNAPSHOT_TAGS {
                tracing::warn!(
                    backup = %backup.name_any(),
                    dropped = user.len() - tags.len(),
                    "Snapshot.spec.tags has more than {} tags; skipping the rest",
                    kopiur_api::validate::MAX_SNAPSHOT_TAGS
                );
                break;
            }
            match kopiur_api::validate::snapshot_tag_error(key, value) {
                None => {
                    tags.insert(key.clone(), value.clone());
                }
                Some(reason) => tracing::warn!(
                    backup = %backup.name_any(),
                    tag = %key,
                    "skipping invalid Snapshot.spec.tags entry: {reason}"
                ),
            }
        }
    }
    // Reserved operator tags go in LAST so they always win over user tags.
    // The legacy CLI string `kopiur:config:<name>` keeps being written
    // byte-for-byte (kopia stores it as manifest key `tag:kopiur`, value
    // `config:<name>` — the first-colon split); tooling depends on that shape.
    tags.insert("kopiur:config".to_string(), config.name_any());
    tags
}

/// The metadata recorded on the kopia snapshot (the `kopiur-meta` tag) for one
/// run: the RESOLVED effective mover identity plus its provenance. Pure — the
/// same value feeds both the tag and the launch `status.recorded` patch, so the
/// two can never diverge.
///
/// `src` derivation:
/// - `Inherited` iff the inherited layer pinned an identity with a concrete UID
///   AND that UID survived the merge as the resolved effective UID — only then
///   did the identity actually track the workload.
/// - else `Explicit` iff the recipe's explicit `mover.securityContext`/
///   `podSecurityContext` pins the winning effective UID (this covers the
///   inherit-Fallback-proceeded-on-explicit case).
/// - else `Defaults` (moverDefaults/hardened pinned it, or nothing did — then
///   `uid` is `None` and the mover's UID was image-determined).
pub(in crate::snapshot) fn recorded_meta(
    resolved: &kopiur_api::common::ResolvedMover,
    outcome: &crate::io::InheritOutcome,
    explicit: Option<&kopiur_api::common::MoverSpec>,
) -> kopiur_api::RecordedSnapshotMeta {
    use crate::io::InheritOutcome;
    use kopiur_api::common::{effective_run_as_group, effective_run_as_user};
    use kopiur_api::{KOPIUR_META_SCHEMA_V1, RecordedSnapshotMeta, RecordedSrc};

    let uid = effective_run_as_user(
        Some(&resolved.security_context),
        resolved.pod_security_context.as_ref(),
    );
    let gid = effective_run_as_group(
        Some(&resolved.security_context),
        resolved.pod_security_context.as_ref(),
    );
    let fs_group = resolved
        .pod_security_context
        .as_ref()
        .and_then(|p| p.fs_group);

    // Did the inherited layer's own pinned UID survive as the resolved one?
    // Exhaustive over the outcome so a new variant must be classified here.
    let inherited_won = match outcome {
        InheritOutcome::Inherited {
            pins_identity: true,
            uid: Some(u),
            ..
        } => uid == Some(*u),
        InheritOutcome::Inherited { .. }
        | InheritOutcome::Fallback { .. }
        | InheritOutcome::NotRequested => false,
        // Restore-only outcome (`inheritSecurityContextFrom.snapshot`); a backup —
        // the only producer of recorded metadata — can never carry it (the variant
        // is admission-rejected on SnapshotPolicy). Classified defensively as
        // not-workload-tracked: replaying a recorded identity is NOT reading the
        // live workload, so it must never be re-recorded as `src: inherited`.
        InheritOutcome::InheritedFromSnapshot { .. } => false,
    };
    // Does the recipe's explicit context pin the winning effective UID? Covers
    // the Fallback-proceeded-on-explicit case (the explicit context IS the run's
    // identity source then).
    // `privilegedMode` never picks a UID (#552), so it plays no part here.
    let explicit_uid = explicit.and_then(|m| {
        effective_run_as_user(m.security_context.as_ref(), m.pod_security_context.as_ref())
    });
    let explicit_won = explicit_uid.is_some() && explicit_uid == uid;

    let src = if inherited_won {
        RecordedSrc::Inherited
    } else if explicit_won {
        RecordedSrc::Explicit
    } else {
        RecordedSrc::Defaults
    };
    RecordedSnapshotMeta {
        schema: KOPIUR_META_SCHEMA_V1,
        src,
        uid,
        gid,
        fs_group,
    }
}

/// Resolve the kopia `policy set` knobs the mover applies before snapshotting
/// (compression / files / errorHandling / upload / extraArgs). Delegates to the
/// single tested mapping so these flattened `SnapshotPolicy` fields are never
/// inert (ADR-0005 §13(b)/§13(f), ADR-0004 §4b).
pub(in crate::snapshot) fn policy_args_for(
    config: &SnapshotPolicy,
) -> kopiur_mover::workspec::PolicyArgsSpec {
    kopiur_mover::workspec::PolicyArgsSpec::from_policy(&config.spec)
}

/// Labels applied to the mover Job/ConfigMap and any child objects.
pub(in crate::snapshot) fn run_labels(
    config: &SnapshotPolicy,
    origin: Origin,
) -> BTreeMap<String, String> {
    let mut labels = BTreeMap::new();
    labels.insert(ORIGIN_LABEL.to_string(), origin.label_value().to_string());
    // Bounded (#887): identical to the policy name up to 63 characters.
    labels.insert(
        CONFIG_LABEL.to_string(),
        kopiur_api::naming::label_value(&config.name_any()),
    );
    labels
}

/// The label set a BACKUP mover `Job` (and its pod) carries, before the mover
/// identity decorates it: [`run_labels`] plus the repository-pool membership
/// label, since a backup counts toward its repository's
/// `spec.concurrency.maxConcurrentJobs`.
///
/// `repo_ref` MUST be the NORMALIZED identity of the repository that actually
/// resolved (`io::ResolvedRepository::repository_ref`), never a raw spec ref —
/// a `Repository` ref with `namespace: None` hashes `repository:/name` and
/// would split one repository's pool in two.
///
/// Extracted from the reconciler so the exact set is assertable without a
/// cluster (the caller only adds `MoverIdentity::decorate_labels` on top).
pub(in crate::snapshot) fn backup_job_labels(
    config: &SnapshotPolicy,
    origin: Origin,
    repo_ref: &kopiur_api::common::RepositoryRef,
) -> BTreeMap<String, String> {
    let mut labels = run_labels(config, origin);
    labels.extend(crate::pool::repo_pool_label(
        crate::pool::MoverJobKind::Backup,
        repo_ref,
    ));
    labels
}

/// The label set a batched snapshot-DELETE mover `Job` carries: managed-by
/// (added by `build_job`) plus the batch op and the repo hash, so the
/// dispatcher can LIST one repository's batch Jobs.
///
/// Notably it carries [`crate::consts::DELETE_REPO_LABEL`] — the same
/// `repo_label` value the pool label uses — but NOT
/// [`kopiur_api::consts::REPO_POOL_LABEL`]: a batch delete is already
/// single-flighted per repository by its own dispatcher and it REDUCES
/// repository load, so holding it behind backups would grow the backlog it
/// exists to drain ([`crate::pool::counts_toward_repo_pool`]).
pub(in crate::snapshot) fn batch_job_labels(
    repo_ref: &kopiur_api::common::RepositoryRef,
) -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            crate::consts::OP_LABEL.to_string(),
            crate::consts::OP_SNAPSHOT_DELETE_BATCH.to_string(),
        ),
        (
            crate::consts::DELETE_REPO_LABEL.to_string(),
            crate::naming::repo_label(repo_ref),
        ),
    ])
}

/// Job limits from the backup's `failurePolicy`, falling back to ADR defaults.
pub(in crate::snapshot) fn job_limits(backup: &Snapshot) -> JobLimits {
    match &backup.spec.failure_policy {
        Some(fp) => JobLimits {
            backoff_limit: fp.backoff_limit.unwrap_or(2),
            active_deadline_seconds: fp.active_deadline_seconds,
            ..JobLimits::default()
        },
        None => JobLimits::default(),
    }
}
