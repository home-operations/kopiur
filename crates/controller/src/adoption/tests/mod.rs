use super::*;
// Imports the module root carried before the builder moved to `build`.
use crate::consts::{CONFIG_LABEL, SNAPSHOT_ID_LABEL};
use kopiur_api::snapshot::{SnapshotInfo, SnapshotSpec, SnapshotStatus};
use kopiur_api::{SnapshotPhase, SnapshotPolicy};
use std::collections::BTreeMap;

use kopiur_api::common::RepositoryKind;

use kopiur_api::snapshot_policy::SnapshotPolicySpec;

/// An all-default (empty) `SnapshotSpec` (the type derives no `Default`).
fn empty_spec() -> SnapshotSpec {
    serde_json::from_value(serde_json::json!({})).unwrap()
}

fn identity(user: &str, host: &str, path: Option<&str>) -> ResolvedIdentity {
    ResolvedIdentity {
        username: user.into(),
        hostname: host.into(),
        source_path: path.map(String::from),
    }
}

/// A discovered `Snapshot` CR fixture: labels + status carrying id/identity.
fn discovered_row(repo_uid: &str, name: &str, id: &str, ident: ResolvedIdentity) -> Snapshot {
    let mut labels = BTreeMap::new();
    labels.insert(ORIGIN_LABEL.to_string(), "discovered".to_string());
    labels.insert(REPOSITORY_UID_LABEL.to_string(), repo_uid.to_string());
    labels.insert(SNAPSHOT_ID_LABEL.to_string(), id.to_string());
    let mut s = Snapshot::new(name, empty_spec());
    s.metadata.namespace = Some("disc-ns".to_string());
    s.metadata.labels = Some(labels);
    s.status = Some(SnapshotStatus {
        phase: Some(SnapshotPhase::Discovered),
        origin: Some(Origin::Discovered),
        snapshot: Some(SnapshotInfo {
            kopia_snapshot_id: id.to_string(),
            identity: ident,
            description: None,
        }),
        timing: Some(SnapshotTiming {
            start_time: Some("2026-01-01T00:00:00Z".into()),
            end_time: Some("2026-01-01T00:01:00Z".into()),
            duration_seconds: Some(60),
        }),
        stats: Some(SnapshotStats {
            size_bytes: Some(1234),
            ..Default::default()
        }),
        ..Default::default()
    });
    s
}

fn candidate(id: &str, ident: ResolvedIdentity, pinned: bool) -> AdoptionCandidate {
    AdoptionCandidate {
        namespace: "disc-ns".into(),
        name: format!("row-{id}"),
        snapshot_id: id.into(),
        identity: ident,
        timing: None,
        stats: None,
        pinned,
        recorded: None,
        description: None,
    }
}

/// A Delete/no-retention gate — the regime in which invariant 8 never
/// withholds anything, so the legacy truth tables hold unchanged.
fn delete_gate() -> AdoptionRetentionGate<'static> {
    AdoptionRetentionGate {
        retention: None,
        deletion_policy: DeletionPolicy::Delete,
        own_views: &[],
        policy_name: "pol",
    }
}

/// `id` as it adopts from direct storage.
fn on_direct(id: &ResolvedIdentity) -> PolicyIdentity {
    PolicyIdentity::new(&crate::test_fixtures::direct_repo().route().unwrap(), id).unwrap()
}

fn adopt_plan(
    policy_identity: &ResolvedIdentity,
    repo_cluster: Option<&str>,
    candidates: Vec<AdoptionCandidate>,
    own: &BTreeSet<String>,
    has_history: bool,
    requested: Option<&str>,
) -> AdoptionPlan {
    plan_adoption(
        SnapshotAdoption::Adopt,
        &on_direct(policy_identity),
        repo_cluster,
        candidates,
        &AdoptionHistory {
            own_snapshot_ids: own,
            has_history,
            scan_requested_identity: requested,
        },
        &delete_gate(),
    )
}

mod adopted_snapshot;
mod candidates;
mod golden_direct;
mod identity_matching;
mod recorded_names;
mod repository_access;
mod retention_gating;
mod stream_identity;
