//! Rows for the workload domains (`ReplicationError`, `PolicyError`,
//! `SnapshotError`, `RestoreError`).

use crate::error::{PolicyError, ReplicationError, RestoreError, SnapshotError};

use super::Row;

/// See [`super::Row`].
pub(super) fn rows() -> Vec<Row> {
    vec![
        (
            "DiscoveredMustRetain",
            "Snapshot",
            SnapshotError::DiscoveredMustRetain {
                got: "Delete".to_string(),
            }
            .into(),
            "origin: discovered snapshots must use deletionPolicy: Retain (got \"Delete\"); the operator never deletes snapshots it did not create",
        ),
        (
            "DiscoveredCannotSetOnScheduleDelete",
            "Snapshot",
            SnapshotError::DiscoveredCannotSetOnScheduleDelete {
                origin: "adopted",
                got: "Delete".to_string(),
            }
            .into(),
            "origin: adopted snapshots must not set onScheduleDelete (got \"Delete\") — they have no owning SnapshotSchedule. Fix: remove spec.onScheduleDelete",
        ),
        (
            "RestoreSourceRepositoryRequired",
            "Restore",
            RestoreError::RestoreSourceRepositoryRequired.into(),
            "restore source.identity requires spec.repository to be set (no Snapshot/SnapshotPolicy to derive it from)",
        ),
        (
            "RestoreSelectionPathInvalid",
            "Restore",
            RestoreError::RestoreSelectionPathInvalid {
                index: 2,
                path: "../etc".to_string(),
                reason: "must not contain ..".to_string(),
            }
            .into(),
            "invalid restore selection path spec.selection.paths[2] = \"../etc\": must not contain ... Paths are relative to the snapshot root and '/'-separated, e.g. \"docs/report.odt\" or \"music/album\"",
        ),
        (
            "ReplicationDestinationSameAsSource",
            "Replication",
            ReplicationError::ReplicationDestinationSameAsSource {
                backend: "s3".to_string(),
            }
            .into(),
            "RepositoryReplication destination is the same s3 target as the source repository. Fix: pick a different destination backend",
        ),
        (
            "ReplicationMountPathCollision",
            "Replication",
            ReplicationError::ReplicationMountPathCollision {
                path: "/repo".to_string(),
            }
            .into(),
            "the source and destination filesystem repositories both mount at \"/repo\" in the replication mover pod. Fix: give one a different backend.path (e.g. /repo-dst); this only changes the mount point, not where the data lives",
        ),
        (
            "SnapshotReplicationSelfTarget",
            "Replication",
            ReplicationError::SnapshotReplicationSelfTarget {
                kind: "Repository".to_string(),
                name: "r".to_string(),
            }
            .into(),
            "SnapshotReplication sourceRef and destinationRef both point at Repository \"r\". Fix: point destinationRef at a different repository (typically the off-site one)",
        ),
        (
            "SnapshotReplicationSameStorage",
            "Replication",
            ReplicationError::SnapshotReplicationSameStorage {
                source_ref: "Repository ns/a".to_string(),
                destination_ref: "ClusterRepository b".to_string(),
                backend: "s3".to_string(),
            }
            .into(),
            "SnapshotReplication sourceRef (Repository ns/a) and destinationRef (ClusterRepository b) use the same s3 storage. Fix: point destinationRef at a repository on different storage (typically the off-site one)",
        ),
        (
            "SnapshotReplicationOverlapMirrorSource",
            "Replication",
            ReplicationError::SnapshotReplicationOverlapMirrorSource {
                identities: vec!["u@h1".to_string(), "u@h2".to_string()],
            }
            .into(),
            "spec.selection overlaps 2 destination-side SnapshotPolicy identity(ies) (u@h1, u@h2) that the destination writes directly — with pruning: mirrorSource, a deletion at the source would also delete the destination's own snapshots. Fix: exclude them via spec.selection.identities.exclude, or drop pruning: mirrorSource",
        ),
        (
            "EmptyIdentityMatcher",
            "Replication",
            ReplicationError::EmptyIdentityMatcher {
                field: "SnapshotReplication spec.selection.identities.include[0]".to_string(),
            }
            .into(),
            "identity matcher SnapshotReplication spec.selection.identities.include[0] sets none of username/hostname/sourcePath, so it matches every identity. Fix: set at least one (globs allowed, e.g. username: \"pg-*\"), or remove the matcher",
        ),
        (
            "RetentionKeepsNothing",
            "Replication",
            ReplicationError::RetentionKeepsNothing.into(),
            "spec.pruning.retention sets no keep* count, so every replicated snapshot would be pruned on the next run. Fix: set at least one of keepLatest/keepHourly/keepDaily/keepWeekly/keepMonthly/keepAnnual, or omit pruning to keep copies forever",
        ),
        (
            "PolicyRepositoryExactlyOne",
            "Policy",
            PolicyError::PolicyRepositoryExactlyOne { got: "neither" }.into(),
            "exactly one of spec.repository and spec.repositories must be set (got neither). Fix: set spec.repository for one repository, or spec.repositories to list 1-8",
        ),
        (
            "PolicyRepositoriesDuplicate",
            "Policy",
            PolicyError::PolicyRepositoriesDuplicate {
                key: "Repository/ns/r".to_string(),
                first: 0,
                second: 3,
            }
            .into(),
            "spec.repositories[0] and spec.repositories[3] both name Repository/ns/r. Fix: remove the duplicate entry",
        ),
        (
            "PolicySingleRepositoryRequired",
            "Policy",
            PolicyError::PolicySingleRepositoryRequired.into(),
            "this operation needs a single repository, but the SnapshotPolicy uses spec.repositories. Fix: select the repository explicitly (the Snapshot's spec.repository, or the operation's repository selector)",
        ),
        (
            "PolicyHooksWithRepositories",
            "Policy",
            PolicyError::PolicyHooksWithRepositories.into(),
            "spec.hooks cannot be combined with spec.repositories — the first copy to finish would run the after-snapshot hooks while the others are still reading. Fix: use spec.repository with hooks, plus a SnapshotReplication to copy snapshots to the second repository",
        ),
        (
            "SnapshotPinNotInPolicy",
            "Snapshot",
            SnapshotError::SnapshotPinNotInPolicy {
                pin: "Repository/ns/x".to_string(),
                policy: "p".to_string(),
                valid: "Repository/ns/a, Repository/ns/b".to_string(),
            }
            .into(),
            "Snapshot spec.repository is Repository/ns/x, but SnapshotPolicy `p` does not list it (current: Repository/ns/a, Repository/ns/b). Fix: use a listed repository or add it back to the policy; if the policy changed after this Snapshot was created, delete the Snapshot",
        ),
        (
            "MultiRepoSnapshotUnpinned",
            "Snapshot",
            SnapshotError::MultiRepoSnapshotUnpinned {
                policy: "p".to_string(),
            }
            .into(),
            "Snapshot has no spec.repository, but SnapshotPolicy `p` lists multiple repositories. Fix: create it with `kubectl kopiur snapshot now` or a SnapshotSchedule, which set it for you (delete and recreate an existing one)",
        ),
        (
            "SnapshotRepositoryUnresolvable",
            "Snapshot",
            SnapshotError::SnapshotRepositoryUnresolvable {
                snapshot: "snap-1".to_string(),
            }
            .into(),
            "cannot tell which repository Snapshot `snap-1` belongs to: it has no policyRef, no spec.repository or status.resolved.repository, and no Repository/ClusterRepository owner reference",
        ),
        (
            "RestoreRepositoryNotInPolicy",
            "Restore",
            RestoreError::RestoreRepositoryNotInPolicy {
                given: "Repository/ns/x".to_string(),
                policy: "p".to_string(),
                valid: "Repository/ns/a".to_string(),
            }
            .into(),
            "restore spec.repository Repository/ns/x is not a repository of SnapshotPolicy `p`. Fix: set it to one of: Repository/ns/a, or use a snapshotRef/identity source to restore from elsewhere",
        ),
        (
            "RestoreRepositorySelectionRequired",
            "Restore",
            RestoreError::RestoreRepositorySelectionRequired {
                policy: "p".to_string(),
                valid: "Repository/ns/a, Repository/ns/b".to_string(),
            }
            .into(),
            "SnapshotPolicy `p` lists multiple repositories. Fix: set restore spec.repository to one of: Repository/ns/a, Repository/ns/b",
        ),
    ]
}
