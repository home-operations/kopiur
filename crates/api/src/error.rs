//! Typed validation errors shared by the admission webhook and the controller.
//!
//! Per ADR-0003 §2.2 (principle 8) and the SKILL "one validator, two callers"
//! rule, cross-field validation lives in [`crate::validate`] as pure functions
//! returning these typed errors. The webhook rejects at admission; the controller
//! calls the same functions defensively before reconcile. The error type is the
//! contract between them, so messages must be **actionable** — they end up in a
//! `kubectl apply` rejection and in controller logs verbatim.
//!
//! ## Accumulation vs. fail-fast
//!
//! Per-field helpers (e.g. [`crate::validate::validate_repository_ref`]) are
//! **fail-fast**: they return the first problem they find as `ValidationResult`.
//! The per-CRD aggregate validators (`validate_backup_config`, …) **accumulate**
//! every independent problem into a `Vec<ValidationError>` so a user fixing one
//! manifest sees all issues at once rather than playing whack-a-mole across
//! re-applies. Both styles share this one error enum; domain-specific variants
//! are grouped into per-domain sub-enums (e.g. [`IdentityError`]) that it wraps
//! transparently.
//!
//! ```
//! use kopiur_api::error::{SnapshotError, ValidationError};
//!
//! // Messages are written for a human reading a rejected `kubectl apply` — they
//! // say what is wrong and why, embedding the offending value.
//! let err: ValidationError = SnapshotError::DiscoveredMustRetain { got: "Delete".to_string() }.into();
//! assert!(err.to_string().contains("origin: discovered"));
//! assert!(err.to_string().contains("Delete"));
//!
//! // `ValidationResult` defaults its Ok type to `()` for the pass/fail case.
//! let ok: kopiur_api::ValidationResult = Ok(());
//! assert!(ok.is_ok());
//! ```

mod describe;
mod expr;
mod identity;
mod policy;
mod replication;
mod repository;
mod restore;
mod route;
mod schedule;
mod seed;
mod server_access;
mod snapshot;

pub use describe::{describe_identity_change_consumers, describe_overlapping_identities};
pub use expr::ExprError;
pub use identity::IdentityError;
pub use policy::PolicyError;
pub use replication::ReplicationError;
pub use repository::RepositoryError;
pub use restore::RestoreError;
pub use route::{KopiaServerError, RouteError};
pub use schedule::ScheduleError;
pub use seed::SeedError;
pub use server_access::{ServerAccessError, StorageOnlyConsumer, StorageOnlyField};
pub use snapshot::SnapshotError;
use thiserror::Error;

/// A single cross-field validation failure. `PartialEq` so tests can assert the
/// exact variant; messages are written for an end user reading a rejected apply.
///
/// The handful of domain-neutral field-shape failures are direct variants; every
/// domain-specific failure lives in a per-domain sub-enum wrapped by a
/// transparent variant, so its `Display` (and `source`) is exactly the inner
/// error's. Construct a domain error with `.into()` (e.g.
/// `IdentityError::IdentityWouldFork { .. }.into()`).
#[derive(Debug, Error, PartialEq, Eq, Clone)]
pub enum ValidationError {
    /// An escape-hatch kopia arg (`spec.extraArgs`, `spec.kopiaArgs.*`) carries a
    /// flag Kopiur models, owns or forbids, or a bare positional word. The message
    /// (from [`crate::kopia_flags::check_extra_args`]) is already what/why/fix.
    #[error("{field}: {message}")]
    KopiaArgNotAllowed {
        /// The list the arg is in (e.g. `spec.kopiaArgs.snapshotCreate`).
        field: String,
        /// What is wrong, why, and the field to use instead.
        message: String,
    },

    /// Two fields that may not both be set were both set (e.g. a `Source` with
    /// both `pvc` and `pvcSelector`).
    #[error("fields {a:?} and {b:?} cannot both be set ({context})")]
    MutuallyExclusive {
        /// The first of the two conflicting fields.
        a: String,
        /// The second of the two conflicting fields.
        b: String,
        /// Where the conflict occurred (e.g. `"snapshot source"`), for the message.
        context: String,
    },

    /// A required field (or "at least one of" surface) was empty.
    #[error("missing required field: {field}")]
    MissingRequiredField {
        /// The required field (or "at least one of" surface) that was empty.
        field: String,
    },

    /// A field was set but its value is malformed (e.g. an NFS export path that is
    /// not absolute). The schema can't express the constraint, so the webhook does.
    #[error("invalid value for {field}: {reason}")]
    InvalidFieldValue {
        /// The offending field (e.g. `"snapshot source nfs.path"`).
        field: String,
        /// What's wrong and how to fix it (e.g. `"must be an absolute path"`).
        reason: String,
    },

    /// An UPDATE changed a repository field that is fixed at repository-creation
    /// time (`encryption`, `create.splitter`, `create.hash`, `create.encryption`).
    /// Kopia bakes these into the repository's on-disk format, so they cannot change
    /// after creation — the webhook rejects the edit rather than silently ignoring it
    /// (ADR-0005 §7).
    #[error(
        "{field} cannot change after the repository is created. Fix: create a new \
         Repository/ClusterRepository instead"
    )]
    Immutable {
        /// The immutable field that an UPDATE attempted to change.
        field: String,
    },

    /// Repository/ClusterRepository spec, tenancy, server, maintenance or catalog failure.
    #[error(transparent)]
    Repository(#[from] RepositoryError),

    /// A repository spec that does not say how to reach the repository.
    #[error(transparent)]
    Route(#[from] RouteError),

    /// Something a kopia server connection cannot do.
    #[error(transparent)]
    ServerAccess(#[from] ServerAccessError),

    /// Cron, timezone or run-annotation failure.
    #[error(transparent)]
    Schedule(#[from] ScheduleError),

    /// Kopia identity templating, shape, collision or fork-guard failure.
    #[error(transparent)]
    Identity(#[from] IdentityError),

    /// Verification `successExpr` or preflight check expression failure.
    #[error(transparent)]
    Expr(#[from] ExprError),

    /// `RepositoryReplication`/`SnapshotReplication` failure.
    #[error(transparent)]
    Replication(#[from] ReplicationError),

    /// `SnapshotPolicy` repository-shape failure.
    #[error(transparent)]
    Policy(#[from] PolicyError),

    /// `Snapshot` lifecycle or repository-pin failure.
    #[error(transparent)]
    Snapshot(#[from] SnapshotError),

    /// `Restore` source or selection failure.
    #[error(transparent)]
    Restore(#[from] RestoreError),

    /// Repository `spec.seed` failure.
    #[error(transparent)]
    Seed(#[from] SeedError),
}

/// Result alias for validators. Defaults to `()` for the common "pass/fail with no
/// value" case.
pub type ValidationResult<T = ()> = Result<T, ValidationError>;

#[cfg(test)]
mod tests;
