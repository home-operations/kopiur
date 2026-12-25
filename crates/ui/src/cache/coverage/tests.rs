use std::collections::BTreeMap;

use kopiur_api::{ClusterRepository, Repository};
use kopiur_ui_model::identity::IdentitySource;

use super::*;

fn ana() -> Identity {
    Identity {
        user: "ana".into(),
        groups: Vec::new(),
        dropped_groups: Vec::new(),
        email: None,
        extra: BTreeMap::new(),
        source: IdentitySource::TrustedHeaders,
    }
}

/// A list that answered covered what it asked for: the one namespace, or
/// everything. A namespace means nothing to a cluster-scoped kind.
#[tokio::test]
async fn an_impersonated_list_covers_exactly_what_it_asked_for() {
    let source = Source::Impersonated;
    let asked = BTreeSet::from(["infra".to_string()]);
    let namespaced = source
        .list_coverage::<Repository>(&ana(), Some("media"), &asked)
        .await
        .unwrap();
    assert_eq!(
        namespaced,
        Visibility::Namespaces(["media".to_string()].into())
    );
    let everywhere = source
        .list_coverage::<Repository>(&ana(), None, &asked)
        .await
        .unwrap();
    assert_eq!(everywhere, Visibility::All);
    let cluster = source
        .list_coverage::<ClusterRepository>(&ana(), Some("media"), &asked)
        .await
        .unwrap();
    assert_eq!(cluster, Visibility::All);
}

/// The cache's [`Source`], over empty stores and an API server that allows
/// `list` only where `allowed` says so: `(resource, namespace)`, with no
/// namespace for cluster-wide.
fn cached(allowed: &'static [(&'static str, Option<&'static str>)]) -> Source {
    use kube::runtime::reflector::store;
    let client = kopiur_testkit::routed_client("default", move |req| {
        assert!(
            req.path.ends_with("/subjectaccessreviews"),
            "the cache asks for nothing else: {}",
            req.path
        );
        let asked = &req.body["spec"]["resourceAttributes"];
        assert_eq!(asked["verb"], "list");
        assert_eq!(req.body["spec"]["user"], "ana");
        let allow = allowed.iter().any(|(resource, namespace)| {
            asked["resource"] == *resource && asked["namespace"].as_str() == *namespace
        });
        let mut review = req.body.clone();
        review["status"] = serde_json::json!({ "allowed": allow });
        (http::StatusCode::CREATED, review)
    });
    let metrics = std::sync::Arc::new(crate::metrics::UiMetrics::new(std::sync::Arc::new(
        kopiur_telemetry::MetricsProvider::new("kopiur-ui-coverage-test"),
    )));
    Source::Cache {
        stores: super::super::Stores {
            repositories: store().0,
            cluster_repositories: store().0,
            policies: store().0,
            snapshots: store().0,
            schedules: store().0,
            restores: store().0,
            maintenances: store().0,
            repository_replications: store().0,
            snapshot_replications: store().0,
        },
        sar: super::super::SarCache::new(client, std::time::Duration::from_secs(60), 64, metrics),
    }
}

/// The cache filters a cluster-wide list silently, so for a caller restricted to
/// some namespaces it covered those and no others, and no cluster-scoped kind.
#[tokio::test]
async fn a_cached_list_covers_only_what_the_caller_may_list() {
    let asked = BTreeSet::from(["infra".to_string(), "media".to_string()]);
    let restricted = cached(&[("repositories", Some("media"))]);
    let repositories = restricted
        .list_coverage::<Repository>(&ana(), None, &asked)
        .await
        .unwrap();
    assert_eq!(
        repositories,
        Visibility::Namespaces(["media".to_string()].into())
    );
    let cluster = restricted
        .list_coverage::<ClusterRepository>(&ana(), None, &BTreeSet::new())
        .await
        .unwrap();
    assert_eq!(cluster, Visibility::Namespaces(BTreeSet::new()));

    let admin = cached(&[("repositories", None), ("clusterrepositories", None)]);
    for coverage in [
        admin
            .list_coverage::<Repository>(&ana(), None, &asked)
            .await,
        admin
            .list_coverage::<ClusterRepository>(&ana(), None, &asked)
            .await,
    ] {
        assert_eq!(coverage.unwrap(), Visibility::All);
    }
}
