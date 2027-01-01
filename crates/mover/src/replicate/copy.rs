//! The pure copy-CR layer: the dest-side copy `Snapshot` CR's name, repository
//! refs, and full spec/status, plus the correspondence set the reconciliation
//! wave executes.

use std::collections::{BTreeMap, BTreeSet};

use kopiur_api::common::{DeletionPolicy, RepositoryKind, RepositoryRef};
use kopiur_api::consts::{
    ORIGIN_LABEL, REPOSITORY_UID_LABEL, SNAPSHOT_ID_LABEL, SNAPSHOT_REPLICATION_LABEL,
    SNAPSHOT_REPLICATION_NAME_ANNOTATION,
};
use kopiur_api::naming::{capped_name, short_hash};
use kopiur_api::recorded::truncate_utf8;
use kopiur_api::snapshot::{
    CopiedFrom, Origin, ResolvedSnapshot, Snapshot, SnapshotInfo, SnapshotPhase, SnapshotSpec,
    SnapshotStatus,
};
use kopiur_api::{SnapshotStats, SnapshotTiming};
use kopiur_kopia::SnapshotListEntry;

use crate::resolve::resolved_identity_of;
use crate::workspec::{ReplicationRepositoryRef, ReplicationSourceRef};

use super::damage::unreadable_in_copy;
use super::select::complete;
use super::{IdentityTriple, SnapKey, entry_triple};

/// The name the dest-side copy `Snapshot` CR for `dest_manifest_id` gets:
/// `<replication>-copy-<first16(id)>-<hash8(full id)>`, length-capped —
/// mirroring the adoption naming pattern (`adopted_cr_name`): the first-16
/// prefix keeps human correlation with the kopia id, the trailing hash of the
/// FULL id keeps names distinct for ids sharing a ≥16-char prefix, and the
/// determinism is what makes the SSA reconciliation resumable.
pub fn copy_cr_name(repl_name: &str, dest_manifest_id: &str) -> String {
    let short: String = dest_manifest_id.chars().take(16).collect();
    let hash = short_hash(dest_manifest_id);
    capped_name(&format!("{repl_name}-copy-{short}-{hash}"))
}

/// Parse the wire `kind` string back to the api enum. The controller writes it
/// from `RepositoryKind`'s serde value, so both sides agree within one
/// operator version; anything unrecognized falls back to the namespaced
/// `Repository` (the enum's own serde default) rather than failing a run that
/// already copied data.
fn parse_repo_kind(kind: &str) -> RepositoryKind {
    match kind {
        "ClusterRepository" => RepositoryKind::ClusterRepository,
        _ => RepositoryKind::Repository,
    }
}

/// The api `RepositoryRef` for the wire destination block.
pub fn dest_repository_ref(dest: &ReplicationRepositoryRef) -> RepositoryRef {
    RepositoryRef {
        kind: parse_repo_kind(&dest.kind),
        name: dest.name.clone(),
        namespace: dest.namespace.clone(),
    }
}

/// The api `RepositoryRef` for the wire source block.
pub fn source_repository_ref(source: &ReplicationSourceRef) -> RepositoryRef {
    RepositoryRef {
        kind: parse_repo_kind(&source.kind),
        name: source.name.clone(),
        namespace: source.namespace.clone(),
    }
}

/// A foreign-writer-controlled description, truncated to 1024 bytes on a char
/// boundary (the same rule discovered rows apply) — it must never fail the CR
/// write. Empty ⇒ elided.
fn truncated_description(s: &str) -> Option<String> {
    if s.is_empty() {
        return None;
    }
    const MAX: usize = 1024;
    Some(truncate_utf8(s, MAX).to_string())
}

/// Build the dest-side copy `Snapshot` CR (spec + metadata) and its status for
/// one migrated manifest, in the replication CR's namespace. **Pure.** The
/// status is returned separately because create/apply strips `.status` — the
/// caller applies the CR, then PATCHes the status subresource with ONE atomic
/// body (kopiaSnapshotID + resolved.repository + copiedFrom together, closing
/// the unpinned breaker/deletion window).
///
/// - **Labels at birth**: `origin: replicated`, `SNAPSHOT_ID_LABEL` = the
///   DESTINATION manifest id, `REPOSITORY_UID_LABEL` = the destination repo
///   CR's uid, `SNAPSHOT_REPLICATION_LABEL` = the replication CR's name,
///   bounded (the three-label conjunction is the pruning candidate set).
/// - **Annotation at birth**: `SNAPSHOT_REPLICATION_NAME_ANNOTATION` = the
///   replication CR's FULL name, which the pruning pass requires of every
///   candidate before it deletes (the bounded label is not unique).
/// - **Spec**: `repository` = the destination ref stamped at create (the
///   cross-feature contract), `policyRef: None` (never a policy child),
///   `deletionPolicy: Delete` (the CR owns its migrated manifest).
/// - **Meta**: NO ownerReferences — deleting the SnapshotReplication never
///   deletes copies.
pub fn build_copy_snapshot(
    repl_name: &str,
    namespace: &str,
    dest_repo: &ReplicationRepositoryRef,
    source_repo: &ReplicationSourceRef,
    dest_entry: &SnapshotListEntry,
    source_manifest_id: &str,
    unreadable: u32,
) -> (Snapshot, SnapshotStatus) {
    let cr_name = copy_cr_name(repl_name, &dest_entry.id);
    let dest_ref = dest_repository_ref(dest_repo);

    let mut labels = BTreeMap::new();
    labels.insert(
        ORIGIN_LABEL.to_string(),
        Origin::Replicated.label_value().to_string(),
    );
    labels.insert(SNAPSHOT_ID_LABEL.to_string(), dest_entry.id.clone());
    labels.insert(REPOSITORY_UID_LABEL.to_string(), dest_repo.uid.clone());
    // Bounded (#887): the prune LIST (`sync::copy_rows_selector`) selects on
    // this same `label_value`, identical to the name when it fits 63 chars.
    labels.insert(
        SNAPSHOT_REPLICATION_LABEL.to_string(),
        kopiur_api::naming::label_value(repl_name),
    );

    let mut snapshot = Snapshot::new(
        &cr_name,
        SnapshotSpec {
            policy_ref: None,
            repository: Some(dest_ref.clone()),
            source: None,
            tags: None,
            failure_policy: None,
            deletion_policy: Some(DeletionPolicy::Delete),
            on_schedule_delete: None,
            pin: false,
            description: None,
            // A replication copy CR runs no mover of its own — it records an
            // already-existing destination-side snapshot.
            mover: None,
        },
    );
    snapshot.metadata.name = Some(cr_name);
    snapshot.metadata.namespace = Some(namespace.to_string());
    snapshot.metadata.labels = Some(labels);
    // The label above is bounded and so not unique; the full name here is what
    // the pruning pass checks before it deletes (`prune::copy_owned_by`).
    snapshot.metadata.annotations = Some(BTreeMap::from([(
        SNAPSHOT_REPLICATION_NAME_ANNOTATION.to_string(),
        repl_name.to_string(),
    )]));
    // NO ownerReferences: deleting the SnapshotReplication CR never deletes
    // the copies (they are catalog history, owned by their own finalizer).

    let identity = resolved_identity_of(&dest_entry.source);
    let size = dest_entry.stats.total_size;
    let status = SnapshotStatus {
        phase: Some(SnapshotPhase::Succeeded),
        origin: Some(Origin::Replicated),
        snapshot: Some(SnapshotInfo {
            kopia_snapshot_id: dest_entry.id.clone(),
            identity,
            description: truncated_description(&dest_entry.description),
        }),
        timing: Some(SnapshotTiming {
            start_time: Some(dest_entry.start_time.to_rfc3339()),
            end_time: Some(dest_entry.end_time.to_rfc3339()),
            duration_seconds: Some((dest_entry.end_time - dest_entry.start_time).num_seconds()),
        }),
        stats: (size > 0).then(|| SnapshotStats {
            size_bytes: Some(i64::try_from(size).unwrap_or(i64::MAX)),
            ..Default::default()
        }),
        resolved: Some(ResolvedSnapshot {
            repository: Some(dest_ref),
            sources: Vec::new(),
            credential_projection: None,
            cache: None,
        }),
        copied_from: Some(CopiedFrom {
            repository: source_repository_ref(source_repo),
            source_manifest_id: source_manifest_id.to_string(),
            start_time: dest_entry.start_time.to_rfc3339(),
            unreadable_entries: (unreadable > 0).then_some(unreadable),
        }),
        ..Default::default()
    };
    (snapshot, status)
}

// --- pruning selection (pure) -----------------------------------------------

/// One entry of the full correspondence set: a destination manifest of a
/// selected identity that is present in the source set, plus the SOURCE
/// manifest id it corresponds to (matched on `(identity, startTime)`).
#[derive(Debug, Clone)]
pub struct CopyCorrespondence {
    /// The destination listing entry.
    pub dest_entry: SnapshotListEntry,
    /// The source manifest id for `status.copiedFrom.sourceManifestId`.
    pub source_manifest_id: String,
    /// How many files and directories the copy lacks ([`super::DamagedCopy`]).
    pub unreadable: u32,
}

/// Build the full correspondence set from the dest-after listing: every dest
/// manifest whose identity is selected AND whose `(identity, startTime)`
/// exists in the source listing (matched back to the source manifest id).
/// Pure. Runs over the FULL set every run — not the just-migrated delta — so a
/// mover that died between migrate and CR creation heals on the next run.
pub fn correspondence_set(
    source: &[SnapshotListEntry],
    selected: &BTreeSet<IdentityTriple>,
    dest_after: &[SnapshotListEntry],
) -> Vec<CopyCorrespondence> {
    let originals: BTreeMap<SnapKey, &SnapshotListEntry> = complete(source)
        .map(|e| ((entry_triple(e), e.start_time), e))
        .collect();
    complete(dest_after)
        .filter(|e| selected.contains(&entry_triple(e)))
        .filter_map(|e| {
            let original = originals.get(&(entry_triple(e), e.start_time))?;
            Some(CopyCorrespondence {
                dest_entry: e.clone(),
                source_manifest_id: original.id.clone(),
                unreadable: unreadable_in_copy(original, e),
            })
        })
        .collect()
}
