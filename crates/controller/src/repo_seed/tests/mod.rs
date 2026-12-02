use super::*;

// Formerly in scope via the flat `repo_seed.rs`.

use kopiur_api::backend::Backend;
use kopiur_api::common::RepositoryKind;
use kopiur_api::seed::{SeedMode, SeedSpec, SeedStatus};
use kopiur_mover::bootstrap::SeedOutcome;
use kopiur_mover::workspec::SeedConnectSource;

use super::context::SeedSourceRepository;
use super::messages::{
    bare_path_seed_source_message, migrate_source_backend_park, seed_mount_path_collision_message,
    seed_source_auth_conflict_message, seed_source_same_storage_message,
    waiting_for_seed_source_message,
};
use super::plan::seed_op_for;
use crate::io::{self, ResolvedRepository};
use crate::jobs::JobLimits;
use kopiur_api::common::Encryption;
use kopiur_mover::workspec::{PolicyCopyModeSpec, RepositoryConnect, SeedModeSpec};
mod conditions;
mod park_messages;
mod seed_op_payload;
mod seed_plan;
mod success_fold;

/// Build a `SeedSpec` the way the apiserver hands one over: a JSON value
/// (what a decoded CR body is) into the typed struct. Never YAML
/// straight into a typed value — `from.backend` is an externally-tagged
/// enum, and only the JSON path decodes it the way the cluster does.
fn seed_spec(v: serde_json::Value) -> SeedSpec {
    serde_json::from_value(v).expect("typed")
}

fn s3(bucket: &str) -> Backend {
    serde_json::from_value(serde_json::json!({ "s3": { "bucket": bucket } })).expect("backend")
}
