use super::*;
use kopiur_ops::OpsErrorKind;
use kube::Resource;

/// Every `PLURAL` must be the plural `kube::Resource` derives from the CRD
/// definition. This is the assertion that matters most in this file: the
/// plural is what a `SubjectAccessReview` and an RBAC rule are written
/// against, so a typo would ask the apiserver about a resource that does not
/// exist — and an authorizer's answer for a nonexistent resource is a
/// confident, useless "no".
#[test]
fn every_plural_matches_the_generated_crd() {
    fn check<K: KopiurKind>() {
        assert_eq!(
            K::PLURAL,
            <K as Resource>::plural(&()).as_ref(),
            "{}: KopiurKind::PLURAL must match the CRD's real plural",
            K::KIND,
        );
        assert_eq!(
            K::KIND,
            <K as Resource>::kind(&()).as_ref(),
            "KopiurKind::KIND must match the type's real kind",
        );
        assert_eq!(
            <K as Resource>::group(&()).as_ref(),
            authz::KOPIUR_GROUP,
            "{}: every KopiurKind lives in the kopiur API group",
            K::KIND,
        );
    }

    let _: [(); 9] = for_each_kopiur_kind!(check);
}

/// Reads a kube scope marker as a `bool`, so [`KopiurKind::NAMESPACED`] can
/// be checked against the type system's own answer instead of against a
/// string the same author wrote twice.
trait ScopeIsNamespaced {
    const NAMESPACED: bool;
}
impl ScopeIsNamespaced for kube::core::NamespaceResourceScope {
    const NAMESPACED: bool = true;
}
impl ScopeIsNamespaced for kube::core::ClusterResourceScope {
    const NAMESPACED: bool = false;
}

/// `NAMESPACED` decides whether a read builds a namespaced URL and whether a
/// namespace SAR is even meaningful. Getting it backwards would authorize a
/// namespaced read cluster-wide, so it is checked against `K::Scope` — the
/// marker type `kube` derives from the CRD itself — rather than against a
/// restated kind name.
#[test]
fn namespaced_agrees_with_the_types_own_kube_scope() {
    fn check<K: KopiurKind>()
    where
        K::Scope: ScopeIsNamespaced,
    {
        assert_eq!(
            K::NAMESPACED,
            <K::Scope as ScopeIsNamespaced>::NAMESPACED,
            "{}: NAMESPACED disagrees with the type's kube::Resource::Scope",
            K::KIND,
        );
    }

    let _: [(); 9] = for_each_kopiur_kind!(check);
}

/// `ClusterRepository` is the sole cluster-scoped kind — the fact the rest of
/// the crate's scope handling is written around.
#[test]
fn exactly_one_kind_is_cluster_scoped() {
    fn is_namespaced<K: KopiurKind>() -> bool {
        K::NAMESPACED
    }
    let flags: [bool; 9] = for_each_kopiur_kind!(is_namespaced);

    assert_eq!(
        flags.iter().filter(|n| **n).count(),
        8,
        "eight of the nine kinds are namespaced; ClusterRepository is the exception",
    );
}

/// The `Impersonated` path's URL must match the kind's scope. A namespaced
/// read has to hit `/namespaces/<ns>/…`, and a cluster-scoped one must never
/// name a namespace even when a caller supplies one — that URL 404s in a way
/// that reads like the object is missing.
// `#[tokio::test]`: `kube::Client::new` wraps the service in a `tower::Buffer`,
// which spawns its worker on the current runtime.
#[tokio::test]
async fn the_impersonated_api_url_matches_the_kinds_scope() {
    // `Client::new` takes any tower service; the request is never sent, so a
    // service that would panic if called is exactly right here.
    let client = kube::Client::new(
        tower::service_fn(|_req: http::Request<kube::client::Body>| async {
            unreachable!("the URL is built without issuing a request");
            #[allow(unreachable_code)]
            Ok::<_, std::convert::Infallible>(http::Response::new(kube::client::Body::empty()))
        }),
        "default",
    );

    let namespaced = Snapshot::api(client.clone(), Some("prod"));
    assert_eq!(namespaced.namespace(), Some("prod"));
    assert!(
        namespaced
            .resource_url()
            .contains("/namespaces/prod/snapshots"),
        "{}",
        namespaced.resource_url(),
    );

    let all = Snapshot::api(client.clone(), None);
    assert_eq!(all.namespace(), None);
    assert!(!all.resource_url().contains("/namespaces/"));

    // The case only a scope-aware constructor gets right.
    let cluster = ClusterRepository::api(client, Some("prod"));
    assert_eq!(cluster.namespace(), None);
    assert!(
        !cluster.resource_url().contains("/namespaces/"),
        "a cluster-scoped read must ignore a namespace, not encode one: {}",
        cluster.resource_url(),
    );
}

/// Nine kinds, nine distinct plurals. A duplicated plural would silently
/// authorize one kind's reads against another's RBAC.
#[test]
fn the_nine_kinds_have_nine_distinct_plurals() {
    fn plural_of<K: KopiurKind>() -> &'static str {
        K::PLURAL
    }
    let plurals: [&'static str; 9] = for_each_kopiur_kind!(plural_of);

    let unique: BTreeSet<&'static str> = plurals.iter().copied().collect();
    assert_eq!(unique.len(), 9, "duplicate plural among the Kopiur kinds");
}

/// A denied cache-backed `get` must be indistinguishable from a real
/// apiserver 403 — same variant, same kind classification, and a message
/// that names the resource and the scope so the user knows what to ask for.
#[test]
fn a_denied_cache_get_looks_exactly_like_an_apiserver_403() {
    let err = forbidden::<Snapshot>("get", Some("prod"), Some("nightly"));

    assert_eq!(err.kind(), OpsErrorKind::Forbidden);
    let rendered = err.to_string();
    assert!(rendered.contains("snapshots"), "{rendered}");
    assert!(rendered.contains("in namespace prod"), "{rendered}");
    assert!(
        rendered.contains("Fix:"),
        "every OpsError carries a remediation: {rendered}",
    );

    match err {
        OpsError::Forbidden {
            verb,
            resource,
            ref source,
            ..
        } => {
            assert_eq!(verb, "get");
            assert_eq!(resource, "snapshots");
            match source.as_ref() {
                kube::Error::Api(status) => assert_eq!(status.code, 403),
                other => panic!("expected an Api error, got {other:?}"),
            }
        }
        other => panic!("expected Forbidden, got {other:?}"),
    }
}

/// A cluster-scoped kind has no namespace to name, so its 403 must not claim
/// one.
#[test]
fn a_cluster_scoped_denial_names_no_namespace() {
    let rendered = forbidden::<ClusterRepository>("get", None, Some("central")).to_string();
    assert!(rendered.contains("clusterrepositories"), "{rendered}");
    assert!(
        !rendered.contains("in namespace"),
        "a cluster-scoped resource has no namespace: {rendered}",
    );
}

/// A collection-level denial must name the resource but no object — the
/// apiserver's own shape for a forbidden list. A message claiming an object
/// name the caller never asked for would send them looking for the wrong
/// thing.
#[test]
fn a_denied_list_names_the_resource_but_no_object() {
    let err = forbidden::<Snapshot>("list", Some("prod"), None);

    assert_eq!(err.kind(), OpsErrorKind::Forbidden);
    let rendered = err.to_string();
    assert!(rendered.contains("snapshots"), "{rendered}");
    assert!(rendered.contains("in namespace prod"), "{rendered}");

    match err {
        OpsError::Forbidden {
            verb,
            resource,
            ref source,
            ..
        } => {
            assert_eq!(verb, "list");
            assert_eq!(resource, "snapshots");
            match source.as_ref() {
                kube::Error::Api(status) => {
                    assert_eq!(status.code, 403);
                    // The apiserver's shape for a forbidden collection:
                    // "<plural>.<group> is forbidden: …", with no object.
                    assert!(
                        status
                            .message
                            .starts_with("snapshots.kopiur.home-operations.com is forbidden:"),
                        "a collection denial must not name an object: {}",
                        status.message,
                    );
                }
                other => panic!("expected an Api error, got {other:?}"),
            }
        }
        other => panic!("expected Forbidden, got {other:?}"),
    }
}

/// The rule the two `Source` arms must agree on, in both directions.
///
/// An explicitly-named namespace the caller may not list is a 403 on the
/// impersonated path, so the cache must not answer `[]` — that would tell
/// the user their namespace is empty when they simply may not look at it.
/// A *cluster-wide* list is the opposite: the apiserver returns only what the
/// caller may see, so a caller permitted nowhere legitimately gets `[]`,
/// exactly as `kubectl get -A` does.
#[test]
fn only_an_explicitly_named_namespace_turns_an_empty_visibility_into_a_denial() {
    let nothing = Visibility::Namespaces(BTreeSet::new());
    let something = Visibility::Namespaces(["prod".to_owned()].into());

    assert_eq!(
        denied_namespace(Some("prod"), &nothing),
        Some("prod"),
        "a named namespace the caller may not list is a denial, not an empty list",
    );
    assert_eq!(
        denied_namespace(None, &nothing),
        None,
        "a cluster-wide list by a caller permitted nowhere is an empty list, not a denial",
    );
    assert_eq!(
        denied_namespace(Some("prod"), &something),
        None,
        "a permitted namespace is never a denial",
    );
    assert_eq!(denied_namespace(Some("prod"), &Visibility::All), None);
    assert_eq!(denied_namespace(None, &Visibility::All), None);
}

/// A namespace supplied for the cluster-scoped kind must be dropped before
/// it reaches the store filter, the SAR, the URL, or the error message.
///
/// This is the one place the two `Source` arms could silently disagree:
/// `KopiurKind::api` ignores the namespace for a cluster-scoped kind, so if
/// the `Cache` arm honored it, a caller who passed a namespace would get
/// every `ClusterRepository` from `Impersonated` and none from `Cache`.
#[test]
fn a_namespace_is_dropped_for_the_cluster_scoped_kind() {
    assert_eq!(
        effective_namespace::<ClusterRepository>(Some("prod")),
        None,
        "a cluster-scoped read must ignore a supplied namespace",
    );
    assert_eq!(effective_namespace::<ClusterRepository>(None), None);

    // …and is preserved for every namespaced kind.
    fn check<K: KopiurKind>() {
        if !K::NAMESPACED {
            return;
        }
        assert_eq!(
            effective_namespace::<K>(Some("prod")),
            Some("prod"),
            "{}: a namespaced read must keep its namespace",
            K::KIND,
        );
        assert_eq!(effective_namespace::<K>(None), None);
    }
    let _: [(); 9] = for_each_kopiur_kind!(check);
}

/// The optional-CRD escape hatch is for `SnapshotReplication` alone. If it
/// widened, a missing `snapshots` CRD would render as an empty backup list
/// on a broken cluster — the exact silent-success failure the UI must not
/// have.
#[test]
fn only_snapshot_replication_tolerates_a_missing_crd() {
    let not_found = kube::Error::Api(Box::new(
        kube::core::Status::failure("could not find the requested resource", "NotFound")
            .with_code(404),
    ));

    assert!(kind_absent_and_optional::<SnapshotReplication>(&not_found));

    fn check<K: KopiurKind>() {
        if K::PLURAL == SnapshotReplication::PLURAL {
            return;
        }
        let err = kube::Error::Api(Box::new(
            kube::core::Status::failure("could not find the requested resource", "NotFound")
                .with_code(404),
        ));
        assert!(
            !kind_absent_and_optional::<K>(&err),
            "{}: a missing CRD must be reported, not rendered as an empty list",
            K::KIND,
        );
    }
    let _: [(); 9] = for_each_kopiur_kind!(check);
}

/// Any status other than 404 is a real failure even for the optional kind —
/// a 403 on `snapshotreplications` must not be laundered into an empty list.
#[test]
fn a_non_404_on_the_optional_kind_is_still_an_error() {
    let forbidden_err = kube::Error::Api(Box::new(
        kube::core::Status::failure("denied", "Forbidden").with_code(403),
    ));
    assert!(!kind_absent_and_optional::<SnapshotReplication>(
        &forbidden_err
    ));
}
