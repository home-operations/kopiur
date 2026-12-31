use super::*;

use crate::flow::bootstrap::init::bootstrap_declined;
use crate::flow::cache::{cache_root_of, scrub_cache_volume_root, scrub_legacy_cache_volume};
use crate::flow::connect::{
    ConnectFailure, PreparedConnect, apply_repository_throttle, open_and_throttle,
};
use crate::flow::delete::{BatchScope, delete_batch, delete_one};
use crate::flow::generic::{run_operation, run_to_terminal, wants_log_only_reporter};
use crate::flow::heal::live_id_for_heal;
use crate::flow::restore::partial::{
    TargetPrep, check_selected_target, missing_selection_paths, restore_selected_paths,
};
use crate::flow::restore::resolve::{parse_as_of, pick_selected};
use crate::flow::restore::{
    anchor_source_filter, restore_stream, restore_with_heal, root_object_of, stream_root_object,
};
use crate::flow::verify::report_verify_terminal;
use kopiur_kopia::{ConnectSpec, DirectReadClient, KopiaError, KopiaErrorClass, SnapshotPathKind};
use kopiur_mover::batch_delete::{HealRefusal, anchor_self_heal_allowed};
use kopiur_mover::bootstrap::{
    BootstrapInitAction, BootstrapResult, CreateGrant, bootstrap_init_action,
};
use kopiur_mover::error::{KopiaOp, MoverError, RestoreError, VerifyError};
use kopiur_mover::status::{StatusReporter, StatusUpdate, snapshot_replicate_failed_body};
use kopiur_mover::two_repo::{probe_persisted_password, seed_probe_failure};
use kopiur_mover::workspec::{
    self, BootstrapRepositoryOp, KOPIA_KEEP_MAX, RepositoryAccess, RestoreOp, RestoreSelection,
    RestoreSelector, SnapshotAnchor, SnapshotDeleteBatchOp, SnapshotDeleteItem, SnapshotDeleteOp,
    ThrottleSpec, identity_retention_policy,
};

mod bootstrap_declined;
mod cache_volume;
mod delete_batch_reporting;
mod identity_retention;
mod override_source;
mod restore_run_record;
mod restore_selection;
mod result_configmap;
#[cfg(unix)]
mod server_bootstrap;
#[cfg(unix)]
mod server_deletes;
#[cfg(unix)]
mod server_runs;
#[cfg(unix)]
mod server_visibility;
mod session_ready;
mod stream_restore;
mod terminal_reports;
mod verify_coverage;

// --- #374: the repository throttle every own-connect flow now applies ---

#[cfg(unix)]
mod throttle_tests;

// --- delete_one / delete_batch against a fake kopia binary ---
#[cfg(unix)]
mod delete_shim_tests;

// --- a fake kopia binary, shared by the shim-driven test modules below ---
//
// The shared `kopiur_kopia::testutil` shim: a tiny shell script stands in for
// kopia so a code path is exercised through the real `KopiaClient` subprocess
// path with no real kopia binary. `Shim::client()` points a client at it.
#[cfg(unix)]
use kopiur_kopia::testutil::{Shim, shim};

fn anchor_without_start_time(source_path: &str) -> SnapshotAnchor {
    SnapshotAnchor {
        source_path: source_path.into(),
        start_time: None,
        username: None,
        hostname: None,
    }
}

fn anchor_with_start_time(source_path: &str, start_time: &str) -> SnapshotAnchor {
    SnapshotAnchor {
        source_path: source_path.into(),
        start_time: Some(start_time.into()),
        username: None,
        hostname: None,
    }
}
