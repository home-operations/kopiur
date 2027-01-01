use super::*;
use std::sync::Arc;

use k8s_openapi::api::batch::v1::Job;

use kopiur_api::common::{RepositoryKind, RepositoryMode};
use kopiur_api::{
    ClusterRepository, Maintenance, Repository, RepositoryReplication, SnapshotPolicy,
    SnapshotReplication, SnapshotSchedule,
};
use kopiur_ui_model::views::{
    AdmittedNamespacesView, CatalogCoverageView, PolicyRef, ReplicationKind, ReplicationRef,
};

use crate::api::RepositoryKindPath;
use crate::api::problem::not_found;
use crate::config::WireLimits;

use kopiur_api::testutil::from_yaml;

use super::handlers::GONE;
use super::related::covering_maintenance;
use super::view::{catalog_view, mode_label, session_info};
use kopiur_ui_model::graph::Health;
use kopiur_ui_model::views::{RepositoryAccessView, RepositoryPhaseView};

/// Deliberately not the defaults: a session must publish what this
/// deployment is configured with.
fn test_limits() -> WireLimits {
    WireLimits {
        download_max_bytes: 7_000,
        manifest_max_bytes: 900,
    }
}

fn nas() -> Repository {
    from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Repository
metadata: { name: nas, namespace: media }
spec:
  backend: { s3: { bucket: backups, prefix: nas/ } }
  encryption: { passwordSecretRef: { name: pw, key: password } }
  identityDefaults: { cluster: east }
status:
  phase: Ready
  backend: S3
  storageStats:
    snapshotCount: 412
    totalSizeBytes: 987654321
    indexBlobCount: 17
    lastObservedAt: "2026-09-08T01:00:00Z"
"#,
    )
}

mod detail;
mod row_projection;
