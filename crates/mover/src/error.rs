//! The mover's typed error surface (ADR §5.5, [[actionable-error-messages]]).
//!
//! One `thiserror` enum per failure domain instead of stringly `anyhow` wrapping: the
//! structured [`kopiur_kopia::KopiaError`] (class, stderr tail, exit code) survives **all the
//! way to the status PATCH** — stringification happens only at the
//! [`FailureBlock`](crate::status::FailureBlock) / log-line surface, never before. Every kopia
//! call site names which invocation failed via [`KopiaOp`], so a `kubectl logs` line or a
//! `status.failure.message` always says *what* failed, not just *that* kopia exited non-zero.

use std::path::PathBuf;

use kopiur_kopia::{KopiaError, KopiaErrorClass};

/// Which kopia invocation a [`MoverError::Kopia`] failure came from. Stable,
/// human-greppable labels for messages and logs; exhaustive — a new mover flow
/// must name its operations here before it can fail (ADR §5.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KopiaOp {
    /// `repository connect` on the generic backup/restore/delete/pin path.
    RepositoryConnect,
    /// `repository throttle set` (moverDefaults.throttle).
    ThrottleSet,
    /// `policy set` against the snapshot's identity scope (`username@hostname`).
    PolicySet,
    /// `kopia policy delete` + `policy set` on the source's path scope (#681).
    PolicyReplace,
    /// `snapshot create`.
    SnapshotCreate,
    /// `snapshot restore`.
    SnapshotRestore,
    /// `snapshot delete` (the Snapshot finalizer path).
    SnapshotDelete,
    /// `snapshot pin`/`unpin` reconciliation.
    SnapshotPin,
    /// The one `snapshot list --all` a `SnapshotDeleteBatch` Job partitions its
    /// members against before its bulk delete.
    BatchDeleteSnapshotList,
    /// `repository connect` for a maintenance run.
    MaintenanceConnect,
    /// `repository set-client` assuming the stable lease identity for maintenance.
    MaintenanceSetClient,
    /// `maintenance info` (lease holder read).
    MaintenanceInfo,
    /// `maintenance set-owner` (kopia's per-connection owner guard).
    MaintenanceSetOwner,
    /// `maintenance run`.
    MaintenanceRun,
    /// `repository connect` for a verification run.
    VerifyConnect,
    /// `snapshot verify` (quick tier).
    SnapshotVerify,
    /// `snapshot list` while resolving an object-store restore source (the in-Job
    /// `fromPolicy`/`identity` listing path).
    RestoreSnapshotList,
    /// `ls <id>/<path>` probing a partial restore's selected paths (#689).
    RestorePathProbe,
    /// `snapshot list` while resolving the deep-verify restore candidate.
    DeepVerifySnapshotList,
    /// The deep-verify scratch restore.
    DeepVerifyRestore,
    /// `repository connect` to the replication *source*.
    ReplicateConnect,
    /// `repository sync-to` the replication destination.
    RepositorySyncTo,
    /// `repository connect --readonly` for a browse session.
    BrowseConnect,
    /// `repository connect --readonly --persist-credentials` to the snapshot
    /// replication SOURCE (under the dedicated `srepl-source` config).
    SnapshotReplicateSourceConnect,
    /// `repository connect` to the snapshot replication DESTINATION (under the
    /// dedicated `srepl-dest` config, read-write).
    SnapshotReplicateDestConnect,
    /// The persisted-password probe: `repository status` on the source config
    /// with `KOPIA_PASSWORD` REMOVED. Must succeed — it proves the persisted
    /// password alone opens the source, which is what `snapshot migrate`'s
    /// source open reads FIRST (env wins only for normal opens).
    SourcePasswordProbe,
    /// `snapshot migrate --source-config` into the destination.
    SnapshotMigrate,
    /// `snapshot list --all` on the replication SOURCE.
    SourceSnapshotList,
    /// `snapshot list --all` on the replication DESTINATION.
    DestSnapshotList,
    /// `repository connect --readonly --persist-credentials` to a `spec.seed`
    /// SOURCE (under the dedicated `seed-source` config), issue #380.
    SeedSourceConnect,
    /// `repository connect` to the repository a migrate-mode seed writes into
    /// (under the dedicated `seed-local` config, read-write).
    SeedLocalConnect,
    /// The persisted-password probe on a migrate-mode seed SOURCE: `repository
    /// status` with `KOPIA_PASSWORD` REMOVED. Must succeed — it proves the
    /// persisted password alone opens the source, which is what `snapshot
    /// migrate`'s source open reads FIRST.
    SeedSourcePasswordProbe,
    /// `snapshot list --all` on a `spec.seed` source (the empty-source gate and
    /// the migrate post-verify baseline).
    SeedSourceSnapshotList,
    /// `snapshot list --all` on this repository after a migrate-mode seed (the
    /// mandatory post-verify — migrate exits 0 on a per-source failure).
    SeedLocalSnapshotList,
    /// `repository sync-to` copying a blob-mode seed source into this
    /// repository's backend.
    SeedSyncTo,
    /// `snapshot migrate --source-config` from a migrate-mode seed source.
    SeedMigrate,
    /// `repository create` initializing the local repository a migrate-mode
    /// seed migrates into.
    SeedLocalCreate,
}

impl KopiaOp {
    /// The stable label used in messages/logs (matches the historical
    /// `"<op> failed (class …)"` strings, so logs stay greppable).
    pub fn as_str(&self) -> &'static str {
        match self {
            KopiaOp::RepositoryConnect => "repository connect",
            KopiaOp::ThrottleSet => "repository throttle set",
            KopiaOp::PolicySet => "policy set",
            KopiaOp::PolicyReplace => "policy replace",
            KopiaOp::SnapshotCreate => "snapshot create",
            KopiaOp::SnapshotRestore => "snapshot restore",
            KopiaOp::SnapshotDelete => "snapshot delete",
            KopiaOp::SnapshotPin => "snapshot pin",
            KopiaOp::BatchDeleteSnapshotList => "batch delete snapshot list",
            KopiaOp::MaintenanceConnect => "maintenance connect",
            KopiaOp::MaintenanceSetClient => "maintenance set-client identity",
            KopiaOp::MaintenanceInfo => "maintenance info",
            KopiaOp::MaintenanceSetOwner => "maintenance set-owner",
            KopiaOp::MaintenanceRun => "maintenance run",
            KopiaOp::VerifyConnect => "verify connect",
            KopiaOp::SnapshotVerify => "snapshot verify",
            KopiaOp::RestoreSnapshotList => "restore snapshot list",
            KopiaOp::RestorePathProbe => "restore path probe",
            KopiaOp::DeepVerifySnapshotList => "deep verify snapshot list",
            KopiaOp::DeepVerifyRestore => "deep verify restore",
            KopiaOp::ReplicateConnect => "replication connect",
            KopiaOp::RepositorySyncTo => "repository sync-to",
            KopiaOp::BrowseConnect => "browse session connect",
            KopiaOp::SnapshotReplicateSourceConnect => "snapshot replication source connect",
            KopiaOp::SnapshotReplicateDestConnect => "snapshot replication destination connect",
            KopiaOp::SourcePasswordProbe => "source password probe",
            KopiaOp::SnapshotMigrate => "snapshot migrate",
            KopiaOp::SourceSnapshotList => "source snapshot list",
            KopiaOp::DestSnapshotList => "destination snapshot list",
            KopiaOp::SeedSourceConnect => "seed source connect",
            KopiaOp::SeedLocalConnect => "seed local repository connect",
            KopiaOp::SeedSourcePasswordProbe => "seed source password probe",
            KopiaOp::SeedSourceSnapshotList => "seed source snapshot list",
            KopiaOp::SeedLocalSnapshotList => "seed local repository snapshot list",
            KopiaOp::SeedSyncTo => "seed repository sync-to",
            KopiaOp::SeedMigrate => "seed snapshot migrate",
            KopiaOp::SeedLocalCreate => "seed local repository create",
        }
    }
}

/// How many missing `(identity, startTime)` pairs a [`MoverError::MigrateIncomplete`] message
/// lists before truncating — the status message must stay readable (and under the apiserver's
/// limits) even when a whole first-full-history run failed.
pub const MISSING_SAMPLE_CAP: usize = 10;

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

    /// No work spec was provided at all.
    #[error(
        "no work spec. Fix: set {} (inline JSON) or {} (a file path), or pass a path as the \
         first arg",
        crate::env::WORK_SPEC,
        crate::env::WORK_SPEC_PATH
    )]
    WorkSpecPathMissing,

    /// The work-spec file could not be read.
    #[error(
        "could not read the work spec at {}: {source}. Fix: check the path, or set {} to \
         pass it inline",
        .path.display(),
        crate::env::WORK_SPEC
    )]
    WorkSpecRead {
        /// The path that could not be read.
        path: PathBuf,
        /// The underlying IO error.
        #[source]
        source: std::io::Error,
    },

    /// The work-spec file is not valid `MoverWorkSpec` JSON.
    #[error(
        "could not parse the work spec at {}: {source}. The controller and mover versions \
         likely differ. Fix: run the same kopiur version for both",
        .path.display()
    )]
    WorkSpecParse {
        /// The path holding the malformed spec.
        path: PathBuf,
        /// The underlying JSON error.
        #[source]
        source: serde_json::Error,
    },

    /// No server work-spec path was provided to the `serve` entrypoint.
    #[error(
        "no server spec path: pass it after `serve` or set {}",
        crate::env::SERVER_SPEC_PATH
    )]
    ServerSpecPathMissing,

    /// The server work-spec file could not be read.
    #[error(
        "could not read the server spec at {}: {source}. Fix: check the Deployment's \
         ConfigMap volume mount and {}",
        .path.display(),
        crate::env::SERVER_SPEC_PATH
    )]
    ServerSpecRead {
        /// The path that could not be read.
        path: PathBuf,
        /// The underlying IO error.
        #[source]
        source: std::io::Error,
    },

    /// The server work-spec file is not valid `ServerWorkSpec` JSON.
    #[error(
        "could not parse the server spec at {}: {source}. The controller and mover versions \
         likely differ. Fix: run the same kopiur version for both",
        .path.display()
    )]
    ServerSpecParse {
        /// The path holding the malformed spec.
        path: PathBuf,
        /// The underlying JSON error.
        #[source]
        source: serde_json::Error,
    },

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

    /// Verification found no snapshot for this source path's identity — raised
    /// by both tiers: the quick tier when `kopia snapshot verify --sources`
    /// matches zero manifests (kopia exits 0 for that, so this is what turns
    /// it into a failure rather than a false pass), and the deep tier when
    /// there is no snapshot to scratch-restore.
    #[error(
        "verification found no snapshot for source path {source_path:?}: the repository has \
         no snapshot for this identity yet. Run a backup first"
    )]
    VerifyNoSnapshot {
        /// The identity source path the lookup keyed on.
        source_path: String,
    },

    /// An object-store restore selector matched NO snapshot once the wait window
    /// closed and `onMissingSnapshot: Fail` was in effect. Terminal (a Failed
    /// Restore never retries); the fix is to create the snapshot, widen
    /// `source.asOf`/`offset`, or choose `Continue` to come up empty.
    #[error(
        "no snapshot matched the restore source ({identity}) within the wait window. Fix: \
         create the snapshot, widen source.asOf/offset, or set onMissingSnapshot: Continue"
    )]
    RestoreNoSnapshot {
        /// The kopia identity the listing keyed on (`user@host:path`).
        identity: String,
    },

    /// A partial restore (#689) selected path(s) that do not exist in the
    /// snapshot. Raised by the pre-restore probe, so NOTHING was written to the
    /// target. Terminal: the same snapshot will never grow the path.
    #[error(
        "partial restore: {} selected path(s) not found in snapshot {snapshot_id}: {}. Nothing \
         was restored. Fix: correct spec.selection.paths (relative to the snapshot root — \
         browse the snapshot to check the exact names), or restore from a snapshot taken \
         while the path existed",
        missing.len(),
        missing.iter().map(|p| format!("{p:?}")).collect::<Vec<_>>().join(", ")
    )]
    RestorePathsMissing {
        /// The snapshot that was probed.
        snapshot_id: String,
        /// The selected paths absent from it, in selection order.
        missing: Vec<String>,
    },

    /// A `partialRestore` work spec is malformed (no paths, or a stream
    /// target). Raised before anything is written so it can never degrade into
    /// a whole-root restore of a live volume.
    #[error("partial restore refused: {reason}")]
    PartialRestoreInvalid {
        /// What is wrong with the work spec.
        reason: &'static str,
    },

    /// A partial restore could not create the parent directory of a selected
    /// FILE inside the target (kopia restores a file only into an existing
    /// directory).
    #[error(
        "partial restore: could not create directory {} in the restore target: {source}. Fix: \
         make the target PVC writable by the mover (mover.securityContext / \
         inheritSecurityContextFrom), or restore the parent directory instead of the file",
        path.display()
    )]
    RestoreTargetDir {
        /// The directory that could not be created.
        path: std::path::PathBuf,
        /// The underlying IO error.
        #[source]
        source: std::io::Error,
    },

    /// A partial restore (#689) found a symbolic link on the way to a selected
    /// path in the live target. Writing through it could land outside the
    /// target volume (into another mount of the mover pod), so the run is
    /// refused before anything is written.
    #[error(
        "partial restore refused: {} in the restore target is a symbolic link, so restoring \
         the selected path through it could write outside the target volume. Nothing was \
         restored. Fix: replace the link with a real directory in the PVC, or restore into a \
         new PVC (target.pvc) and copy the files across",
        path.display()
    )]
    RestoreTargetSymlink {
        /// The symlinked path inside the target.
        path: std::path::PathBuf,
    },

    /// A restore selector's `asOf` was not a valid RFC3339 timestamp. The webhook
    /// validates this at admission, so this is the defensive in-Job path.
    #[error("restore source asOf {as_of:?} is not an RFC3339 timestamp: {message}")]
    RestoreAsOfInvalid {
        /// The offending value.
        as_of: String,
        /// The parse error text.
        message: String,
    },

    /// The deep-verify scratch path is not writable by the mover, so the
    /// scratch-restore would fail with a cryptic kopia `mkdir` error. Caught by a
    /// preflight probe before kopia runs (the non-root mover cannot create a dir
    /// under root-owned `/` unless a writable volume is mounted at the path).
    #[error(
        "deep verify scratch path {} is not writable (uid {uid}): {source}. Fix: set \
         verification.deep.capacity (or moverDefaults.scratch.capacity) for a sized volume, or \
         leave both unset to use an emptyDir",
        .path.display()
    )]
    ScratchNotWritable {
        /// The scratch path that could not be written ([`crate::jobs::DEEP_SCRATCH_PATH`]).
        path: PathBuf,
        /// The mover's UID (for the message; the hardened non-root default unless overridden).
        uid: i64,
        /// The underlying IO error from the writability probe.
        #[source]
        source: std::io::Error,
    },

    /// The user's verification `successExpr` evaluated to `false`.
    #[error("verification successExpr evaluated false: {expr:?}")]
    SuccessExprFalse {
        /// The CEL expression that rejected the run.
        expr: String,
    },

    /// The verification `successExpr` could not be evaluated at all.
    #[error("verification successExpr failed to evaluate: {source}")]
    SuccessExprEval {
        /// The evaluation error (bad expression / non-bool result).
        #[source]
        source: kopiur_api::ValidationError,
    },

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

    /// The replication destination's kopia password env var is unset. The
    /// controller injects it via a `secretKeyRef` under the dedicated name so
    /// it can never collide with the source's `KOPIA_PASSWORD`.
    #[error(
        "the replication destination's kopia password is missing (${env_key} is unset). Fix: \
         check that the destination repository's encryption Secret (or its projected copy) \
         exists"
    )]
    DestPasswordMissing {
        /// The env var that should carry the destination password
        /// ([`crate::env::DEST_KOPIA_PASSWORD`]).
        env_key: &'static str,
    },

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

    /// `kopia snapshot migrate` exited 0 but the post-verify listing found
    /// expected `(identity, startTime)` pairs missing on the destination.
    /// kopia's per-source migration goroutines only LOG their errors, so exit
    /// code 0 does not mean every selected snapshot arrived — the post-verify
    /// is the real success gate.
    #[error(
        "snapshot replication is incomplete: {missing} of {expected} snapshot(s) did not \
         arrive on the destination (kopia's per-source errors are in the mover pod logs). \
         Missing (up to {sample_cap} shown): {sample}. Retried automatically; only missing \
         snapshots are copied",
        sample_cap = MISSING_SAMPLE_CAP
    )]
    MigrateIncomplete {
        /// How many expected snapshots are missing on the destination.
        missing: usize,
        /// How many snapshots were expected in total.
        expected: usize,
        /// A capped, human-readable `identity@startTime` sample list.
        sample: String,
    },

    /// Some dest-side copy `Snapshot` CRs could not be created/stamped/deduped
    /// this run. The reconciliation is SSA-idempotent and re-runs over the full
    /// correspondence set every run, so a retry converges.
    #[error(
        "snapshot replication copied data but {failed} of {total} destination Snapshot CR(s) \
         could not be created or updated (errors are in the mover pod logs). The next run \
         retries them"
    )]
    CopyCrSyncIncomplete {
        /// How many copy-CR reconciliations failed.
        failed: usize,
        /// The correspondence set's size.
        total: usize,
    },

    /// A copy-CR LIST (the reconciliation's or pruning's candidate read)
    /// failed, so the whole wave could not even start.
    #[error(
        "snapshot replication could not list Snapshot CRs for {context}: {source}. Fix: check \
         the snapshot-replication mover Role grants get/list/create/patch/delete on snapshots \
         and patch on snapshots/status. The run will be retried"
    )]
    ReplicationCrList {
        /// Which wave needed the LIST ("copy-CR reconciliation" / "pruning").
        context: &'static str,
        /// The underlying kube error (boxed, see [`MoverError::KubeClient`]).
        #[source]
        source: Box<kube::Error>,
    },

    /// Some prune deletes (retention/mirrorSource) failed this run. Pruning
    /// re-selects from live state every run, so a retry converges.
    #[error(
        "snapshot replication pruning: {failed} of {total} Snapshot CR delete(s) failed \
         (errors are in the mover pod logs). The next run retries them"
    )]
    PruneIncomplete {
        /// How many prune deletes failed.
        failed: usize,
        /// How many prune deletes were attempted.
        total: usize,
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

impl MoverError {
    /// The kopia error class this failure maps to — what
    /// [`FailureBlock`](crate::status::FailureBlock) persists and the
    /// controller keys retry decisions on. Exhaustive `match`, no `_ =>`
    /// (ADR §5.5): a new variant cannot compile until it is classified.
    ///
    /// Kopia/bootstrap failures delegate to the real class. Everything else is
    /// environmental/config — re-running the same pod will not help — so it
    /// maps to [`KopiaErrorClass::Unknown`] (non-retryable), matching how
    /// [`KopiaError::Spawn`] is treated.
    pub fn kopia_class(&self) -> KopiaErrorClass {
        match self {
            MoverError::Kopia { source, .. } => source.class(),
            MoverError::BootstrapFailed { class, .. } => *class,
            MoverError::WorkSpecPathMissing
            | MoverError::WorkSpecRead { .. }
            | MoverError::WorkSpecParse { .. }
            | MoverError::ServerSpecPathMissing
            | MoverError::ServerSpecRead { .. }
            | MoverError::ServerSpecParse { .. }
            | MoverError::CredentialStagingDir { .. }
            | MoverError::CredentialWrite { .. }
            | MoverError::ReadyMarkerWrite { .. }
            | MoverError::VerifyNoSnapshot { .. }
            | MoverError::RestoreNoSnapshot { .. }
            | MoverError::RestoreAsOfInvalid { .. }
            | MoverError::RestorePathsMissing { .. }
            | MoverError::PartialRestoreInvalid { .. }
            | MoverError::RestoreTargetDir { .. }
            | MoverError::RestoreTargetSymlink { .. }
            | MoverError::ScratchNotWritable { .. }
            // A failed dump command / unresolvable pod is the user's config, not a
            // transient fault: re-running the same Job re-runs the same command.
            | MoverError::StreamPodResolve { .. }
            | MoverError::StreamExecFailed { .. }
            | MoverError::SuccessExprFalse { .. }
            | MoverError::SuccessExprEval { .. }
            | MoverError::KubeClient { .. }
            | MoverError::StatusPatch { .. }
            | MoverError::StatusRead { .. }
            | MoverError::ResultSerialize { .. }
            | MoverError::ResultConfigMapPatch { .. }
            | MoverError::Telemetry(_)
            | MoverError::BatchDeleteIncomplete { .. }
            | MoverError::DestPasswordMissing { .. }
            | MoverError::SeedPasswordMissing { .. }
            | MoverError::MigrateIncomplete { .. }
            | MoverError::CopyCrSyncIncomplete { .. }
            | MoverError::ReplicationCrList { .. }
            | MoverError::PruneIncomplete { .. } => KopiaErrorClass::Unknown,
        }
    }

    /// Whether the operator should retry the same operation (delegates to the
    /// class's own hint).
    pub fn retry_recommended(&self) -> bool {
        self.kopia_class().is_retryable()
    }
}

/// Result alias for mover code.
pub type Result<T, E = MoverError> = std::result::Result<T, E>;

#[cfg(test)]
mod tests;
