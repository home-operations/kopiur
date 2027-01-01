use super::*;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;
use std::time::Duration;

use kopiur_api::common::{NamespaceDeletePolicy, RepositoryKind, RepositoryRef};
use kopiur_mover::workspec::SnapshotAnchor;

use crate::snapshot::plan::OwnerState;
use kopiur_api::snapshot::SnapshotSpec;
use kopiur_api::{DeletionPolicy, Snapshot};

// --- member_disposition matrix ---

use crate::metrics::BatchJobOutcome;
mod breaker_and_requeue;
mod claims;
mod fire_decision;
mod fire_eligibility;
mod job_lifecycle;
mod job_naming;
mod namespace_teardown;
mod pending_members;
mod repo_keys;
mod server;

fn repo(kind: RepositoryKind, ns: Option<&str>, name: &str) -> RepositoryRef {
    RepositoryRef {
        kind,
        name: name.to_string(),
        namespace: ns.map(str::to_string),
    }
}

// --- pending_members -------------------------------------------------

const KEY: &str = "repository:backups/nas";

fn repo_ref() -> RepositoryRef {
    repo(RepositoryKind::Repository, Some("backups"), "nas")
}

/// A `Snapshot` fixture shaped for the `pending_members` filter matrix.
#[allow(clippy::too_many_arguments)]
fn member_fixture(
    name: &str,
    deleting: bool,
    has_finalizer: bool,
    policy: Option<DeletionPolicy>,
    skip: bool,
    pruned: bool,
    has_snapshot_id: bool,
    pinned_repo: Option<RepositoryRef>,
) -> Snapshot {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
    use kopiur_api::consts::{PRUNED_BY_ANNOTATION, SKIP_SNAPSHOT_CLEANUP_ANNOTATION};
    use kopiur_api::snapshot::{PrunedBy, ResolvedSnapshot, SnapshotInfo, SnapshotStatus};

    let mut backup = Snapshot::new(
        name,
        SnapshotSpec {
            repository: None,
            source: None,
            policy_ref: None,
            tags: None,
            failure_policy: None,
            deletion_policy: policy,
            on_schedule_delete: None,
            pin: false,
            mover: None,
            description: None,
        },
    );
    backup.metadata.namespace = Some("media".into());
    backup.metadata.uid = Some(format!("uid-{name}"));
    if has_finalizer {
        backup.metadata.finalizers =
            Some(vec![crate::consts::SNAPSHOT_CLEANUP_FINALIZER.to_string()]);
    }
    if deleting {
        backup.metadata.deletion_timestamp = Some(Time(
            k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap(),
        ));
    }
    let mut annotations = BTreeMap::new();
    if skip {
        annotations.insert(SKIP_SNAPSHOT_CLEANUP_ANNOTATION.to_string(), "true".into());
    }
    if pruned {
        annotations.insert(
            PRUNED_BY_ANNOTATION.to_string(),
            PrunedBy::Retention.annotation_value().to_string(),
        );
    }
    backup.metadata.annotations = Some(annotations);

    backup.status = Some(SnapshotStatus {
        snapshot: has_snapshot_id.then(|| SnapshotInfo {
            kopia_snapshot_id: format!("k-{name}"),
            identity: kopiur_api::common::ResolvedIdentity {
                username: "u".into(),
                hostname: "h".into(),
                source_path: Some("/data".into()),
            },
            description: None,
        }),
        resolved: Some(ResolvedSnapshot {
            repository: pinned_repo,
            sources: vec![],
            credential_projection: None,
            cache: None,
        }),
        ..Default::default()
    });
    backup
}

fn alive(_: &Snapshot) -> OwnerState {
    OwnerState::NoScheduleOwner
}

// --- fireable_members --------------------------------------------------

fn member(uid: &str, secs: i64) -> PendingMember {
    PendingMember {
        namespace: "media".into(),
        name: uid.into(),
        uid: uid.into(),
        snapshot_id: format!("k-{uid}"),
        anchor: SnapshotAnchor::default(),
        owned_elsewhere: Vec::new(),
        external: true,
        deletion_timestamp: chrono::DateTime::from_timestamp(secs, 0).unwrap(),
        // Defaults for the pre-existing (non-fire-eligibility) tests: a
        // pinned, non-schedule-owned member matches the repo key and passes
        // the pin/schedule fire-path filters. `fire_eligible` tests below
        // override these per case.
        pinned: true,
        schedule_owned: false,
    }
}
