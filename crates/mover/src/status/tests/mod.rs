use super::*;
use kopiur_kopia::KopiaErrorClass;

use chrono::{DateTime, Utc};
use kopiur_api::PhaseLabel;
use kopiur_api::common::ResolvedIdentity;
use kopiur_api::restore::{ResolvedRestore, RestorePhase};
use kopiur_api::snapshot::SnapshotInfo;
use kopiur_kopia::{KopiaError, SnapshotCreateResult};

use super::reporter::{pin_resolved_body, resolved_at};
use super::update::{stats_from_result, timing_from_result};
use crate::workspec;

mod failure_block;
mod maintenance_bodies;
mod replication_bodies;
mod snapshot_restore_bodies;
mod verify_bodies;

/// Wire-level `KubeStatusReporter` tests through a mock client
/// (`tower::service_fn`, no cluster): the request PATH is the contract the
/// mover RBAC authorizes, so it is asserted literally.
mod reporter;

/// `KubeStatusReporter::patch_raw`, the raw-body flows' transport (MOV-8).
mod raw_patch;

/// #871: conditions are upserted into the live array, never replaced.
mod conditions_merge;

// --- #443: claim-scoped status bodies ---------------------------------

mod claim_scoped_bodies;

fn ts() -> DateTime<Utc> {
    "2026-06-01T12:00:00Z".parse().unwrap()
}
