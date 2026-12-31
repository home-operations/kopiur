//! How a Repository/ClusterRepository becomes a list row: dating, stats, health, phase, backend, access and admission.

use super::*;

#[test]
fn a_repository_row_is_dated_by_when_it_went_wrong() {
    assert_eq!(
        view_repository(&nas()).failing_since,
        None,
        "a Ready repository is undated"
    );
    let failing: Repository = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Repository
metadata: { name: nas, namespace: media }
spec:
  backend: { s3: { bucket: backups, prefix: nas/ } }
  encryption: { passwordSecretRef: { name: pw, key: password } }
status:
  phase: Failed
  conditions:
    - { type: Ready, status: "False", reason: Failed, message: broke, lastTransitionTime: "2026-09-08T04:00:00Z" }
"#,
    );
    assert_eq!(
        view_repository(&failing).failing_since.as_deref(),
        Some("2026-09-08T04:00:00+00:00")
    );
    let cluster: ClusterRepository = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: ClusterRepository
metadata: { name: shared }
spec:
  backend: { s3: { bucket: backups, prefix: shared/ } }
  encryption: { passwordSecretRef: { name: pw, key: password, namespace: kopiur } }
  allowedNamespaces: { all: true }
status:
  phase: Failed
  conditions:
    - { type: Ready, status: "False", reason: Failed, message: broke, lastTransitionTime: "2026-09-08T04:00:00Z" }
"#,
    );
    assert_eq!(
        view_cluster_repository(&cluster).failing_since.as_deref(),
        Some("2026-09-08T04:00:00+00:00")
    );
}

#[test]
fn catalog_view_carries_coverage_so_a_capped_count_is_not_read_as_complete() {
    let status = |coverage: serde_json::Value| -> kopiur_api::repository::CatalogStatus {
        serde_json::from_value(serde_json::json!({
            "discoveredBackupCount": 1000,
            "coverage": coverage,
        }))
        .expect("catalog status")
    };
    for (wire, view) in [
        ("Complete", CatalogCoverageView::Complete),
        ("Capped", CatalogCoverageView::Capped),
        ("Partial", CatalogCoverageView::Partial),
        (
            "Sampled",
            CatalogCoverageView::Unknown {
                raw: "Sampled".into(),
            },
        ),
    ] {
        let v = catalog_view(&status(serde_json::json!(wire)));
        assert_eq!(v.discovered_backup_count, Some(1000));
        assert_eq!(v.coverage, Some(view), "{wire}");
    }
    // An operator that predates #476 writes no coverage: absent, not guessed.
    let legacy: kopiur_api::repository::CatalogStatus =
        serde_json::from_value(serde_json::json!({ "discoveredBackupCount": 3 })).unwrap();
    assert_eq!(catalog_view(&legacy).coverage, None);
}
#[test]
fn a_repository_row_carries_its_stats_and_health() {
    let row = view_repository(&nas());
    assert_eq!(row.kind, "Repository");
    assert_eq!(row.namespace.as_deref(), Some("media"));
    assert_eq!(row.phase, Some(RepositoryPhaseView::Ready));
    assert_eq!(row.health, Health::Healthy);
    assert_eq!(row.backend.as_deref(), Some("S3"));
    assert_eq!(row.mode, "ReadWrite", "spec.mode, defaulted");
    assert_eq!(row.access, RepositoryAccessView::Direct);
    assert!(!row.suspended);
    assert_eq!(row.snapshot_count, Some(412));
    assert_eq!(row.total_size_bytes, Some(987_654_321));
    assert_eq!(row.index_blob_count, Some(17));
    assert_eq!(
        row.admits, None,
        "only a cluster repository admits namespaces"
    );
}

/// The row carries BOTH the CRD kind (for display) and the URL segment (for
/// linking), and the segment is one the routes accept — so the SPA never
/// builds `/repositories/{kind}/…` from `kind` and gets it wrong.
#[test]
fn a_row_carries_the_url_segment_its_own_detail_route_takes() {
    let namespaced = view_repository(&nas());
    assert_eq!(namespaced.kind, "Repository");
    assert_eq!(namespaced.kind_path, "repository");

    let cluster: ClusterRepository = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: ClusterRepository
metadata: { name: shared }
spec:
  backend: { filesystem: { path: /repo } }
  encryption: { passwordSecretRef: { name: pw, key: password } }
  allowedNamespaces: { all: true }
"#,
    );
    let row = view_cluster_repository(&cluster);
    assert_eq!(row.kind, "ClusterRepository");
    assert_eq!(
        row.kind_path, "cluster-repository",
        "the routing token is kebab; `kind` is the CRD spelling"
    );

    for row in [&namespaced, &row] {
        assert_eq!(
            RepositoryKindPath::parse(&row.kind_path).map(RepositoryKindPath::kind),
            Some(
                RepositoryKindPath::parse(&row.kind)
                    .expect("the CRD kind parses too")
                    .kind()
            ),
            "the segment the row hands the SPA must resolve to the row's own kind"
        );
    }
}

#[test]
fn a_suspended_repository_is_suspended_not_ready() {
    let suspended: Repository = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Repository
metadata: { name: paused, namespace: media }
spec:
  backend: { filesystem: { path: /repo } }
  encryption: { passwordSecretRef: { name: pw, key: password } }
  suspend: true
status: { phase: Ready }
"#,
    );
    let row = view_repository(&suspended);
    assert_eq!(row.health, Health::Suspended);
    assert!(row.suspended);
    assert_eq!(
        row.phase,
        Some(RepositoryPhaseView::Ready),
        "the phase is reported as written; only the health reflects the pause"
    );
}

#[test]
fn the_backend_falls_back_to_the_spec_before_the_controller_mirrors_it() {
    let fresh: Repository = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Repository
metadata: { name: new, namespace: media }
spec:
  backend: { filesystem: { path: /repo } }
  encryption: { passwordSecretRef: { name: pw, key: password } }
"#,
    );
    let row = view_repository(&fresh);
    assert_eq!(
        row.backend.as_deref(),
        Some("Filesystem"),
        "an unreconciled repository still knows its own backend"
    );
    assert_eq!(row.health, Health::Unknown);
}

#[test]
fn the_access_path_and_the_access_rights_are_separate_fields() {
    // A read-ONLY repository that also hosts a web UI: the pairing that a single
    // `mode` field could not express, and the reason `access` exists.
    let served: Repository = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Repository
metadata: { name: served, namespace: media }
spec:
  backend: { filesystem: { path: /repo } }
  encryption: { passwordSecretRef: { name: pw, key: password } }
  mode: ReadOnly
  server: { readOnly: true }
status:
  phase: Ready
  server: { endpoint: "kopiur-served.media.svc:51515", readOnly: true, authMode: Generate }
"#,
    );
    let row = view_repository(&served);
    assert_eq!(row.mode, "ReadOnly");
    assert_eq!(row.access, RepositoryAccessView::HostsWebUi);
    assert_eq!(
        row.server_endpoint.as_deref(),
        Some("kopiur-served.media.svc:51515")
    );
}

#[test]
fn mode_is_the_string_status_and_the_cli_print() {
    // `/api/v1/status` ships `kopiur_ops::status`'s report verbatim, and its
    // `mode` is `format!("{:?}", spec.mode)`. One API must not answer `mode`
    // two ways, so the two spellings are pinned against each other here
    // rather than trusted to stay aligned.
    for mode in [RepositoryMode::ReadWrite, RepositoryMode::ReadOnly] {
        assert_eq!(
            mode_label(mode),
            format!("{mode:?}"),
            "the row's MODE must read exactly as the CLI's column does"
        );
    }
}

fn cluster_repo(allowed: &str, status: &str) -> ClusterRepository {
    from_yaml(&format!(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: ClusterRepository
metadata: {{ name: shared }}
spec:
  backend: {{ s3: {{ bucket: shared }} }}
  encryption: {{ passwordSecretRef: {{ name: pw, key: password }} }}
  allowedNamespaces: {allowed}
{status}
"#
    ))
}

/// The controller writes `allowedNamespaceCount: -1` for "all namespaces"
/// (and `0` for a selector it never resolves). Neither is a count, and the
/// console used to print "admits -1 namespaces". The view names the
/// admission from the spec instead, which is exact.
#[test]
fn a_cluster_repository_admitting_everyone_says_all_not_minus_one() {
    let repo = cluster_repo(
        "{ all: true }",
        "status: { phase: Ready, allowedNamespaceCount: -1 }",
    );
    assert_eq!(
        view_cluster_repository(&repo).admits,
        Some(AdmittedNamespacesView::All)
    );
    let none = cluster_repo("{ all: false }", "");
    assert_eq!(
        view_cluster_repository(&none).admits,
        Some(AdmittedNamespacesView::None)
    );
}

#[test]
fn listed_and_selector_admission_are_named_not_counted_as_zero() {
    let listed = cluster_repo(
        "{ list: [prod, staging, dev] }",
        "status: { allowedNamespaceCount: 3 }",
    );
    let row = view_cluster_repository(&listed);
    assert_eq!(row.kind, "ClusterRepository");
    assert_eq!(row.namespace, None);
    assert_eq!(
        row.admits,
        Some(AdmittedNamespacesView::Listed { count: 3 })
    );

    let selected = cluster_repo(
        "{ selector: { matchLabels: { backup: \"yes\" } } }",
        "status: { allowedNamespaceCount: 0 }",
    );
    assert_eq!(
        view_cluster_repository(&selected).admits,
        Some(AdmittedNamespacesView::Selector {
            selector: "backup=yes".into()
        }),
        "a selector is shown as the selector, never as a count of 0"
    );
}
