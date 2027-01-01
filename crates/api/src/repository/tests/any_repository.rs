//! OPS-2: `AnyRepository` reads the same facts off either kind.

use super::*;
use crate::ClusterRepository;
use crate::common::RepositoryKind;

const STATUS: &str = r#"
status:
  phase: Ready
  observedGeneration: 3
  resolvedCredentialVersion: "42"
  backend: s3
  storageStats: { snapshotCount: 7, totalSizeBytes: 1024, indexBlobCount: 12 }
  catalog: { discoveredBackupCount: 5, foreignSnapshotCount: 1 }
  server: { endpoint: "https://kopia:51515" }
  health: { consecutiveProbeFailures: 2 }
  conditions:
    - { type: Ready, status: "True", reason: Connected, message: ok, lastTransitionTime: "2026-06-11T12:00:00Z" }
"#;

const SPEC: &str = r#"
  backend: { s3: { bucket: b } }
  encryption: { passwordSecretRef: { name: pw, namespace: kopiur-system } }
  mode: ReadOnly
  suspend: true
  identityDefaults: { cluster: east }
  server: { namespace: kopiur-system }
"#;

fn both() -> (Repository, ClusterRepository) {
    let repo: Repository = from_yaml(&format!(
        "apiVersion: kopiur.home-operations.com/v1alpha1\nkind: Repository\n\
         metadata: {{ name: nas, namespace: media, generation: 4 }}\nspec:{SPEC}{STATUS}"
    ));
    let cluster: ClusterRepository = from_yaml(&format!(
        "apiVersion: kopiur.home-operations.com/v1alpha1\nkind: ClusterRepository\n\
         metadata: {{ name: nas, generation: 4 }}\nspec:{SPEC}  allowedNamespaces: {{ all: true }}{STATUS}"
    ));
    (repo, cluster)
}

#[test]
fn any_repository_identity_follows_the_kind() {
    let (repo, cluster) = both();
    let (n, c) = (AnyRepository::from(&repo), AnyRepository::from(&cluster));
    assert_eq!(n.kind(), RepositoryKind::Repository);
    assert_eq!(c.kind(), RepositoryKind::ClusterRepository);
    assert_eq!(n.namespace(), Some("media"));
    assert_eq!(c.namespace(), None, "a ClusterRepository has no namespace");
    assert_eq!(n.key(), "Repository/media/nas");
    assert_eq!(c.key(), "ClusterRepository/nas");
}

/// Every shared status accessor reads the same value off either kind.
#[test]
fn any_repository_accessors_match_both_kinds() {
    let (repo, cluster) = both();
    for r in [AnyRepository::from(&repo), AnyRepository::from(&cluster)] {
        assert_eq!(r.name(), "nas");
        assert_eq!(r.name_any(), "nas");
        assert_eq!(r.meta().generation, Some(4));
        assert_eq!(r.phase(), Some(&RepositoryPhase::Ready));
        assert_eq!(r.conditions().len(), 1);
        assert_eq!(r.backend_status(), Some("s3"));
        assert_eq!(r.storage_stats().and_then(|s| s.snapshot_count), Some(7));
        assert_eq!(r.catalog().and_then(|s| s.discovered_backup_count), Some(5));
        assert!(
            r.server_status()
                .and_then(|s| s.endpoint.as_deref())
                .is_some()
        );
        assert!(r.seed().is_none());
        assert_eq!(
            r.health().and_then(|h| h.consecutive_probe_failures),
            Some(2)
        );
        assert_eq!(r.observed_generation(), Some(3));
        assert_eq!(r.resolved_credential_version(), Some("42"));
    }
}

/// Every shared spec accessor reads the same value off either kind.
#[test]
fn any_repository_spec_accessors_match_both_kinds() {
    let (repo, cluster) = both();
    for r in [AnyRepository::from(&repo), AnyRepository::from(&cluster)] {
        assert_eq!(r.spec_backend().kind_str(), "S3");
        assert_eq!(r.encryption().unwrap().password_secret_ref.name, "pw");
        assert_eq!(r.mode(), RepositoryMode::ReadOnly);
        assert!(r.suspend());
        assert_eq!(r.identity_cluster(), Some("east"));
        assert!(r.server_configured());
        assert!(r.spec_seed().is_none());
    }
}

#[test]
fn any_repository_without_status_reads_empty() {
    let repo: Repository = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Repository
metadata: { name: nas, namespace: media }
spec:
  backend: { filesystem: { path: /repo } }
  encryption: { passwordSecretRef: { name: pw } }
"#,
    );
    let r = AnyRepository::from(&repo);
    assert!(r.phase().is_none());
    assert!(r.conditions().is_empty());
    assert!(r.catalog().is_none());
    assert!(!r.server_configured());
    assert!(r.identity_cluster().is_none());
}
