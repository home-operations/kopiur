//! Building the adopted `Snapshot` row for a candidate (inv. 4/5): its name,
//! labels, spec, metadata (no ownerReferences) and status, plus the shared
//! `deletionPolicy` resolver the retention gate also uses. **Pure.**

use std::collections::BTreeMap;

use kube::ResourceExt;

use kopiur_api::common::{DeletionPolicy, PolicyRef};
use kopiur_api::snapshot::{ResolvedSnapshot, SnapshotInfo, SnapshotSpec, SnapshotStatus};
use kopiur_api::{Origin, Snapshot, SnapshotPhase, SnapshotPolicy};

use super::AdoptionCandidate;
#[cfg(doc)]
use super::AdoptionRetentionGate;
use crate::consts::{CONFIG_LABEL, ORIGIN_LABEL, REPOSITORY_UID_LABEL, SNAPSHOT_ID_LABEL};

/// Build the adopted `Snapshot` (spec + metadata) and its `status` for a
/// candidate, in the `policy`'s namespace. **Pure.** The status is returned
/// separately so the caller creates the CR then PATCHes the status subresource.
///
/// - **Name**: `<policy>-adopted-<first16(snapshot_id)>-<hash8(snapshot_id)>`,
///   length-capped by [`crate::naming::capped_name`]. The first-16 prefix is
///   kept for human correlation with the kopia id; the trailing
///   [`crate::naming::short_hash`] of the FULL id makes the name
///   collision-free even when two ids in the same policy share a ≥16-char
///   prefix (two ids differing only after char 16 previously minted the SAME
///   name — see the `adopted_row_matches_candidate` name-collision guard in
///   `snapshot_policy/adopt.rs`, which this fix makes unreachable for that case).
/// - **Labels**: mirror the discovered-row set — `origin: adopted`,
///   `SNAPSHOT_ID_LABEL`, `REPOSITORY_UID_LABEL` — plus `CONFIG_LABEL` (the
///   policy name) so retention governs it.
/// - **Spec**: `policyRef` = the policy; `deletionPolicy` =
///   `spec.defaultDeletionPolicy` (else `Delete`); `pin` carried from the
///   candidate; NO `onScheduleDelete`.
/// - **Meta**: NO ownerReferences (inv. 5).
/// - **Status**: `phase: Succeeded`, `origin: Adopted`, the kopia id + identity,
///   timing + stats verbatim, and `resolved.repository` pinned via
///   [`crate::snapshot::pinned_repository_ref`] — the pin that makes deletion,
///   batching, and `produced_ids_for` attribute the row to its repository.
pub fn build_adopted_snapshot(
    policy: &SnapshotPolicy,
    repo_uid: &str,
    candidate: &AdoptionCandidate,
    repo_ref: &kopiur_api::common::RepositoryRef,
) -> (Snapshot, SnapshotStatus) {
    let policy_name = policy.name_any();
    let namespace = policy.namespace().unwrap_or_default();
    let cr_name = adopted_cr_name(&policy_name, &candidate.snapshot_id);

    let mut labels = BTreeMap::new();
    labels.insert(
        ORIGIN_LABEL.to_string(),
        Origin::Adopted.label_value().to_string(),
    );
    // Bounded (#887): the retention population selects `label_value(policy)`.
    labels.insert(
        CONFIG_LABEL.to_string(),
        kopiur_api::naming::label_value(&policy_name),
    );
    labels.insert(SNAPSHOT_ID_LABEL.to_string(), candidate.snapshot_id.clone());
    labels.insert(REPOSITORY_UID_LABEL.to_string(), repo_uid.to_string());

    let deletion_policy = effective_deletion_policy(policy);

    // `repo_ref` is threaded by the caller (pure fn, no error path here): the
    // repository the row was DISCOVERED in. Normalized once and used for both
    // pins below.
    let pinned_repo = crate::snapshot::pinned_repository_ref(repo_ref, &namespace);
    // The mint-time spec pin (#368): stamped only when the policy is
    // multi-repo — the retention buckets key on it, and the row must land in
    // the bucket of the repository it actually lives in. Single-repo adopted
    // rows stay unpinned, byte-identical to the pre-multi-repo wire.
    let spec_pin = kopiur_api::is_multi_repo(&policy.spec).then(|| pinned_repo.clone());

    let mut snapshot = Snapshot::new(
        &cr_name,
        SnapshotSpec {
            repository: spec_pin,
            source: None,
            policy_ref: Some(PolicyRef {
                name: policy_name.clone(),
                namespace: None,
            }),
            tags: None,
            failure_policy: None,
            deletion_policy: Some(deletion_policy),
            // Adopted rows have no owning schedule.
            on_schedule_delete: None,
            pin: candidate.pinned,
            mover: None,
            description: None,
        },
    );
    // NO ownerReferences (inv. 5).
    snapshot.metadata = crate::io::child_meta(&cr_name, &namespace, labels, None);

    let status = SnapshotStatus {
        phase: Some(SnapshotPhase::Succeeded),
        origin: Some(Origin::Adopted),
        snapshot: Some(SnapshotInfo {
            kopia_snapshot_id: candidate.snapshot_id.clone(),
            identity: candidate.identity.clone(),
            description: candidate.description.clone(),
        }),
        timing: candidate.timing.clone(),
        stats: candidate.stats.clone(),
        recorded: candidate.recorded.clone(),
        resolved: Some(ResolvedSnapshot {
            repository: Some(pinned_repo),
            sources: Vec::new(),
            // Pin the recipe's projection opt-in like a produced row, so the
            // deletion path re-projects credentials correctly (never reads the
            // adopted row as "predates the pin").
            credential_projection: Some(crate::snapshot::projection_to_pin(policy)),
            // No mover ran for an adopted row, so no cache budgets were resolved.
            cache: None,
        }),
        ..Default::default()
    };

    (snapshot, status)
}

/// The name the adopted `Snapshot` CR for `snapshot_id` gets:
/// `<policy>-adopted-<first16(id)>-<hash8(full id)>`, length-capped. The
/// first-16 prefix keeps human correlation with the kopia id; the trailing
/// hash of the FULL id keeps names distinct for ids sharing a ≥16-char prefix.
/// Shared by [`build_adopted_snapshot`] and the retention gate's candidate
/// views (inv. 8 tie-break determinism) — keep them on this one helper.
pub fn adopted_cr_name(policy_name: &str, snapshot_id: &str) -> String {
    let short: String = snapshot_id.chars().take(16).collect();
    let hash = crate::naming::short_hash(snapshot_id);
    crate::naming::capped_name(&format!("{policy_name}-adopted-{short}-{hash}"))
}

/// The `deletionPolicy` an adopted row will carry: the policy's
/// `spec.defaultDeletionPolicy`, else `Delete`. One resolver shared by
/// [`build_adopted_snapshot`] and [`AdoptionRetentionGate::deletion_policy`]
/// so the builder and the gate can never disagree on which convergence regime
/// (inv. 8) applies.
pub fn effective_deletion_policy(policy: &SnapshotPolicy) -> DeletionPolicy {
    policy
        .spec
        .default_deletion_policy
        .unwrap_or(DeletionPolicy::Delete)
}
