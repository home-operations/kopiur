#![warn(missing_docs)]
#![doc = include_str!("../README.md")]

pub mod client;
pub mod env;
pub mod error;
pub mod humanize;
pub mod model;
pub mod selection;
pub mod session;
#[cfg(all(unix, any(test, feature = "testutil")))]
pub mod testutil;

pub use client::{
    CacheTuning, ConnectOptions, ConnectSpec, CreateOptions, DEFAULT_STDIN_FINALIZE_TIMEOUT,
    DirectClient, DirectReadClient, DirectRoute, KopiaClient, KopiaClientBuilder, MaintenanceMode,
    MigrateReport, MigrateSources, PolicyArgs, PolicyInt, ReadSession, RestoreOptions, Route,
    STDIN_FINALIZE_GRACE, ServerAuthMode, ServerClient, ServerConnect, ServerReadClient,
    ServerRoute, ServerStartSpec, SnapshotCreateOptions, SnapshotMigrateOptions, SnapshotPathKind,
    StdinOutcome, StdinSnapshot, StdinWriter, SyncToOptions, ThrottleArgs, VerifyOptions,
    WriteSession, policy_replace_argv, policy_set_argv, restore_path_target, snapshot_create_argv,
    split_policy_scopes,
};
pub use error::{
    KopiaError, KopiaErrorClass, ServerDenial, notfound_is_uninitialized,
    snapshot_skipped_unchanged,
};
pub use humanize::{exit_code_desc, humanize_tail};
pub use model::{
    BlobRetention, CleanupLogsStats, CleanupSupersededIndexesStats, ClientOptions, ContentFormat,
    DeleteUnreferencedPacksStats, DirEntry, DirManifest, DirSummary, DirSummaryLite, EntryError,
    IndexBlobEntry, MaintenanceCadence, MaintenanceInfo, MaintenanceRun, MaintenanceRunExtra,
    MaintenanceSchedule, PolicyEntry, PolicyRetention, RepositoryStatus, RootEntry,
    SnapshotCreateOutcome, SnapshotCreateResult, SnapshotListEntry, SnapshotSource, SnapshotStats,
    StorageInfo, partition_incomplete, reclaimed_bytes_since, user_tags,
};
pub use selection::{filter_as_of, pick_offset};
pub use session::{InvalidObjectId, ObjectId, SessionCmd};
