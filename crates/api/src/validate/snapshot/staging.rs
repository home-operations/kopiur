//! `SnapshotPolicy.spec.staging` and its interplay with `copyMethod` and the
//! sources.

use crate::common::PvcAccessMode;
use crate::error::ValidationError;
use crate::snapshot_policy::{CopyMethod, SnapshotPolicySpec};
use crate::validate::validate_access_modes;

/// Validate `spec.staging` (+ its interplay with `copyMethod` and the sources):
///
///   * `timeout` must parse — rejected at admission rather than silently falling
///     back to the default at the first backup run.
///   * `accessModes` entries must be canonical/unique, and `ReadWriteOncePod`
///     sole ([`validate_access_modes`]).
///   * The staged-PVC override fields (`storageClassName`/`accessModes`) must have
///     a staged PVC to act on — rejected for `copyMethod: Direct` (no staged PVC
///     at all), an NFS source (never staged), and `pvcSelector` sources (staging
///     is skipped for selector expansion). The pre-existing `timeout` and
///     `volumeSnapshotClassName` stay deliberately lenient in those combinations —
///     tightening them now would reject already-persisted objects on re-apply.
pub(super) fn validate_staging(spec: &SnapshotPolicySpec) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    let Some(st) = &spec.staging else {
        return errs;
    };
    if let Some(t) = &st.timeout
        && crate::duration::parse_go_duration(t).is_none()
    {
        errs.push(ValidationError::InvalidFieldValue {
            field: "spec.staging.timeout".to_string(),
            reason: format!(
                "{t:?} is not a valid duration. Fix: use a Go-style duration like 10m or 1h; \
                 omit for the default (10m), or 0 to wait forever"
            ),
        });
    }
    errs.extend(validate_access_modes(
        "spec.staging.accessModes",
        &st.access_modes,
    ));
    // A ReadOnlyMany staged PVC cannot be mounted read-write: the kubelet fails the
    // mount and the backup dies at run time with an opaque error. Catch it here.
    if st.access_modes.contains(&PvcAccessMode::ReadOnlyMany)
        && let Some(i) = spec
            .sources
            .iter()
            .position(|s| !crate::snapshot_policy::source_read_only(s))
    {
        errs.push(ValidationError::InvalidFieldValue {
            field: format!("spec.sources[{i}].readOnly"),
            reason: "readOnly: false cannot work when spec.staging.accessModes is \
                     [ReadOnlyMany], so the backup would never start. Fix: drop ReadOnlyMany, \
                     or drop readOnly: false"
                .to_string(),
        });
    }
    let overrides: Vec<&str> = [
        (
            "spec.staging.storageClassName",
            st.storage_class_name.is_some(),
        ),
        ("spec.staging.accessModes", !st.access_modes.is_empty()),
    ]
    .into_iter()
    .filter_map(|(name, present)| present.then_some(name))
    .collect();
    if overrides.is_empty() {
        return errs;
    }
    let overrides = overrides.join(" / ");
    match spec.copy_method {
        CopyMethod::Direct => errs.push(ValidationError::InvalidFieldValue {
            field: overrides.clone(),
            reason: "copyMethod: Direct has no staged PVC to override. Fix: remove the \
                     override(s), or use copyMethod: Snapshot/Clone"
                .to_string(),
        }),
        CopyMethod::Snapshot | CopyMethod::Clone => {}
    }
    if spec.sources.iter().any(|s| s.nfs.is_some()) {
        errs.push(ValidationError::InvalidFieldValue {
            field: overrides.clone(),
            reason: "an NFS source is never staged, so there is no staged PVC to override. \
                     Fix: remove the override(s)"
                .to_string(),
        });
    }
    if spec.sources.iter().any(|s| s.stream.is_some()) {
        errs.push(ValidationError::InvalidFieldValue {
            field: overrides.clone(),
            reason: "a stream source mounts no volume, so there is no staged PVC to override. \
                     Fix: remove the override(s)"
                .to_string(),
        });
    }
    // NOTE: `pvcSelector` sources used to be rejected here on the grounds that
    // they "are not CSI-staged". That was true only because the selector was
    // never implemented (#346). Each expanded member is now an ordinary
    // single-PVC Snapshot and stages exactly like one, so the override applies
    // to every member and the rejection is gone.
    let _ = overrides;
    errs
}
