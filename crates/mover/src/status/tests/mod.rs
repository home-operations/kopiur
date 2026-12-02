use super::*;
use kopiur_kopia::KopiaErrorClass;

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

// --- #443: claim-scoped status bodies ---------------------------------

mod claim_scoped_bodies;

fn ts() -> DateTime<Utc> {
    "2026-06-01T12:00:00Z".parse().unwrap()
}
