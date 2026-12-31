use super::*;

fn maint(v: serde_json::Value) -> Maintenance {
    serde_json::from_value(v).unwrap()
}

fn base(name: &str, repo_kind: &str, repo: &str) -> Maintenance {
    maint(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Maintenance",
        "metadata": { "name": name, "namespace": "media" },
        "spec": {
            "repository": { "kind": repo_kind, "name": repo },
            "schedule": { "quick": { "cron": "0 */6 * * *" }, "full": { "cron": "0 3 * * *" } },
            "ownership": { "owner": "kopiur" }
        }
    }))
}

#[test]
fn covers_repository_matches_kind_and_name() {
    let m = base("m", "Repository", "nas");
    let media = Some("media");
    assert!(covers_repository(
        &m,
        RepositoryKind::Repository,
        "nas",
        media
    ));
    assert!(!covers_repository(
        &m,
        RepositoryKind::Repository,
        "other",
        media
    ));
    assert!(!covers_repository(
        &m,
        RepositoryKind::ClusterRepository,
        "nas",
        None
    ));
    let c = base("m", "ClusterRepository", "shared");
    assert!(covers_repository(
        &c,
        RepositoryKind::ClusterRepository,
        "shared",
        None
    ));
}

/// A Maintenance in `maint_ns` whose ref is `{Repository, nas}` with an
/// optional explicit namespace — the JSON the apiserver would list.
fn maint_json(name: &str, maint_ns: &str, ref_ns: Option<&str>) -> serde_json::Value {
    let mut repository = serde_json::json!({ "kind": "Repository", "name": "nas" });
    if let Some(ns) = ref_ns {
        repository["namespace"] = ns.into();
    }
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Maintenance",
        "metadata": { "name": name, "namespace": maint_ns },
        "spec": {
            "repository": repository,
            "schedule": { "quick": { "cron": "0 */6 * * *" }, "full": { "cron": "0 3 * * *" } },
            "ownership": { "owner": "kopiur" }
        }
    })
}

/// OPS-1: an explicit `spec.repository.namespace` covers THAT namespace's
/// repository, wherever the Maintenance lives — the controller's rule.
#[test]
fn cross_namespace_maintenance_covers_repository() {
    let m = maint(maint_json("m", "ops", Some("media")));
    assert!(covers_repository(
        &m,
        RepositoryKind::Repository,
        "nas",
        Some("media")
    ));
    assert!(!covers_repository(
        &m,
        RepositoryKind::Repository,
        "nas",
        Some("ops")
    ));
}

/// X-4: `covers_repository` is `resolves_to` with the Maintenance's namespace
/// as the owner — the same answer the controller's `repository_has_maintenance`
/// computes.
#[test]
fn covers_repository_honours_explicit_cross_namespace_ref() {
    for ref_ns in [None, Some("media"), Some("ops")] {
        let m = maint(maint_json("m", "ops", ref_ns));
        for repo_ns in [Some("media"), Some("ops"), None] {
            assert_eq!(
                covers_repository(&m, RepositoryKind::Repository, "nas", repo_ns),
                m.spec
                    .repository
                    .resolves_to("ops", RepositoryKind::Repository, "nas", repo_ns),
                "ref_ns={ref_ns:?} repo_ns={repo_ns:?}"
            );
        }
    }
    let m = maint(maint_json("m", "ops", Some("media")));
    assert!(covers_repository(
        &m,
        RepositoryKind::Repository,
        "nas",
        Some("media")
    ));
    assert!(!covers_repository(
        &m,
        RepositoryKind::Repository,
        "nas",
        Some("ops")
    ));
}

/// An absent ref namespace is the Maintenance's own namespace.
#[test]
fn covers_repository_absent_ns_is_maintenance_ns() {
    let m = maint(maint_json("m", "backup", None));
    assert!(covers_repository(
        &m,
        RepositoryKind::Repository,
        "nas",
        Some("backup")
    ));
    assert!(!covers_repository(
        &m,
        RepositoryKind::Repository,
        "nas",
        Some("media")
    ));
}

fn run_ctx(client: kube::Client) -> OpsCtx {
    OpsCtx {
        client,
        namespace: "media".to_string(),
        scope: crate::ctx::Scope::Namespace("media".to_string()),
        field_manager: "kopiur-test".to_string(),
    }
}

fn maint_list(items: Vec<serde_json::Value>) -> (http::StatusCode, serde_json::Value) {
    (
        http::StatusCode::OK,
        serde_json::json!({
            "kind": "MaintenanceList",
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "metadata": {},
            "items": items,
        }),
    )
}

/// X-4 / OPS-1: `maintenance run --repository` for a Repository lists
/// Maintenances in ALL namespaces (so a cross-namespace explicit ref is
/// found); when that list is Forbidden it falls back to `-n`, and a miss then
/// says a Maintenance in another namespace may cover it.
#[tokio::test]
async fn maintenance_run_repository_lists_all_namespaces_with_namespaced_fallback_on_forbidden() {
    const ALL: &str = "/apis/kopiur.home-operations.com/v1alpha1/maintenances";
    const NS: &str = "/apis/kopiur.home-operations.com/v1alpha1/namespaces/media/maintenances";
    // A caller who may not read it still gets the run: the refusal is a courtesy.
    const REPO: &str =
        "/apis/kopiur.home-operations.com/v1alpha1/namespaces/media/repositories/nas";
    let target = MaintenanceTarget::ByRepository {
        kind: RepositoryKind::Repository,
        name: "nas".into(),
    };

    // Cluster-wide list allowed: the explicit cross-namespace Maintenance in
    // `ops` is found; the same-name one in `backup` (no ref ns) is not.
    let log = crate::testutil::RequestLog::default();
    let client = crate::testutil::mock_client(log.clone(), |_m, path| match path {
        REPO => crate::testutil::forbidden_status("repositories is forbidden"),
        ALL => maint_list(vec![
            maint_json("ops-nas", "ops", Some("media")),
            maint_json("backup-nas", "backup", None),
        ]),
        other => panic!("unexpected request to {other}"),
    });
    let found = resolve(&run_ctx(client), &target).await.expect("found");
    assert_eq!(found.maintenance.name_any(), "ops-nas");
    assert_eq!(found.search, CandidateSearch::AllNamespaces);
    assert_eq!(found.search.incomplete_warning(), None);
    assert_eq!(log.lock().unwrap().len(), 2, "the repository, one list");

    // Cluster-wide list Forbidden: fall back to `-n media`.
    let log = crate::testutil::RequestLog::default();
    let client = crate::testutil::mock_client(log.clone(), |_m, path| match path {
        REPO => crate::testutil::forbidden_status("repositories is forbidden"),
        ALL => crate::testutil::forbidden_status("maintenances is forbidden"),
        NS => maint_list(vec![maint_json("local", "media", None)]),
        other => panic!("unexpected request to {other}"),
    });
    let found = resolve(&run_ctx(client), &target).await.expect("fallback");
    assert_eq!(found.maintenance.name_any(), "local");
    // A single local match is NOT certain: the search could not see other
    // namespaces, so the caller is handed a warning to show before the run.
    assert_eq!(
        found.search,
        CandidateSearch::NamespaceOnly {
            namespace: "media".into(),
            covering: "Repository/nas".into(),
        }
    );
    let warning = found.search.incomplete_warning().expect("warns");
    assert!(
        warning.contains("only namespace media was searched"),
        "{warning}"
    );
    assert!(warning.contains("Repository/nas"), "{warning}");
    let seen = log.lock().unwrap().clone();
    assert_eq!(seen.len(), 3, "{seen:?}");
    assert!(seen[1].starts_with(&format!("GET {ALL}")), "{seen:?}");
    assert!(seen[2].starts_with(&format!("GET {NS}")), "{seen:?}");

    // Fallback with no covering Maintenance: NotFound names the blind spot.
    let client = crate::testutil::mock_client(Default::default(), |_m, path| match path {
        ALL => crate::testutil::forbidden_status("maintenances is forbidden"),
        _ => maint_list(vec![]),
    });
    let err = resolve(&run_ctx(client), &target).await.unwrap_err();
    assert!(matches!(err, OpsError::NotFound { .. }), "{err:?}");
    assert!(
        err.to_string()
            .contains("one in another namespace may cover it"),
        "{err}"
    );
}

#[test]
fn run_patch_always_sets_both_annotations() {
    // A stale run-mode=full must never leak into a later quick request.
    let p = run_patch("2026-06-11T12:00:00Z", ManualRunMode::Quick);
    assert_eq!(
        p["metadata"]["annotations"]["kopiur.home-operations.com/run-requested"],
        "2026-06-11T12:00:00Z"
    );
    assert_eq!(
        p["metadata"]["annotations"]["kopiur.home-operations.com/run-mode"],
        "quick"
    );
    let p = run_patch("2026-06-11T12:00:00Z", ManualRunMode::Full);
    assert_eq!(
        p["metadata"]["annotations"]["kopiur.home-operations.com/run-mode"],
        "full"
    );
}

#[test]
fn answered_matches_only_this_request_and_is_exhaustive() {
    let with_manual = |requested: &str, phase: &str| {
        let mut m = base("m", "Repository", "nas");
        m.status = Some(kopiur_api::MaintenanceStatus {
            manual_run: Some(
                serde_json::from_value(serde_json::json!({
                    "requestedAt": requested,
                    "mode": "quick",
                    "phase": phase
                }))
                .unwrap(),
            ),
            ..Default::default()
        });
        m
    };
    let ts = "2026-06-11T12:00:00Z";
    assert!(answered(&with_manual(ts, "Running"), ts).is_none());
    assert!(matches!(
        answered(&with_manual(ts, "Succeeded"), ts),
        Some(Ok(_))
    ));
    assert!(matches!(
        answered(&with_manual(ts, "Failed"), ts),
        Some(Err(_))
    ));
    // A PREVIOUS request's terminal answer must not satisfy this one.
    assert!(answered(&with_manual("2026-06-11T11:00:00Z", "Succeeded"), ts).is_none());
    // No manual status at all: keep waiting.
    assert!(answered(&base("m", "Repository", "nas"), ts).is_none());
}

#[test]
fn failure_detail_carries_the_condition_reason() {
    let mut m = base("m", "Repository", "nas");
    m.status = Some(kopiur_api::MaintenanceStatus {
        conditions: vec![k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition {
            type_: "Ready".into(),
            status: "False".into(),
            reason: "MaintenanceFailed".into(),
            message: "manual maintenance Job failed; see the Job/pod logs".into(),
            last_transition_time: k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
                "2026-06-11T12:00:00Z".parse().unwrap(),
            ),
            observed_generation: None,
        }],
        ..Default::default()
    });
    let detail = failure_detail(&m, "2026-06-11T12:00:00Z");
    assert!(
        detail.contains("manual run (requested 2026-06-11T12:00:00Z) failed"),
        "{detail}"
    );
    assert!(detail.contains("MaintenanceFailed"), "{detail}");
    assert!(
        detail.contains("kopiur.home-operations.com/maintenance=m"),
        "{detail}"
    );
}

#[test]
fn the_run_request_patch_is_attributed_to_the_contexts_field_manager() {
    // `request_run` builds its PatchParams with `merge_patch_params(&ctx.
    // field_manager)`; this module holds no manager string of its own any
    // more, so the CLI and a server are told apart in `managedFields`.
    let cli = merge_patch_params("kubectl-kopiur");
    assert_eq!(cli.field_manager.as_deref(), Some("kubectl-kopiur"));
    let ui = merge_patch_params("kopiur-web-ui");
    assert_eq!(ui.field_manager.as_deref(), Some("kopiur-web-ui"));
    assert!(!cli.force, "a run request must not force-take ownership");
}

#[test]
fn the_logs_hint_for_a_long_name_selects_the_bounded_label_value() {
    // #887: the controller stamps `label_value(name)` on maintenance Jobs.
    let long = "m".repeat(100);
    let detail = failure_detail(&base(&long, "Repository", "nas"), "2026-06-11T12:00:00Z");
    let want = format!(
        "kopiur.home-operations.com/maintenance={}",
        kopiur_api::naming::label_value(&long)
    );
    assert!(detail.contains(&want), "{detail}");
}

/// Nothing covers a repository behind a kopia server, and nothing should. "Not found"
/// would send its reader off to create a Maintenance, which is refused there.
#[tokio::test]
async fn a_run_on_a_kopia_server_says_who_runs_maintenance() {
    const ALL: &str = "/apis/kopiur.home-operations.com/v1alpha1/maintenances";
    const REPO: &str =
        "/apis/kopiur.home-operations.com/v1alpha1/namespaces/media/repositories/nas";
    let run = |backend: serde_json::Value| async move {
        let client = crate::testutil::mock_client(Default::default(), move |_m, path| match path {
            ALL => maint_list(vec![]),
            REPO => (
                http::StatusCode::OK,
                serde_json::json!({
                    "apiVersion": kopiur_api::consts::API_VERSION,
                    "kind": "Repository",
                    "metadata": { "name": "nas", "namespace": "media" },
                    "spec": { "backend": backend },
                }),
            ),
            other => panic!("unexpected request to {other}"),
        });
        let target = MaintenanceTarget::ByRepository {
            kind: RepositoryKind::Repository,
            name: "nas".into(),
        };
        resolve(&run_ctx(client), &target).await.err().unwrap()
    };
    let err = run(serde_json::json!({ "kopiaServer": {
        "url": "https://kopia:51515",
        "login": { "username": "u", "hostname": "h", "passwordSecretRef": { "name": "p" } },
    } }))
    .await;
    assert!(matches!(err, OpsError::ServerRunsMaintenance(_)), "{err:?}");
    let msg = err.to_string();
    assert!(msg.contains("Repository/nas"), "{msg}");
    assert!(msg.contains("whoever runs that server"), "{msg}");
    assert!(msg.contains("Fix: "), "{msg}");

    let err = run(serde_json::json!({ "s3": { "bucket": "b" } })).await;
    assert!(matches!(err, OpsError::NotFound { .. }), "{err:?}");
}

/// A Maintenance somebody wrote by hand for such a repository is refused by the
/// operator, which would leave a request for a run unanswered. So none is stamped,
/// whether the run names the repository or the Maintenance, here a cross-namespace one.
#[tokio::test]
async fn a_maintenance_for_a_kopia_server_is_never_asked_to_run() {
    const API: &str = "/apis/kopiur.home-operations.com/v1alpha1";
    let resolved = |target: MaintenanceTarget, ref_ns: &'static str, backend: serde_json::Value| async move {
        let client = crate::testutil::mock_client(Default::default(), move |method, path| {
            assert_eq!(method, http::Method::GET, "nothing is written: {path}");
            let covering = maint_json("by-hand", "media", Some(ref_ns));
            match path.strip_prefix(API).unwrap() {
                "/maintenances" => maint_list(vec![covering]),
                "/namespaces/media/maintenances/by-hand" => (http::StatusCode::OK, covering),
                p if p == format!("/namespaces/{ref_ns}/repositories/nas") => (
                    http::StatusCode::OK,
                    serde_json::json!({
                        "apiVersion": kopiur_api::consts::API_VERSION,
                        "kind": "Repository",
                        "metadata": { "name": "nas", "namespace": ref_ns },
                        "spec": { "backend": backend },
                    }),
                ),
                other => panic!("unexpected request to {other}"),
            }
        });
        resolve(&run_ctx(client), &target).await
    };
    let by_repository = || MaintenanceTarget::ByRepository {
        kind: RepositoryKind::Repository,
        name: "nas".into(),
    };
    let named = || MaintenanceTarget::Named("by-hand".into());
    let server = serde_json::json!({ "kopiaServer": {
        "url": "https://kopia:51515",
        "login": { "username": "u", "hostname": "h", "passwordSecretRef": { "name": "p" } },
    } });
    for (target, ref_ns) in [
        (by_repository(), "media"),
        (named(), "media"),
        (named(), "infra"),
    ] {
        let got = resolved(target, ref_ns, server.clone()).await;
        let err = got.map(|r| r.maintenance.name_any()).unwrap_err();
        assert!(matches!(err, OpsError::ServerRunsMaintenance(_)), "{err:?}");
        assert!(err.to_string().contains("Repository/nas"), "{err}");
    }
    let direct = serde_json::json!({ "s3": { "bucket": "b" } });
    for target in [by_repository(), named()] {
        let found = resolved(target, "media", direct.clone()).await.unwrap();
        assert_eq!(found.maintenance.name_any(), "by-hand");
    }
}
