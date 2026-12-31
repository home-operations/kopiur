//! [`KopiaOp`]: which kopia invocation a [`MoverError::Kopia`](super::MoverError::Kopia)
//! failure came from, with its stable label.

/// Which kopia invocation a [`MoverError::Kopia`](super::MoverError::Kopia) failure
/// came from. Stable, human-greppable labels for messages and logs; exhaustive — a
/// new mover flow must name its operations here before it can fail (ADR §5.5).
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
    /// `snapshot list` resolving the quick tier's coverage proof (the newest
    /// manifest the passing verify covered).
    QuickVerifySnapshotList,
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
    /// `policy export` on the SOURCE of a replication or migrate-mode seed that
    /// copies kopia policies.
    SourcePolicyExport,
    /// `policy list` on the repository a migrate writes into, deciding where the
    /// retention pin is missing.
    DestPolicyList,
    /// `policy import` of the copied source policies.
    DestPolicyImport,
    /// `policy set` pinning the six `keep-*` values before a migrate (#935).
    DestRetentionPin,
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
            KopiaOp::QuickVerifySnapshotList => "quick verify snapshot list",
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
            KopiaOp::SourcePolicyExport => "source policy export",
            KopiaOp::DestPolicyList => "destination policy list",
            KopiaOp::DestPolicyImport => "destination policy import",
            KopiaOp::DestRetentionPin => "destination retention pin",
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
