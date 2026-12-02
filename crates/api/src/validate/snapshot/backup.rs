//! The `Snapshot` (invocation) validator, its `spec.tags` rules, and the
//! origin-gated `onScheduleDelete` rule.

use crate::common::ScheduleDeletePolicy;
use crate::error::{SnapshotError, ValidationError, ValidationResult};
use crate::snapshot::{Origin, SnapshotSpec};
use crate::validate::*;

/// Validate a `Snapshot` spec for a given origin, accumulating all problems.
///
/// `origin` is supplied by the caller because the canonical value lives in
/// `status.origin` / the `kopiur.home-operations.com/origin` label, not in
/// `spec` (ADR §3.4). `None` means the row carries an origin marker the caller
/// could not parse (`Origin::parse` returned `None`): the origin-GATED rules
/// (deletionPolicy legality, onScheduleDelete) are **skipped, not failed** —
/// refusing would wedge metadata-only writes (finalizer removal above all) on
/// rows written under a newer operator during version skew, while skipping is
/// safe because the controller's conservative resolution of an unparseable
/// origin (forced `Retain`, never scheduled, never run) makes both gated
/// fields inert at reconcile time. The origin-independent rules still run.
pub fn validate_backup(spec: &SnapshotSpec, origin: Option<Origin>) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    if let Some(origin) = origin {
        if let Err(e) = validate_backup_deletion_policy(origin, spec.deletion_policy) {
            errs.push(e);
        }
        if let Err(e) = validate_backup_on_schedule_delete(origin, spec.on_schedule_delete) {
            errs.push(e);
        }
    }
    if let Some(fp) = &spec.failure_policy
        && let Err(e) = validate_failure_policy(fp, "Snapshot")
    {
        errs.push(e);
    }
    errs.extend(validate_snapshot_tags(spec.tags.as_ref()));
    if let Some(m) = &spec.mover {
        // Same two rules the recipe layer gets, because this is the same layer one
        // step up (#464): a per-run `mover` is merged OVER the policy's, so anything
        // inadmissible there is inadmissible here.
        //
        // `inheritSecurityContextFrom.snapshot` replays the identity RECORDED on a
        // backup; a backup has no recorded identity to replay — it is the run that
        // records one.
        if let Err(e) = forbid_snapshot_inherit(
            m,
            "snapshot",
            "is restore-only. Fix: use pvcConsumer or workloadSelector for a backup",
        ) {
            errs.push(e);
        }
        if let Err(e) = validate_mover(m, "Snapshot mover") {
            errs.push(e);
        }
        // NOT rejected here: `inheritSecurityContextFrom.pvcConsumer`. Validators are
        // spec-only and client-free, so this one cannot see the referenced
        // `SnapshotPolicy`'s sources to know whether a source PVC exists to derive a
        // consumer from. Refusing on that guess would reject the common, correct case
        // (a one-shot against an ordinary `source.pvc` policy); admitting it lets the
        // controller resolve it and, when it cannot, park the run on a condition that
        // names the reason — which is strictly more informative than an admission
        // error built on missing information.
    }
    errs
}

/// At most this many user tags per `Snapshot` — unbounded user tags would
/// inflate every kopia manifest AND the catalog result wire.
pub const MAX_SNAPSHOT_TAGS: usize = 10;
/// Longest admissible user tag key, in bytes.
pub const MAX_SNAPSHOT_TAG_KEY_LEN: usize = 63;
/// Longest admissible user tag value, in bytes.
pub const MAX_SNAPSHOT_TAG_VALUE_LEN: usize = 256;

/// Why one `spec.tags` key/value pair is invalid, or `None` when it is clean.
///
/// One predicate, two callers (the shared-validator pattern): the admission
/// validator ([`validate_snapshot_tags`]) rejects NEW objects with these
/// reasons, and the controller's build path defensively SKIPS (warn, never
/// fail) the same keys on already-stored pre-feature objects.
pub fn snapshot_tag_error(key: &str, value: &str) -> Option<String> {
    if key.is_empty() {
        return Some("tag keys must be non-empty; remove the empty key".to_string());
    }
    if key.contains(':') {
        return Some(format!(
            "tag key {key:?} contains a colon. Fix: use a key without `:`"
        ));
    }
    if key.starts_with("kopiur") {
        return Some(format!(
            "tag key {key:?} uses the reserved `kopiur` prefix. Fix: use a key that does not \
             start with `kopiur`"
        ));
    }
    if key.len() > MAX_SNAPSHOT_TAG_KEY_LEN {
        return Some(format!(
            "tag key is {} bytes; the maximum is {MAX_SNAPSHOT_TAG_KEY_LEN}",
            key.len()
        ));
    }
    if value.len() > MAX_SNAPSHOT_TAG_VALUE_LEN {
        return Some(format!(
            "tag value is {} bytes; the maximum is {MAX_SNAPSHOT_TAG_VALUE_LEN}",
            value.len()
        ));
    }
    None
}

/// Validate `Snapshot.spec.tags` (admission): every key/value must pass
/// [`snapshot_tag_error`] and the map is bounded to [`MAX_SNAPSHOT_TAGS`]
/// entries. Accumulates every problem, one error per offending tag.
pub fn validate_snapshot_tags(
    tags: Option<&std::collections::BTreeMap<String, String>>,
) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    let Some(tags) = tags else {
        return errs;
    };
    if tags.len() > MAX_SNAPSHOT_TAGS {
        errs.push(ValidationError::InvalidFieldValue {
            field: "spec.tags".to_string(),
            reason: format!(
                "{} tags; at most {MAX_SNAPSHOT_TAGS} are allowed per Snapshot",
                tags.len()
            ),
        });
    }
    for (key, value) in tags {
        if let Some(reason) = snapshot_tag_error(key, value) {
            errs.push(ValidationError::InvalidFieldValue {
                field: format!("spec.tags[{key:?}]"),
                reason,
            });
        }
    }
    errs
}

/// A `Snapshot`'s `deletionPolicy` is legal for its origin (ADR §4.5).
///
/// `origin: discovered` forces `Retain`: `None` (defaults to `Retain`) and an
/// explicit `Retain` pass; `Delete`/`Orphan` are rejected. `discovered`'s
/// underlying kopia snapshot was never created by the operator, so it must
/// never be the thing that deletes it. `adopted` is the one exception: an
/// adopted row was deliberately re-attached to a `SnapshotPolicy` precisely so
/// GFS retention (and any `deletionPolicy`) governs it like a produced backup —
/// any policy is allowed. `replicated` copies are likewise operator-managed
/// (the replication run minted the dest-side manifest AND the CR, stamping
/// `deletionPolicy: Delete` at create), so any policy is allowed there too.
/// `scheduled`/`manual` are unchanged (any policy).
pub fn validate_backup_deletion_policy(
    origin: crate::snapshot::Origin,
    policy: Option<crate::common::DeletionPolicy>,
) -> ValidationResult {
    use crate::common::DeletionPolicy;
    use crate::snapshot::Origin;
    match origin {
        Origin::Discovered => match policy {
            None | Some(DeletionPolicy::Retain) => Ok(()),
            Some(other) => Err(SnapshotError::DiscoveredMustRetain {
                got: format!("{other:?}"),
            }
            .into()),
        },
        Origin::Adopted | Origin::Scheduled | Origin::Manual | Origin::Replicated => Ok(()),
    }
}

/// `origin: discovered` Snapshots carry an empty spec; a stamped cascade
/// policy on one is meaningless (their owner is a repository, not a schedule)
/// and forbidden, like a non-Retain deletionPolicy. `origin: adopted` is
/// forbidden for the same reason: an adopted row's owner is the
/// `SnapshotPolicy` it was re-attached to, never a `SnapshotSchedule`. So is
/// `origin: replicated`: a copy CR belongs to its `SnapshotReplication`, and
/// no `SnapshotSchedule` ever fires (or cascades onto) one.
pub fn validate_backup_on_schedule_delete(
    origin: Origin,
    value: Option<ScheduleDeletePolicy>,
) -> ValidationResult {
    match origin {
        Origin::Discovered | Origin::Adopted | Origin::Replicated => match value {
            None => Ok(()),
            Some(v) => Err(SnapshotError::DiscoveredCannotSetOnScheduleDelete {
                origin: origin.label_value(),
                got: format!("{v:?}"),
            }
            .into()),
        },
        Origin::Scheduled | Origin::Manual => Ok(()),
    }
}
