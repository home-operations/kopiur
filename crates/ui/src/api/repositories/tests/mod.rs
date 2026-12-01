use super::*;
use kopiur_api::testutil::from_yaml;
use kopiur_ui_model::graph::Health;
use kopiur_ui_model::views::RepositoryPhaseView;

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
