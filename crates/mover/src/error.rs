//! The mover's typed error surface (ADR §5.5, [[actionable-error-messages]]).
//!
//! One `thiserror` enum per failure domain instead of stringly `anyhow` wrapping: the
//! structured [`kopiur_kopia::KopiaError`] (class, stderr tail, exit code) survives **all the
//! way to the status PATCH** — stringification happens only at the
//! [`FailureBlock`](crate::status::FailureBlock) / log-line surface, never before. Every kopia
//! call site names which invocation failed via [`KopiaOp`], so a `kubectl logs` line or a
//! `status.failure.message` always says *what* failed, not just *that* kopia exited non-zero.
//!
//! Failures that belong to one flow are grouped into nested domain enums — [`SpecError`],
//! [`RestoreError`], [`VerifyError`], [`ReplicationError`], [`ServerRunError`] — each wrapped by a
//! `#[error(transparent)]` + `#[from]` variant of [`MoverError`], so the message and `source()`
//! chain are the inner variant's own, and a flow builds its error with `.into()` / `?`.
//! Classification ([`MoverError::kopia_class`]) is exhaustive at both levels.

use std::path::PathBuf;

use kopiur_kopia::{KopiaError, KopiaErrorClass};

pub use op::KopiaOp;
pub use replication::{MISSING_SAMPLE_CAP, ReplicationError, migrate_problems};
pub use restore::RestoreError;
pub use server::{CaBundleError, ServerRunError};
pub use spec::SpecError;
pub use verify::VerifyError;

mod classify;
mod op;
mod replication;
mod restore;
mod server;
mod spec;
mod verify;

/// Everything the mover binary can fail on. Replaces the old `anyhow` paths so
/// the typed cause (and the kopia class behind it) is preserved until the
/// status PATCH / process exit.
#[derive(Debug, thiserror::Error)]
pub enum MoverError {
    /// A kopia subprocess call failed. Names the invocation and keeps the full
    /// [`KopiaError`] (class, stderr tail, exit code) as the source.
    #[error("{} failed (class {}): {}", .op.as_str(), .source.class(), .source)]
    Kopia {
        /// Which kopia invocation failed.
        op: KopiaOp,
        /// The structured kopia failure.
        #[source]
        source: KopiaError,
    },

    /// A restore named a snapshot id kopia no longer has, and the stale-id
    /// self-heal refused (or found no match). The class (`NotFound`, so
    /// terminal) is read from `source`, exactly as for [`MoverError::Kopia`].
    #[error(
        "{} failed (class {}): snapshot `{snapshot_id}` no longer exists in the repository. \
         {why}", .op.as_str(), .source.class()
    )]
    SnapshotIdGone {
        /// Which kopia invocation reported the id missing.
        op: KopiaOp,
        /// The recorded id that is gone.
        snapshot_id: String,
        /// Why the self-heal did not re-resolve it (the why + fix text).
        why: crate::batch_delete::HealRefusal,
        /// The structured kopia failure.
        #[source]
        source: KopiaError,
    },

    /// A repository bootstrap ended unsuccessfully; the class/message are read
    /// back from the persisted [`BootstrapResult`](crate::bootstrap::BootstrapResult)
    /// failure block (the class arrives as its stable label).
    #[error("repository bootstrap failed (class {class}): {message}")]
    BootstrapFailed {
        /// The kopia error class the bootstrap recorded.
        class: KopiaErrorClass,
        /// The bootstrap's persisted failure message.
        message: String,
    },

    /// The work spec / server spec could not be found, read, or parsed (see
    /// [`SpecError`]). Transparent: the message is the inner variant's.
    #[error(transparent)]
    Spec(#[from] SpecError),

    /// The credential staging directory could not be created.
    #[error(
        "could not create the credential dir {}: {source}. Fix: make sure the kopia-cache \
         emptyDir is mounted and writable by the mover's UID",
        .path.display()
    )]
    CredentialStagingDir {
        /// The staging directory.
        path: PathBuf,
        /// The underlying IO error.
        #[source]
        source: std::io::Error,
    },

    /// A file-based backend credential (SFTP key, GCS JSON, rclone.conf) could
    /// not be written from its environment variable.
    #[error(
        "could not write the credential file {} (from ${env_key}): {source}. Fix: check the \
         credentials Secret key and that the kopia-cache emptyDir is writable",
        .path.display()
    )]
    CredentialWrite {
        /// The env var the credential came from.
        env_key: &'static str,
        /// The destination file.
        path: PathBuf,
        /// The underlying IO error.
        #[source]
        source: std::io::Error,
    },

    /// The browse-session readiness marker could not be written, so the
    /// session pod would never turn Ready and the CLI would hang waiting.
    #[error(
        "could not write the browse-session ready marker {}: {source}. Fix: mount the \
         kopia-cache emptyDir at /var/cache/kopia, writable by the mover's UID",
        .path.display()
    )]
    ReadyMarkerWrite {
        /// The marker path ([`crate::env::READY_MARKER`]).
        path: PathBuf,
        /// The underlying IO error.
        #[source]
        source: std::io::Error,
    },

    /// A verification run failed outside a kopia invocation (see
    /// [`VerifyError`]). Transparent: the message is the inner variant's.
    #[error(transparent)]
    Verify(#[from] VerifyError),

    /// A restore was refused or could not be resolved by the mover itself (see
    /// [`RestoreError`]). Transparent: the message is the inner variant's.
    #[error(transparent)]
    Restore(#[from] RestoreError),

    /// The single workload pod a stream source must exec into could not be
    /// resolved: nothing matched, several matched, or none was running.
    ///
    /// Its own variant rather than a generic kube error because the fix is always
    /// in the user's selector or workload, never in the operator — and because
    /// "which pod" is exactly the question an operator asks first.
    #[error("{detail}")]
    StreamPodResolve {
        /// What the selector matched and what to do about it.
        detail: String,
    },

    /// A stream producer/consumer exec failed, timed out, or lost its connection.
    /// Carries only bounded stderr — never the streamed data.
    #[error("{detail}")]
    StreamExecFailed {
        /// What went wrong, already free of any streamed bytes.
        detail: String,
    },

    /// A kube client could not be built (the side-channel status PATCHes need
    /// in-cluster ServiceAccount credentials).
    #[error(
        "could not build a kube client: {source}. Fix: run with in-cluster ServiceAccount \
         credentials"
    )]
    KubeClient {
        /// The underlying kube error (boxed: `kube::Error` is large and this
        /// enum rides in every mover `Result`).
        #[source]
        source: Box<kube::Error>,
    },

    /// A CR status PATCH failed.
    #[error("could not update the status of {kind} {namespace}/{name}: {source}")]
    StatusPatch {
        /// The target CR kind.
        kind: String,
        /// The target CR namespace.
        namespace: String,
        /// The target CR name.
        name: String,
        /// The underlying kube error (boxed, see [`MoverError::KubeClient`]).
        #[source]
        source: Box<kube::Error>,
    },

    /// A CR status READ (a GET on the `/status` subresource) failed. Distinct
    /// from [`MoverError::StatusPatch`] so the log line names the call that was
    /// actually rejected — #401's 403 was reported as "failed to PATCH" when
    /// the rejected call was a GET, which sent the reporter debugging the wrong
    /// request.
    #[error(
        "could not read the status of {kind} {namespace}/{name} (GET on /status): {source}. \
         Fix: grant `get` on the CRD's /status subresource in the kopiur-mover role"
    )]
    StatusRead {
        /// The target CR kind.
        kind: String,
        /// The target CR namespace.
        namespace: String,
        /// The target CR name.
        name: String,
        /// The underlying kube error (boxed, see [`MoverError::KubeClient`]).
        #[source]
        source: Box<kube::Error>,
    },

    /// The bootstrap result could not be serialized.
    #[error("could not serialize the bootstrap result: {source}")]
    ResultSerialize {
        /// The underlying JSON error.
        #[source]
        source: serde_json::Error,
    },

    /// The bootstrap result could not be written into the work-spec ConfigMap.
    #[error(
        "could not write the bootstrap result to ConfigMap {namespace}/{configmap}: {source}. \
         Fix: grant the mover Role `patch` on ConfigMaps"
    )]
    ResultConfigMapPatch {
        /// The ConfigMap name.
        configmap: String,
        /// The ConfigMap namespace.
        namespace: String,
        /// The underlying kube error (boxed, see [`MoverError::KubeClient`]).
        #[source]
        source: Box<kube::Error>,
    },

    /// What an earlier attempt of this batch delete reported could not be read. The run
    /// stops before it deletes anything: it would replace the only record of what is
    /// already deleted.
    #[error(
        "could not read the earlier result in ConfigMap {namespace}/{configmap}, so nothing was \
         deleted: {source}. Fix: grant the mover Role `get` on ConfigMaps; if the API server was \
         away, the next attempt continues"
    )]
    ResultConfigMapRead {
        /// The ConfigMap name.
        configmap: String,
        /// The ConfigMap namespace.
        namespace: String,
        /// The kube error, or why the content is not a result.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },

    /// A replication run failed outside a kopia invocation (see
    /// [`ReplicationError`]). Transparent: the message is the inner variant's.
    #[error(transparent)]
    Replication(#[from] ReplicationError),

    /// A run through a kopia server was refused or could not be set up (see
    /// [`ServerRunError`]). Transparent: the message is the inner variant's.
    #[error(transparent)]
    Server(#[from] ServerRunError),

    /// A migrate-mode `spec.seed`'s SOURCE kopia password env var is unset
    /// (issue #380). The controller injects it via a `secretKeyRef` under a
    /// dedicated name so it can never collide with THIS repository's own
    /// `KOPIA_PASSWORD` — the two repositories have different passwords, and
    /// silently reusing this one would surface as a confusing `AuthFailure`
    /// against the source.
    #[error(
        "the `spec.seed` source repository's kopia password is missing (${env_key} is unset). \
         Fix: check the source repository exists and its encryption Secret (or projected copy) \
         is present; a cross-namespace source also needs spec.seed.credentialProjection and \
         the features.credentialProjection install flag"
    )]
    SeedPasswordMissing {
        /// The env var that should carry the seed source's password
        /// ([`crate::env::SEED_KOPIA_PASSWORD`]).
        env_key: &'static str,
    },

    /// Telemetry init failed under `KOPIUR_OTEL_STRICT` (without strict mode it
    /// degrades inside `init_tracing` and never reaches here).
    #[error(transparent)]
    Telemetry(#[from] kopiur_telemetry::TelemetryError),

    /// A `SnapshotDeleteBatch` run deleted some, but not all, of its members.
    /// Every member is attempted independently — never short-circuited by an
    /// earlier failure, since kopia's delete is idempotent and every retry of
    /// the WHOLE batch monotonically shrinks the truly-remaining set — so a
    /// transient repo blip mid-batch converges on the next Job retry instead
    /// of wedging on the first failure. Per-item causes are only logged (a
    /// `warn!` per failing member); this variant just names how many failed,
    /// since the batch has no per-item CR status to carry a breakdown.
    #[error(
        "batch snapshot delete: {failed} of {total} member deletes failed (errors are in the \
         mover pod logs). A retry only re-attempts the ones still outstanding"
    )]
    BatchDeleteIncomplete {
        /// How many of the batch's members failed to delete.
        failed: usize,
        /// The batch's total member count.
        total: usize,
    },
}

/// Result alias for mover code.
pub type Result<T, E = MoverError> = std::result::Result<T, E>;

#[cfg(test)]
mod tests;
