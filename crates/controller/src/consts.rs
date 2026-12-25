//! Controller-internal string constants: event reasons/actions, single-flight
//! labels, deadlines (ADR §4.5).
//!
//! The *wire-contract* strings (finalizer, origin/config/dedup labels,
//! `managed-by`, kstatus condition types, API version) live in
//! [`kopiur_api::consts`] so external tooling shares one definition; they are
//! re-exported here so controller call sites keep their existing import paths.
//!
//! The **structural gates** — the condition/reason pairs a reconciler stamps
//! when work is blocked on something only a human can change — are likewise
//! `kopiur_api::consts` strings, enumerated as typed rows in
//! [`kopiur_api::gates::STRUCTURAL_GATES`] so the `kubectl kopiur doctor` side
//! of the contract can never fall behind the controller side (#359). Their
//! Event `action` hints ([`ALLOW_PRIVILEGED_MOVER_ACTION`],
//! [`APPLY_GRANT_ACTION`], [`ACKNOWLEDGE_MASS_DELETION_ACTION`]) stay
//! controller-side: they are remediation copy, not wire contract.

pub use kopiur_api::consts::{
    ALLOW_MASS_DELETION_ANNOTATION, ALLOW_REINITIALIZE_ANNOTATION, API_VERSION,
    AWAITING_CLAIM_CONDITION, AWAITING_REPOSITORY_RETRY_REASON, BLOCKED_ON_UNREADABLE_RUN_REASON,
    CONFIG_LABEL, CREDENTIALS_AVAILABLE_CONDITION, DELETION_HELD_CONDITION,
    FANOUT_TOO_LARGE_REASON, INDEX_BLOB_HEALTH_CONDITION, LEGACY_SERVER_OBJECTS_REAPED_CONDITION,
    LEGACY_SERVER_OBJECTS_REAPED_REASON, LEGACY_SERVER_REAP_FAILED_REASON,
    MAINTENANCE_CONFIGURED_CONDITION, MANAGED_BY_LABEL, MANAGED_BY_VALUE,
    MASS_DELETION_BREAKER_REASON, MASS_DELETION_HELD_CONDITION,
    MASS_DELETION_THRESHOLD_EXCEEDED_REASON, MISSING_CA_BUNDLE_REASON, MISSING_CREDENTIALS_REASON,
    MISSING_SERVICE_ACCOUNT_REASON, MOVER_PERMITTED_CONDITION, NOT_WAITING_FOR_VERIFY_SLOT_REASON,
    OP_LABEL, OP_RESTORE, OP_RESTORE_TARGET, ORIGIN_LABEL, PRIVILEGED_MOVER_NOT_PERMITTED_REASON,
    PRIVILEGED_MOVERS_ANNOTATION, READY_CONDITION, RECONCILING_CONDITION,
    REPOSITORIES_READY_CONDITION, REPOSITORY_NOT_READY_REASON, REPOSITORY_READ_ONLY_REASON,
    REPOSITORY_RETRIES_EXHAUSTED_REASON, REPOSITORY_SLOT_AVAILABLE_CONDITION,
    REPOSITORY_SUSPENDED_REASON, REPOSITORY_UID_LABEL, REPOSITORY_WRITABLE_CONDITION,
    RESTORE_REFERENT_AVAILABLE_CONDITION, RESTORE_REFERENT_FOUND_REASON,
    RESTORE_REFERENT_MISSING_REASON, RUN_MODE_ANNOTATION, RUN_REQUESTED_ANNOTATION,
    SCHEDULE_FANOUT_CAPPED_CONDITION, SCHEDULE_LABEL, SCHEDULE_RUNNABLE_CONDITION,
    SKIP_SNAPSHOT_CLEANUP_ANNOTATION, SLOT_ACQUIRED_REASON, SNAPSHOT_CLEANUP_FINALIZER,
    SNAPSHOT_ID_LABEL, SOURCE_PVC_AVAILABLE_CONDITION, SOURCE_PVC_MISSING_REASON,
    STALLED_CONDITION, STREAM_EXEC_ANNOTATION, STREAM_EXEC_NOT_PERMITTED_REASON,
    VERIFICATION_QUEUED_CONDITION, VERIFY_POOL_LABEL, VERIFY_SLOT_ACQUIRED_REASON,
    WAITING_FOR_SLOT_REASON, WAITING_FOR_VERIFY_SLOT_REASON,
};

mod deletion;
mod events;
mod labels;
mod permissions;
mod repository;
mod restore;
mod server;
mod snapshot;

pub use deletion::*;
pub use events::*;
pub use labels::*;
pub use permissions::*;
pub use repository::*;
pub use restore::*;
pub use server::*;
pub use snapshot::*;
