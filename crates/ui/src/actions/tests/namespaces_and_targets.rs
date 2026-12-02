//! The namespace requirement, the no-cache-reads rule for mutations, and maintenance targets.

use super::*;

// --- namespace requirement ---------------------------------------------

#[test]
fn a_namespaced_kind_without_a_namespace_is_a_400_not_an_empty_url() {
    // An empty string is "unset" here exactly as it is everywhere else in
    // this crate: a Helm chart routinely renders a nulled value as `""`.
    for missing in [None, Some("")] {
        let error = action_namespace(true, "SnapshotPolicy", missing).expect_err("must be refused");
        assert_eq!(error.status(), Status::BAD_REQUEST);
        assert!(
            error.0.what.contains("SnapshotPolicy"),
            "the refusal names the kind: {}",
            error.0.what
        );
    }
    assert_eq!(
        action_namespace(true, "SnapshotPolicy", Some("prod")).expect("ok"),
        Some("prod".to_string())
    );
}

#[test]
fn a_cluster_scoped_kind_needs_no_namespace_and_ignores_one_sent_anyway() {
    assert_eq!(
        action_namespace(false, "ClusterRepository", None).expect("ok"),
        None
    );
    assert_eq!(
        action_namespace(false, "ClusterRepository", Some("prod")).expect("ok"),
        None,
        "a ClusterRepository has no namespace for one to mean anything in"
    );
}

#[tokio::test]
async fn a_required_namespace_sent_empty_is_a_400_not_a_request_to_an_empty_collection() {
    // `SnapshotNowBody::namespace` is a required `String`, which stops the
    // key being absent but not its value being `""` — and `Api::namespaced(
    // client, "")` would happily build `.../namespaces//snapshotpolicies`.
    // Every namespace input goes through `require_namespace` for this.
    let response = app()
        .oneshot(spa_request(
            "POST",
            "/actions/snapshot-now",
            r#"{"namespace":"","policy":"nightly","tags":[],"pin":false}"#,
        ))
        .await
        .expect("response");

    assert_eq!(response.status(), Status::BAD_REQUEST);
    let problem = problem_of(response).await;
    assert_eq!(problem.r#type, "urn:kopiur:problem:invalid-body");
    assert!(
        problem.what.contains("namespace is required"),
        "{}",
        problem.what
    );
}

#[test]
fn every_namespace_input_shares_one_guard() {
    for kind in ["SnapshotPolicy", "Restore", "Maintenance", "Snapshot"] {
        let error = require_namespace(kind, "").expect_err("empty must be refused");
        assert_eq!(error.status(), Status::BAD_REQUEST, "{kind}");
        assert!(error.0.what.contains(kind), "{}", error.0.what);
    }
    assert_eq!(require_namespace("Restore", "prod").expect("ok"), "prod");
}

// --- mutations never read from the cache --------------------------------

#[test]
fn no_mutation_reads_through_the_reflector_cache() {
    // The rule from the module header, asserted against the source itself:
    // a write-consequential read must not be served from a watch-fed store
    // that is one lag behind and SAR-gated with a TTL. `snapshot_now`'s
    // policy read is the one that matters — it decides how many Snapshots
    // get created — but the rule is module-wide so it stays greppable.
    // Every non-test file of the module: the rule is module-wide, so a
    // handler moved into a new submodule must be added here to stay covered.
    let sources = [
        include_str!("../mod.rs"),
        include_str!("../extract.rs"),
        include_str!("../handlers.rs"),
        include_str!("../receipts.rs"),
        include_str!("../restore_mapping.rs"),
        include_str!("../targets.rs"),
    ];
    // Comment lines are skipped, so the module header may state the rule in
    // the same words the check looks for.
    let offending: Vec<&str> = sources
        .iter()
        .map(|source| {
            source
                .split("#[cfg(test)]")
                .next()
                .expect("the non-test half of this file")
        })
        .flat_map(str::lines)
        .filter(|line| !line.trim_start().starts_with("//"))
        .filter(|line| line.contains("app.source") || line.contains("cache::Source"))
        .collect();
    assert!(
        offending.is_empty(),
        "actions/ must never read through crate::cache::Source: {offending:?}"
    );
}

// --- maintenance target -------------------------------------------------

fn maintenance_body(
    name: Option<&str>,
    repository: Option<RepositoryRefBody>,
) -> MaintenanceRunBody {
    MaintenanceRunBody {
        namespace: "prod".to_string(),
        name: name.map(str::to_string),
        repository,
        mode: "quick".to_string(),
    }
}

fn repo_body(kind: &str, name: &str) -> RepositoryRefBody {
    RepositoryRefBody {
        kind: kind.to_string(),
        name: name.to_string(),
        namespace: None,
    }
}

#[test]
fn a_maintenance_run_names_its_target_by_name_or_by_repository() {
    assert_eq!(
        maintenance_target(&maintenance_body(Some("nas-maint"), None)).expect("ok"),
        MaintenanceTarget::Named("nas-maint".to_string())
    );
    assert_eq!(
        maintenance_target(&maintenance_body(
            None,
            Some(repo_body("cluster-repository", "nas"))
        ))
        .expect("ok"),
        MaintenanceTarget::ByRepository {
            kind: RepositoryKind::ClusterRepository,
            name: "nas".to_string(),
        }
    );
}

#[test]
fn naming_both_or_neither_maintenance_target_is_a_400() {
    let both = maintenance_target(&maintenance_body(
        Some("nas-maint"),
        Some(repo_body("repository", "nas")),
    ))
    .expect_err("both is ambiguous");
    assert_eq!(both.status(), Status::BAD_REQUEST);
    assert!(both.0.what.contains("exactly one"), "{}", both.0.what);

    let neither = maintenance_target(&maintenance_body(None, None)).expect_err("neither");
    assert_eq!(neither.status(), Status::BAD_REQUEST);
    assert!(neither.0.what.contains("exactly one"), "{}", neither.0.what);
}

#[test]
fn a_maintenance_target_with_an_unknown_repository_kind_is_a_400() {
    let error = maintenance_target(&maintenance_body(None, Some(repo_body("Pod", "nas"))))
        .expect_err("must be refused");
    assert_eq!(error.status(), Status::BAD_REQUEST);
}
