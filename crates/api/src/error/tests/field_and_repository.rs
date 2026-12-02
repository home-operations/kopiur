//! Rows for the domain-neutral field-shape variants and the repository-level
//! domains (`RepositoryError`, `ScheduleError`, `SeedError`).

use crate::error::{RepositoryError, ScheduleError, SeedError, ValidationError};

use super::Row;

/// See [`super::Row`].
pub(super) fn rows() -> Vec<Row> {
    vec![
        (
            "InvalidRunAnnotation",
            "Schedule",
            ScheduleError::InvalidRunAnnotation {
                message: "bad run-mode".to_string(),
            }
            .into(),
            "invalid maintenance run annotation: bad run-mode",
        ),
        (
            "ClusterRepoNamespaceForbidden",
            "Repository",
            RepositoryError::ClusterRepoNamespaceForbidden {
                namespace: "ns-a".to_string(),
            }
            .into(),
            "repository.namespace must not be set when repository.kind is ClusterRepository (got \"ns-a\"). Fix: remove repository.namespace",
        ),
        (
            "ConsumerNamespaceNotAllowed",
            "Repository",
            RepositoryError::ConsumerNamespaceNotAllowed {
                namespace: "ns-b".to_string(),
                repo: "shared".to_string(),
            }
            .into(),
            "namespace \"ns-b\" is not in the allowedNamespaces of ClusterRepository \"shared\"",
        ),
        (
            "KopiaArgNotAllowed",
            "field",
            ValidationError::KopiaArgNotAllowed {
                field: "spec.kopiaArgs.snapshotCreate".to_string(),
                message: "--parallel is modeled".to_string(),
            },
            "spec.kopiaArgs.snapshotCreate: --parallel is modeled",
        ),
        (
            "InlineRetentionForbidden",
            "Repository",
            RepositoryError::InlineRetentionForbidden {
                field: "keepDaily".to_string(),
            }
            .into(),
            "kopia retention fields are not supported on a Repository (field \"keepDaily\"). Fix: remove it and set retention in SnapshotPolicy.spec.retention",
        ),
        (
            "InvalidCron",
            "Schedule",
            ScheduleError::InvalidCron {
                expr: "61 * * * *".to_string(),
                reason: "minute out of range".to_string(),
            }
            .into(),
            "invalid cron expression \"61 * * * *\": minute out of range",
        ),
        (
            "InvalidTimezone",
            "Schedule",
            ScheduleError::InvalidTimezone {
                name: "America/Chicgo".to_string(),
            }
            .into(),
            "invalid timezone \"America/Chicgo\": not a recognized IANA timezone name",
        ),
        (
            "MutuallyExclusive",
            "field",
            ValidationError::MutuallyExclusive {
                a: "pvc".to_string(),
                b: "pvcSelector".to_string(),
                context: "snapshot source".to_string(),
            },
            "fields \"pvc\" and \"pvcSelector\" cannot both be set (snapshot source)",
        ),
        (
            "MissingRequiredField",
            "field",
            ValidationError::MissingRequiredField {
                field: "spec.sources".to_string(),
            },
            "missing required field: spec.sources",
        ),
        (
            "InvalidFieldValue",
            "field",
            ValidationError::InvalidFieldValue {
                field: "nfs.path".to_string(),
                reason: "must be an absolute path".to_string(),
            },
            "invalid value for nfs.path: must be an absolute path",
        ),
        (
            "InsecureServerNotAcknowledged",
            "Repository",
            RepositoryError::InsecureServerNotAcknowledged.into(),
            "spec.server.auth.insecure requires acknowledgeInsecure: true — a no-auth kopia server exposes full read/write/delete of every backup with no login",
        ),
        (
            "InvalidServerPort",
            "Repository",
            RepositoryError::InvalidServerPort { port: 0 }.into(),
            "spec.server.service.port 0 is invalid (must be 1–65535)",
        ),
        (
            "ServerNamespaceRequired",
            "Repository",
            RepositoryError::ServerNamespaceRequired.into(),
            "spec.server.namespace is required on a ClusterRepository",
        ),
        (
            "SelectorLabelsUnavailable",
            "Repository",
            RepositoryError::SelectorLabelsUnavailable {
                namespace: "ns-c".to_string(),
                repo: "gated".to_string(),
            }
            .into(),
            "ClusterRepository \"gated\" gates by label selector, but the labels of namespace \"ns-c\" could not be read; denying",
        ),
        (
            "Immutable",
            "field",
            ValidationError::Immutable {
                field: "encryption".to_string(),
            },
            "encryption cannot change after the repository is created. Fix: create a new Repository/ClusterRepository instead",
        ),
        (
            "MaintenanceNamespaceOnNamespacedRepo",
            "Repository",
            RepositoryError::MaintenanceNamespaceOnNamespacedRepo {
                namespace: "ops".to_string(),
            }
            .into(),
            "spec.maintenance.namespace (\"ops\") only applies to a ClusterRepository; a Repository's Maintenance always lives in its own namespace. Fix: remove it",
        ),
        (
            "ForeignSnapshotsRequiresCluster",
            "Repository",
            RepositoryError::ForeignSnapshotsRequiresCluster.into(),
            "catalog.foreignSnapshots needs identityDefaults.cluster to tell which snapshots are foreign. Fix: set identityDefaults.cluster, or remove catalog.foreignSnapshots",
        ),
        (
            "ForeignSnapshotsChoiceRequired",
            "Repository",
            RepositoryError::ForeignSnapshotsChoiceRequired.into(),
            "catalog.foreignSnapshots must be set because identityDefaults.cluster and catalog.fallbackNamespace are both set. Fix: set `Ignore` (stop collecting foreign snapshots; existing ones age out under catalog.retain) or `Fallback` (keep collecting them in fallbackNamespace)",
        ),
        (
            "SeedRequiresMountableRepository",
            "Seed",
            SeedError::SeedRequiresMountableRepository {
                path: "/repo".to_string(),
            }
            .into(),
            "spec.seed needs a backend the seeding Job can mount, but backend.filesystem is a bare path \"/repo\" with no `volume`. Fix: set backend.filesystem.volume (a PVC or NFS export), or use an object-store backend",
        ),
        (
            "SeedSourceRequiresMountableBackend",
            "Seed",
            SeedError::SeedSourceRequiresMountableBackend {
                path: "/mirror".to_string(),
            }
            .into(),
            "spec.seed.from.backend is a filesystem backend with no `volume` (\"/mirror\"), so the seeding Job cannot mount it. Fix: give it a `volume` (the PVC or NFS export holding the mirror), or use an object-store backend",
        ),
        (
            "SeedOnReadOnlyRepository",
            "Seed",
            SeedError::SeedOnReadOnlyRepository.into(),
            "spec.seed cannot write to a repository with spec.mode: ReadOnly. Fix: seed with mode: ReadWrite and switch to ReadOnly once status.seed is set, or remove spec.seed",
        ),
        (
            "SeedCreateOptionsInert",
            "Seed",
            SeedError::SeedCreateOptionsInert {
                fields: vec!["create.splitter".to_string(), "create.hash".to_string()],
            }
            .into(),
            "spec.create sets create.splitter, create.hash, but a blob-mode seed (from.backend) copies the mirror's format as-is, so they are ignored. Fix: remove them, or seed with spec.seed.from.repository, which uses the format you declare",
        ),
        (
            "SeedTuningNotApplicable",
            "Seed",
            SeedError::SeedTuningNotApplicable {
                field: "sync".to_string(),
                expected_source: "backend".to_string(),
                actual_source: "repository".to_string(),
            }
            .into(),
            "spec.seed.sync only applies when spec.seed.from sets `backend`, but this seed uses `repository`. Fix: remove spec.seed.sync, or use a `backend` source",
        ),
        (
            "SeedSourceSameAsRepository",
            "Seed",
            SeedError::SeedSourceSameAsRepository {
                backend: "s3".to_string(),
            }
            .into(),
            "spec.seed.from.backend is the same s3 storage as this repository's spec.backend; a repository cannot be seeded from itself. Fix: point spec.seed.from.backend at the off-site mirror's storage",
        ),
        (
            "SeedMountPathCollision",
            "Seed",
            SeedError::SeedMountPathCollision {
                path: "/repo".to_string(),
            }
            .into(),
            "this repository's filesystem backend and spec.seed.from.backend both mount at \"/repo\" in the seeding pod. Fix: give the seed source a different backend.path (e.g. /seed-source); this only changes the mount point, not where the data lives",
        ),
        (
            "SeedSourceSelfReference",
            "Seed",
            SeedError::SeedSourceSelfReference {
                kind: "ClusterRepository".to_string(),
                name: "r".to_string(),
            }
            .into(),
            "spec.seed.from.repository points at this same ClusterRepository \"r\"; a repository cannot be seeded from itself. Fix: point it at the surviving replica (typically the off-site one)",
        ),
        (
            "SeedSourceSecretNamespaceForbidden",
            "Seed",
            SeedError::SeedSourceSecretNamespaceForbidden {
                secret: "creds".to_string(),
                namespace: "other".to_string(),
            }
            .into(),
            "spec.seed.from.backend auth.secretRef \"creds\" sets namespace \"other\", but a ClusterRepository's seeding Job reads Secrets from the operator's namespace (or encryption.passwordSecretRef.namespace). Fix: omit `namespace` and put the Secret next to encryption.passwordSecretRef",
        ),
        (
            "SeedSourceSecretNamespaceMismatch",
            "Seed",
            SeedError::SeedSourceSecretNamespaceMismatch {
                secret: "creds".to_string(),
                namespace: "other".to_string(),
                repository_namespace: "ns".to_string(),
            }
            .into(),
            "spec.seed.from.backend auth.secretRef \"creds\" is in namespace \"other\", but the seeding Job runs in \"ns\" and can only read Secrets there. Fix: put the Secret in \"ns\"",
        ),
    ]
}
