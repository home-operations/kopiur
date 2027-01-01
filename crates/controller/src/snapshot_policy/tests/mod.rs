use super::*;
// The reconciler's responsibility modules (pre-split, these items all lived in
// the module root this file globs).
use super::adopt::*;
use super::cache_reset::*;
use super::cascade::*;
use super::identity::*;
use super::readiness::*;
use super::retention::*;
use super::status::*;
use super::verify_fold::*;
use super::verify_schedule::*;
use crate::io;
use chrono::TimeZone;
use chrono::{DateTime, Utc};
use kopiur_api::common::ResolvedIdentity;
use kopiur_api::common::{PolicyDeletePolicy, RepositoryRef, Retention};
use kopiur_api::snapshot::PrunedBy;
use kopiur_api::snapshot::{SnapshotInfo, SnapshotSpec, SnapshotStatus, SnapshotTiming};
use kopiur_api::{Origin, SnapshotPhase};
use kopiur_api::{Snapshot, SnapshotPolicy};
use std::collections::{BTreeMap, BTreeSet};

// -- mock-client harness (the shared `kopiur_testkit` clients) ---

use http::StatusCode;
mod adoption;
mod cache_reset;
mod failure_history;
mod fan_out;
mod golden_direct;
mod label_values;
mod multi_repo;
mod policy_cascade;
mod provenance;
mod prune_guard;
mod ready_gate;
mod recorded_names;
mod retention_buckets;
mod run_outcome;
mod stream_identity;
mod trigger;
mod trigger_child;
mod trigger_lost;
mod trigger_mint;
mod verification_status;
mod verify_grid;
mod verify_queue;
mod verify_queue_write;

/// No run has completed and nothing is triggered — the default-mode
/// run-outcome input for tests that are not about #871.
static NO_RUN: crate::run_outcome::RunHealth = crate::run_outcome::RunHealth {
    verdict: None,
    streak: 0,
    detail: String::new(),
};
static TRIGGER_CLEAR: crate::run_outcome::TriggerGate = crate::run_outcome::TriggerGate::Clear;

/// A fold with no cells and no `foldedAt` — writes no `runOutcome`.
fn no_runs_fold() -> super::run_outcome::PolicyRunFold {
    super::run_outcome::PolicyRunFold {
        cells: Vec::new(),
        folded_at: None,
        health: NO_RUN.clone(),
    }
}

fn reconciled_runs() -> PolicyRunReadiness<'static> {
    PolicyRunReadiness {
        readiness: Default::default(),
        health: &NO_RUN,
        trigger: &TRIGGER_CLEAR,
    }
}

fn at(y: i32, mo: u32, d: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, mo, d, 2, 0, 0).single().unwrap()
}

fn succeeded_backup(name: &str, end: DateTime<Utc>) -> Snapshot {
    let mut b = Snapshot::new(
        name,
        SnapshotSpec {
            repository: None,
            source: None,
            policy_ref: None,
            tags: None,
            failure_policy: None,
            deletion_policy: None,
            on_schedule_delete: None,
            pin: false,
            mover: None,
            description: None,
        },
    );
    b.status = Some(SnapshotStatus {
        phase: Some(SnapshotPhase::Succeeded),
        origin: Some(Origin::Scheduled),
        timing: Some(SnapshotTiming {
            start_time: None,
            end_time: Some(end.to_rfc3339()),
            duration_seconds: None,
        }),
        snapshot: Some(SnapshotInfo {
            kopia_snapshot_id: format!("snap-{name}"),
            identity: ResolvedIdentity {
                username: "u".into(),
                hostname: "h".into(),
                source_path: Some("/d".into()),
            },
            description: None,
        }),
        ..Default::default()
    });
    b
}

fn failed_backup(name: &str, end: DateTime<Utc>) -> Snapshot {
    let mut b = succeeded_backup(name, end);
    if let Some(s) = b.status.as_mut() {
        s.phase = Some(SnapshotPhase::Failed);
        s.snapshot = None;
    }
    b
}

fn unchanged_backup(name: &str, end: DateTime<Utc>) -> Snapshot {
    // What the mover actually writes for a deduped run: a terminal phase and
    // real timing, but NO `status.snapshot` — it owns no kopia manifest.
    let mut b = succeeded_backup(name, end);
    if let Some(s) = b.status.as_mut() {
        s.phase = Some(SnapshotPhase::Unchanged);
        s.snapshot = None;
    }
    b
}

fn policy(latest: Option<u32>, daily: Option<u32>) -> Retention {
    Retention {
        keep_latest: latest,
        keep_daily: daily,
        ..Default::default()
    }
}

/// Mark a Snapshot terminating, optionally with a valid `pruned-by` stamp.
fn terminating(mut b: Snapshot, pruned: bool) -> Snapshot {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
    b.metadata.deletion_timestamp = Some(Time(
        k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap(),
    ));
    if pruned {
        let mut ann = BTreeMap::new();
        ann.insert(
            kopiur_api::consts::PRUNED_BY_ANNOTATION.to_string(),
            PrunedBy::Retention.annotation_value().to_string(),
        );
        b.metadata.annotations = Some(ann);
    }
    b
}

// -- plan_policy_cascade (pure decision layer; executed by the M3 finalizer) --

/// A `Succeeded` Snapshot with the given `origin` (status-first, matching
/// `resolve_origin`'s precedence).
fn backup_with_origin(name: &str, origin: Origin) -> Snapshot {
    let mut b = succeeded_backup(name, at(2026, 5, 24));
    if let Some(s) = b.status.as_mut() {
        s.origin = Some(origin);
    }
    b
}

// --- multi-repo retention bucketing + the spec-pin backfill (#368) -------

/// Pin a mint-time `spec.repository` onto a fixture row (normalized form,
/// as mint stamps it).
fn pin(mut b: Snapshot, repo: &str) -> Snapshot {
    b.metadata.namespace = Some("apps".into());
    b.spec.repository = Some(kopiur_api::common::RepositoryRef {
        kind: kopiur_api::common::RepositoryKind::Repository,
        name: repo.into(),
        namespace: Some("apps".into()),
    });
    b
}

fn rref(name: &str) -> RepositoryRef {
    RepositoryRef {
        kind: kopiur_api::common::RepositoryKind::Repository,
        name: name.into(),
        namespace: Some("ns".into()),
    }
}

fn member(tag: &str, path: &str) -> crate::verification::VerifyMember {
    crate::verification::VerifyMember {
        source_path: Some(path.into()),
        member_tag: Some(tag.into()),
    }
}
