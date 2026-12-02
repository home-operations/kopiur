//! Validators for the snapshot family: the `SnapshotPolicy` recipe
//! ([`validate_backup_config`] and its per-surface checks), the `Snapshot`
//! invocation ([`validate_backup`], `spec.tags`), and the `SnapshotSchedule`
//! ([`validate_backup_schedule`]).

mod backup;
mod hooks;
mod kopia_knobs;
mod policy;
mod schedule;
mod staging;
mod verification;

pub use backup::*;
pub(super) use kopia_knobs::kopia_arg_errors;
pub use policy::*;
pub use schedule::*;
