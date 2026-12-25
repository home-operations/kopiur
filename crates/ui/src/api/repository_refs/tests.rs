use super::*;
use kopiur_api::testutil::from_yaml;

/// Lists that covered the whole cluster and found exactly `keys`
/// (`Repository/media/nas`, `ClusterRepository/shared`).
pub(crate) fn everywhere(keys: &[&str]) -> ListedRepositories {
    listed(keys, Visibility::All, Visibility::All)
}

/// Lists that found `keys` and reached only as far as given.
pub(crate) fn listed(
    keys: &[&str],
    namespaced: Visibility,
    cluster: Visibility,
) -> ListedRepositories {
    ListedRepositories {
        keys: keys.iter().map(ToString::to_string).collect(),
        namespaced,
        cluster,
    }
}

/// A list that covered only `namespace`.
pub(crate) fn only(namespace: &str) -> Visibility {
    Visibility::Namespaces([namespace.to_string()].into())
}

fn repository(namespace: Option<&str>, name: &str) -> RepositoryRef {
    RepositoryRef {
        kind: RepositoryKind::Repository,
        name: name.into(),
        namespace: namespace.map(Into::into),
    }
}

fn cluster(name: &str) -> RepositoryRef {
    RepositoryRef {
        kind: RepositoryKind::ClusterRepository,
        name: name.into(),
        namespace: None,
    }
}

#[test]
fn a_reference_is_missing_only_where_the_list_reached() {
    let all = everywhere(&["Repository/media/nas", "ClusterRepository/shared"]);
    assert_eq!(
        all.presence(&repository(None, "nas"), "media"),
        RefPresence::Listed
    );
    assert_eq!(
        all.presence(&repository(None, "nas"), "infra"),
        RefPresence::Missing,
        "an absent namespace is the owner's"
    );
    assert_eq!(
        all.presence(&cluster("shared"), "media"),
        RefPresence::Listed
    );
    assert_eq!(
        all.presence(&cluster("gone"), "media"),
        RefPresence::Missing
    );

    // `?namespace=media`, and no right to list ClusterRepositories.
    let narrow = listed(&["Repository/media/nas"], only("media"), nowhere());
    assert_eq!(
        narrow.presence(&repository(None, "gone"), "media"),
        RefPresence::Missing
    );
    assert_eq!(
        narrow.presence(&repository(Some("infra"), "nas"), "media"),
        RefPresence::NotVisible
    );
    assert_eq!(
        narrow.presence(&cluster("shared"), "media"),
        RefPresence::NotVisible
    );
}

#[test]
fn only_missing_repositories_are_reported_for_a_policy() {
    let policy: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: nightly, namespace: media }
spec:
  repositories:
    - { kind: Repository, name: nas }
    - { kind: Repository, name: gone }
    - { kind: Repository, name: nas, namespace: infra }
  sources: [{ pvc: { name: data } }]
"#,
    );
    let narrow = listed(&["Repository/media/nas"], only("media"), Visibility::All);
    assert_eq!(narrow.missing_for(&policy), ["Repository/media/gone"]);
    assert_eq!(
        referenced_namespaces(policy_references(&[Arc::new(policy)])),
        ["infra".to_string(), "media".to_string()].into(),
        "the namespaces a restricted caller's rights are checked in"
    );
}

/// A page that lists repositories only for context answers without them; a
/// failure that is not a refusal still fails it.
#[test]
fn a_refused_list_is_tolerated_and_any_other_failure_is_not() {
    let failure = |code: u16| -> Result<Vec<Arc<Repository>>, OpsError> {
        Err(kopiur_ops::classify_kube(
            "list",
            "Repository",
            "repositories",
            None,
            None,
            kube::Error::Api(
                kube::core::Status::failure("no", "Reason")
                    .with_code(code)
                    .boxed(),
            ),
        ))
    };
    assert!(listed_or_refused(failure(403)).unwrap().is_none());
    assert!(listed_or_refused(failure(500)).is_err());
}

/// An empty namespace is no namespace: it is never listed (its URL would be the
/// cluster-wide one), and nothing is claimed about the repository.
#[test]
fn an_empty_namespace_is_neither_looked_up_nor_called_missing() {
    let empty = repository(Some(""), "nas");
    assert_eq!(
        everywhere(&[]).presence(&empty, "media"),
        RefPresence::NotVisible
    );
    assert_eq!(
        everywhere(&[]).presence(&repository(None, "nas"), ""),
        RefPresence::NotVisible
    );
    let refs = [(&empty, "media")];
    assert!(referenced_namespaces(refs).is_empty());
}

/// Many referenced namespaces are looked up a few at a time: not one by one,
/// which would make the page as slow as their sum, and not all at once.
#[tokio::test]
async fn referenced_namespaces_are_listed_with_bounded_concurrency() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let (now, peak, total) = <(Arc<AtomicUsize>, Arc<AtomicUsize>, Arc<AtomicUsize>)>::default();
    let counters = (now, Arc::clone(&peak), Arc::clone(&total));
    let client = kube::Client::new(
        tower::service_fn(move |_: http::Request<kube::client::Body>| {
            let (now, peak, total) = counters.clone();
            async move {
                total.fetch_add(1, SeqCst);
                peak.fetch_max(now.fetch_add(1, SeqCst) + 1, SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                now.fetch_sub(1, SeqCst);
                let list = r#"{"metadata":{},"items":[]}"#;
                Ok::<_, std::convert::Infallible>(http::Response::new(kube::client::Body::from(
                    list.as_bytes().to_vec(),
                )))
            }
        }),
        "default",
    );
    let ana = Identity {
        user: "ana".into(),
        groups: Vec::new(),
        dropped_groups: Vec::new(),
        email: None,
        extra: Default::default(),
        source: kopiur_ui_model::identity::IdentitySource::TrustedHeaders,
    };
    let asked: BTreeSet<String> = (0..10).map(|i| format!("ns-{i}")).collect();
    let listed = ListedRepositories::covering(
        &Source::Impersonated,
        &ana,
        &client,
        Some("media"),
        Some(&[]),
        Some(&[]),
        &asked,
    )
    .await
    .unwrap();
    assert_eq!(total.load(SeqCst), 10);
    let peak = peak.load(SeqCst);
    assert!((2..=4).contains(&peak), "{peak} at once");
    for ns in &asked {
        assert_eq!(
            listed.presence(&repository(Some(ns), "nas"), "media"),
            RefPresence::Missing
        );
    }
}
