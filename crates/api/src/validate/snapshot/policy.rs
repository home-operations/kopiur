//! The `SnapshotPolicy` aggregate validator ([`validate_backup_config`]) and the
//! per-surface checks it is assembled from. Each helper returns its own errors
//! and the aggregate concatenates them in a fixed order, so the accumulated
//! error list is stable.

use super::hooks::validate_policy_hooks;
use super::kopia_knobs::validate_kopia_knobs;
use super::staging::validate_staging;
use super::verification::validate_verification;
use crate::error::{PolicyError, ValidationError};
use crate::snapshot_policy::SnapshotPolicySpec;
use crate::validate::*;

/// Validate the `spec.repository` / `spec.repositories` surface of a
/// `SnapshotPolicy`, accumulating every independent problem:
///
///   1. **Exactly one of** the two shapes (mirrors the spec-level CEL rule, so
///      the refusal also covers objects stored before the CRD carried it).
///   2. Per-ref shape validity ([`validate_repository_ref`] over whatever
///      refs exist — tolerant iteration, one error per bad ref).
///   3. **Duplicate rejection** over `spec.repositories`, normalized via
///      [`crate::common::repo_key`]. Validators are spec-only (no owner
///      namespace here), so the key uses a fixed `""` owner-namespace
///      sentinel: it is identical for every entry of ONE policy, which is all
///      duplicate detection needs. (A `namespace`-omitted and an explicit
///      same-namespace ref to one repository are not caught here; the webhook
///      guards that identity-level collision separately.)
///   4. `hooks` × `repositories` mutual exclusion
///      ([`PolicyError::PolicyHooksWithRepositories`](crate::error::PolicyError::PolicyHooksWithRepositories)) — hooks quiesce a
///      workload around ONE capture; N concurrent fan-out children void that
///      contract (use a single-repo policy + `SnapshotReplication` instead).
///
/// A well-formed multi-repo spec is ACCEPTED — the M7 "not yet enabled"
/// feature gate was lifted once the fan-out data path (per-child pins,
/// per-repo retention/cache/verification) landed end-to-end.
fn validate_policy_repositories(spec: &SnapshotPolicySpec) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    if let Err(e) = crate::snapshot_policy::policy_repositories(spec) {
        errs.push(e);
    }
    for r in crate::snapshot_policy::repository_refs(spec) {
        if let Err(e) = validate_repository_ref(r) {
            errs.push(e);
        }
    }
    let mut seen: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for (i, r) in spec.repositories.iter().enumerate() {
        let key = crate::common::repo_key(r, "");
        if let Some(&first) = seen.get(&key) {
            errs.push(ValidationError::Policy(
                PolicyError::PolicyRepositoriesDuplicate {
                    key,
                    first,
                    second: i,
                },
            ));
        } else {
            seen.insert(key, i);
        }
    }
    if crate::snapshot_policy::is_multi_repo(spec) && spec.hooks.is_some() {
        errs.push(PolicyError::PolicyHooksWithRepositories.into());
    }
    errs
}

/// Validate a `SnapshotPolicy` spec, accumulating all problems.
pub fn validate_backup_config(spec: &SnapshotPolicySpec) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    errs.extend(validate_policy_repositories(spec));
    errs.extend(validate_policy_source_set(spec));
    errs.extend(validate_policy_identity_overrides(spec));
    errs.extend(validate_source_path_overrides(spec));
    errs.extend(validate_live_mutation_acks(spec));
    errs.extend(validate_source_kind_conflicts(spec));
    errs.extend(validate_policy_mover(spec));
    errs.extend(validate_upload_limit(spec));
    errs.extend(validate_kopia_knobs(spec));
    errs.extend(validate_retention(spec));
    if let Some(v) = &spec.verification {
        errs.extend(validate_verification(v));
    }
    errs.extend(validate_staging(spec));
    if let Some(pf) = &spec.preflight {
        errs.extend(validate_preflight(pf));
    }
    if let Some(h) = &spec.hooks {
        errs.extend(validate_policy_hooks(h));
    }
    if let Some(r) = &spec.readiness {
        errs.extend(validate_failure_threshold(r.failure_threshold));
    }
    if let Some(token) = spec.trigger.as_ref().and_then(|t| t.manual.as_deref())
        && let Err(e) = validate_trigger_token(token)
    {
        errs.push(e);
    }
    errs
}

/// `spec.sources` as a set: at least one source, each source's own shape
/// ([`validate_source`]), and the `copyMethod: Clone` × `groupBy` conflict for
/// selector sources.
fn validate_policy_source_set(spec: &SnapshotPolicySpec) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    if spec.sources.is_empty() {
        errs.push(ValidationError::MissingRequiredField {
            field: "spec.sources (at least one source required)".to_string(),
        });
    }
    for source in &spec.sources {
        if let Err(e) = validate_source(source) {
            errs.push(e);
        }
    }
    // A CSI volume CLONE has no group counterpart — there is no
    // "VolumeGroupClone" — so `copyMethod: Clone` can only ever capture each PVC
    // independently. Since `groupBy` server-side-defaults to
    // `VolumeGroupSnapshot`, an untouched selector policy with `Clone` would
    // silently get N unrelated live-volume clones while every member CR still
    // named a VolumeGroupSnapshot that is never created. Refuse instead: a
    // consistency guarantee that is quietly not honored is worse than none.
    if spec.sources.iter().any(|s| s.pvc_selector.is_some())
        && spec.copy_method == crate::snapshot_policy::CopyMethod::Clone
        && spec.group_by != Some(crate::snapshot_policy::GroupBy::None)
    {
        errs.push(ValidationError::InvalidFieldValue {
            field: "spec.groupBy".to_string(),
            reason: "`copyMethod: Clone` cannot do `groupBy: VolumeGroupSnapshot` (the \
                     default). Fix: use `copyMethod: Snapshot` for a consistency group, or set \
                     `groupBy: None`"
                .to_string(),
        });
    }
    errs
}

/// Explicit `spec.identity.{username,hostname}` overrides.
fn validate_policy_identity_overrides(spec: &SnapshotPolicySpec) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    // Identity shape (kopia's username@hostname:path contract). The explicit
    // overrides are validated here — client-free, so this runs on every admission
    // even when the webhook has no kube client. CEL-resolved values and the
    // name/namespace defaults are validated where they are resolved
    // (`resolve_identity`), and again defensively at reconcile time.
    if let Some(id) = &spec.identity {
        if let Some(u) = &id.username
            && let Err(e) = validate_identity_component("spec.identity.username", u)
        {
            errs.push(e);
        }
        if let Some(h) = &id.hostname
            && let Err(e) = validate_identity_component("spec.identity.hostname", h)
        {
            errs.push(e);
        }
    }
    errs
}

/// Every `spec.sources[i].sourcePathOverride` must be a valid kopia source path.
fn validate_source_path_overrides(spec: &SnapshotPolicySpec) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    for (i, source) in spec.sources.iter().enumerate() {
        if let Some(p) = &source.source_path_override
            && let Err(e) =
                validate_source_path(&format!("spec.sources[{i}].sourcePathOverride"), p)
        {
            errs.push(e);
        }
    }
    errs
}

/// The `acknowledgeLiveMutation` gate for sources that would let the kubelet
/// rewrite the live volume.
fn validate_live_mutation_acks(spec: &SnapshotPolicySpec) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    // `copyMethod: Direct` + `readOnly: false` is the one combination that reaches the
    // workload's own volume. `readOnly: false` is only ever set to make `fsGroup` apply,
    // and the kubelet applies it by recursively chgrp-ing the mount and adding
    // group-write. Under Snapshot/Clone that walk rewrites a throwaway staged PVC and is
    // free; under Direct it permanently rewrites live production data while the workload
    // runs — and the mover ships `fsGroup: 65532` by DEFAULT, so a user who sets one bool
    // to fix a permissions error would have their data re-grouped with no other signal.
    // Databases that refuse an over-permissive data directory (postgres, redis) fail to
    // restart afterwards. Require the intent to be stated; it is not inferable.
    for (i, source) in spec.sources.iter().enumerate() {
        if crate::snapshot_policy::source_mutates_live_volume(spec.copy_method, source)
            && !source.acknowledge_live_mutation.unwrap_or(false)
        {
            errs.push(ValidationError::InvalidFieldValue {
                field: format!("spec.sources[{i}].readOnly"),
                reason: "copyMethod: Direct with readOnly: false lets the kubelet permanently \
                         change ownership of the live volume to the mover's fsGroup. Fix: use \
                         copyMethod: Snapshot/Clone, or set acknowledgeLiveMutation: true on \
                         this source if you mean it"
                    .to_string(),
            });
        }
    }
    errs
}

/// Combinations that only some source kinds support: `volumeSnapshotClassName`
/// with an NFS or stream source, and a stream source sharing its policy.
fn validate_source_kind_conflicts(spec: &SnapshotPolicySpec) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    // `volumeSnapshotClassName` only applies when a PVC source is CSI-snapshotted/cloned
    // (`copyMethod: Snapshot`/`Clone`). An NFS source has no PVC to snapshot, so pairing
    // it with an explicit class is a configuration mistake — reject it at admission with
    // an actionable message rather than silently ignoring the class. (`copyMethod` itself
    // can't be rejected for NFS: it defaults to `Snapshot` implicitly and an NFS source
    // is simply read directly.)
    if spec.volume_snapshot_class_name.is_some() && spec.sources.iter().any(|s| s.nfs.is_some()) {
        errs.push(ValidationError::InvalidFieldValue {
            field: "spec.volumeSnapshotClassName".to_string(),
            reason: "does not apply to an NFS source, which cannot be CSI-snapshotted. Fix: \
                     remove volumeSnapshotClassName"
                .to_string(),
        });
    }
    // Same reasoning as the NFS arm above: a stream source has no PVC to snapshot.
    if spec.volume_snapshot_class_name.is_some() && spec.sources.iter().any(|s| s.stream.is_some())
    {
        errs.push(ValidationError::InvalidFieldValue {
            field: "spec.volumeSnapshotClassName".to_string(),
            reason: "does not apply to a stream source, which mounts no volume. Fix: remove \
                     volumeSnapshotClassName"
                .to_string(),
        });
    }
    // A stream source must be its policy's ONLY source. Expansion fans out selector
    // sources only (`expand_sources` returns None when no `pvcSelector` is present), so
    // a non-selector policy runs `sources[0]` and nothing else — pairing a stream with
    // another source would silently back up just one of them. Refuse instead of
    // dropping a backup the user believes is configured.
    if spec.sources.len() > 1
        && let Some(i) = spec.sources.iter().position(|s| s.stream.is_some())
    {
        errs.push(ValidationError::InvalidFieldValue {
            field: format!("spec.sources[{i}].stream"),
            reason: format!(
                "a stream source must be the only source in its SnapshotPolicy, but this one \
                 has {}. Fix: move the stream source into its own SnapshotPolicy",
                spec.sources.len()
            ),
        });
    }
    errs
}

/// The recipe-level `spec.mover` override.
fn validate_policy_mover(spec: &SnapshotPolicySpec) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    if let Some(m) = &spec.mover {
        // `inheritSecurityContextFrom.snapshot` replays a backup's RECORDED identity;
        // a backup has no recorded identity to replay — it is the run that records one.
        if let Err(e) = forbid_snapshot_inherit(
            m,
            "snapshotPolicy",
            "is restore-only. Fix: use pvcConsumer or workloadSelector for a backup",
        ) {
            errs.push(e);
        }
        if let Err(e) = validate_mover(m, "SnapshotPolicy mover") {
            errs.push(e);
        }
    }
    errs
}

/// `spec.upload.limitMb` lower bound.
fn validate_upload_limit(spec: &SnapshotPolicySpec) -> Option<ValidationError> {
    // `snapshot create --upload-limit-mb` (M4 flag sweep, issue #216): a count
    // knob, must be at least 1 (0 or negative disables the flag's own purpose).
    let mb = spec.upload.as_ref()?.limit_mb?;
    require_min(
        "SnapshotPolicy spec.upload.limitMb",
        mb,
        NumericBound::Megabytes,
    )
}

/// The keep-nothing retention data-loss guard.
fn validate_retention(spec: &SnapshotPolicySpec) -> Option<ValidationError> {
    // Data-loss guard: a retention that selects no snapshots prunes EVERY Snapshot the
    // moment it runs. `retention: None` means "don't prune" (safe) and is not flagged;
    // only an explicit but empty/all-zero retention is the trap.
    let r = spec.retention.as_ref()?;
    retention_keeps_nothing(r).then(|| ValidationError::InvalidFieldValue {
        field: "spec.retention".to_string(),
        reason: "keeps no snapshots (every keep* is unset or 0), so every Snapshot would be \
                 pruned. Fix: set at least one (e.g. keepLatest: 1), or omit spec.retention \
                 to disable pruning"
            .to_string(),
    })
}

/// `spec.preflight`: timeout, check-name uniqueness, and each check expression.
fn validate_preflight(pf: &crate::preflight::PreflightSpec) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    // Preflight: the timeout must parse, check names must be unique + non-blank, and
    // each check expression must compile + trial-evaluate to a bool with no
    // out-of-scope variable — rejected at admission rather than at the first run.
    if let Some(t) = &pf.timeout
        && crate::duration::parse_go_duration(t).is_none()
    {
        errs.push(ValidationError::InvalidFieldValue {
            field: "spec.preflight.timeout".to_string(),
            reason: format!(
                "{t:?} is not a valid duration. Fix: use a Go-style duration like 10m or 1h; \
                 omit for the default (10m), or 0 to wait forever"
            ),
        });
    }
    let mut seen = std::collections::BTreeSet::new();
    for (i, c) in pf.checks.iter().enumerate() {
        let name = c.name.trim();
        if name.is_empty() {
            errs.push(ValidationError::MissingRequiredField {
                field: format!("spec.preflight.checks[{i}].name"),
            });
        } else if !seen.insert(name.to_string()) {
            errs.push(ValidationError::InvalidFieldValue {
                field: format!("spec.preflight.checks[{i}].name"),
                reason: format!("duplicate preflight check name {name:?}; names must be unique"),
            });
        }
        if let Err(e) = crate::preflight::validate_preflight_expr(&c.expr) {
            errs.push(e);
        }
    }
    errs
}
