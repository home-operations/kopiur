use super::*;
use crate::error::RepositoryError;

// --- validate_repository_ref ---

#[test]
fn cluster_repo_ref_forbids_namespace() {
    let err = validate_repository_ref(&repo_ref(RepositoryKind::ClusterRepository, Some("x")))
        .unwrap_err();
    assert_eq!(
        err,
        ValidationError::Repository(RepositoryError::ClusterRepoNamespaceForbidden {
            namespace: "x".to_string()
        })
    );
}

#[test]
fn cluster_repo_ref_without_namespace_ok() {
    assert!(validate_repository_ref(&repo_ref(RepositoryKind::ClusterRepository, None)).is_ok());
}

#[test]
fn namespaced_repo_ref_allows_namespace() {
    assert!(validate_repository_ref(&repo_ref(RepositoryKind::Repository, Some("other"))).is_ok());
    assert!(validate_repository_ref(&repo_ref(RepositoryKind::Repository, None)).is_ok());
}

// --- validate_consumer_against_cluster_repo ---

#[test]
fn consumer_allowed_via_list() {
    let allowed = AllowedNamespaces::List(vec!["billing".into(), "staging".into()]);
    assert!(validate_consumer_against_cluster_repo("billing", "repo", &allowed, None).is_ok());
}

#[test]
fn consumer_denied_via_list() {
    let allowed = AllowedNamespaces::List(vec!["billing".into()]);
    let err = validate_consumer_against_cluster_repo("evil", "repo", &allowed, None).unwrap_err();
    assert_eq!(
        err,
        ValidationError::Repository(RepositoryError::ConsumerNamespaceNotAllowed {
            namespace: "evil".to_string(),
            repo: "repo".to_string()
        })
    );
}

#[test]
fn consumer_allowed_via_all_true_denied_via_all_false() {
    assert!(
        validate_consumer_against_cluster_repo("any", "repo", &AllowedNamespaces::All(true), None)
            .is_ok()
    );
    assert!(
        validate_consumer_against_cluster_repo("any", "repo", &AllowedNamespaces::All(false), None)
            .is_err()
    );
}

#[test]
fn consumer_allowed_via_selector_match() {
    let sel = LabelSelector {
        match_labels: Some(BTreeMap::from([(
            "kopiur.home-operations.com/tier".to_string(),
            "enterprise".to_string(),
        )])),
        ..Default::default()
    };
    let allowed = AllowedNamespaces::Selector(sel);
    let labels = BTreeMap::from([(
        "kopiur.home-operations.com/tier".to_string(),
        "enterprise".to_string(),
    )]);
    assert!(validate_consumer_against_cluster_repo("ns", "repo", &allowed, Some(&labels)).is_ok());
}

#[test]
fn consumer_denied_via_selector_mismatch() {
    let sel = LabelSelector {
        match_labels: Some(BTreeMap::from([(
            "kopiur.home-operations.com/tier".to_string(),
            "enterprise".to_string(),
        )])),
        ..Default::default()
    };
    let allowed = AllowedNamespaces::Selector(sel);
    let labels = BTreeMap::from([(
        "kopiur.home-operations.com/tier".to_string(),
        "free".to_string(),
    )]);
    assert!(validate_consumer_against_cluster_repo("ns", "repo", &allowed, Some(&labels)).is_err());
}

#[test]
fn selector_without_labels_fails_closed() {
    let allowed = AllowedNamespaces::Selector(LabelSelector::default());
    let err = validate_consumer_against_cluster_repo("ns", "repo", &allowed, None).unwrap_err();
    assert_eq!(
        err,
        ValidationError::Repository(RepositoryError::SelectorLabelsUnavailable {
            namespace: "ns".to_string(),
            repo: "repo".to_string()
        })
    );
}

/// The tenancy gate is now evaluated by the CONTROLLER too (issue #677: a
/// consumer admitted while its ClusterRepository did not exist yet), so the
/// shared validator must fail CLOSED on `matchExpressions` — the old
/// "treated as no constraint" posture would let any namespace through a
/// `matchExpressions`-only gate once admission is out of the picture.
#[test]
fn selector_match_expressions_are_evaluated_fail_closed() {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelectorRequirement;
    let req = |operator: &str, values: Option<Vec<&str>>| LabelSelectorRequirement {
        key: "tier".into(),
        operator: operator.into(),
        values: values.map(|v| v.into_iter().map(String::from).collect()),
    };
    let gate = |r: LabelSelectorRequirement| {
        AllowedNamespaces::Selector(LabelSelector {
            match_expressions: Some(vec![r]),
            ..Default::default()
        })
    };
    let gold = BTreeMap::from([("tier".to_string(), "gold".to_string())]);
    let none = BTreeMap::new();
    let check = |allowed: &AllowedNamespaces, labels: &BTreeMap<String, String>| {
        validate_consumer_against_cluster_repo("ns", "repo", allowed, Some(labels)).is_ok()
    };
    assert!(check(&gate(req("In", Some(vec!["gold"]))), &gold));
    assert!(!check(&gate(req("In", Some(vec!["silver"]))), &gold));
    assert!(!check(&gate(req("In", Some(vec!["gold"]))), &none));
    assert!(check(&gate(req("NotIn", Some(vec!["silver"]))), &gold));
    assert!(!check(&gate(req("NotIn", Some(vec!["gold"]))), &gold));
    assert!(check(&gate(req("Exists", None)), &gold));
    assert!(!check(&gate(req("Exists", None)), &none));
    assert!(check(&gate(req("DoesNotExist", None)), &none));
    assert!(!check(&gate(req("DoesNotExist", None)), &gold));
    // An operator this build does not know is a DENY on a security gate.
    assert!(!check(&gate(req("Bogus", None)), &gold));
}
