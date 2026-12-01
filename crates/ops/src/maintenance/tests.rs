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
    assert!(covers_repository(&m, RepositoryKind::Repository, "nas"));
    assert!(!covers_repository(&m, RepositoryKind::Repository, "other"));
    assert!(!covers_repository(
        &m,
        RepositoryKind::ClusterRepository,
        "nas"
    ));
    let c = base("m", "ClusterRepository", "shared");
    assert!(covers_repository(
        &c,
        RepositoryKind::ClusterRepository,
        "shared"
    ));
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
