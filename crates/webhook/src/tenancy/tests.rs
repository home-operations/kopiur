use super::*;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, LabelSelectorRequirement};

fn labels(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn list_membership_allows() {
    let allowed = AllowedNamespaces::List(vec!["billing".into(), "staging".into()]);
    assert!(evaluate_tenancy("billing", "repo", &allowed, None).is_allow());
}

#[test]
fn list_non_membership_denies() {
    let allowed = AllowedNamespaces::List(vec!["billing".into()]);
    assert!(!evaluate_tenancy("evil", "repo", &allowed, None).is_allow());
}

#[test]
fn all_true_allows_all_false_denies() {
    assert!(evaluate_tenancy("any", "repo", &AllowedNamespaces::All(true), None).is_allow());
    assert!(!evaluate_tenancy("any", "repo", &AllowedNamespaces::All(false), None).is_allow());
}

#[test]
fn selector_match_labels_match_allows() {
    let sel = LabelSelector {
        match_labels: Some(labels(&[("kopiur.home-operations.com/tier", "enterprise")])),
        ..Default::default()
    };
    let allowed = AllowedNamespaces::Selector(sel);
    let ns_labels = labels(&[("kopiur.home-operations.com/tier", "enterprise")]);
    assert!(evaluate_tenancy("ns", "repo", &allowed, Some(&ns_labels)).is_allow());
}

#[test]
fn selector_match_labels_mismatch_denies() {
    let sel = LabelSelector {
        match_labels: Some(labels(&[("kopiur.home-operations.com/tier", "enterprise")])),
        ..Default::default()
    };
    let allowed = AllowedNamespaces::Selector(sel);
    let ns_labels = labels(&[("kopiur.home-operations.com/tier", "free")]);
    assert!(!evaluate_tenancy("ns", "repo", &allowed, Some(&ns_labels)).is_allow());
}

#[test]
fn selector_without_labels_fails_closed() {
    let allowed = AllowedNamespaces::Selector(LabelSelector::default());
    let d = evaluate_tenancy("ns", "repo", &allowed, None);
    assert!(!d.is_allow());
    match d {
        TenancyDecision::Deny(denial) => {
            assert!(matches!(
                denial,
                TenancyDenial::SelectorLabelsUnresolved { .. }
            ));
            assert!(denial.to_string().contains("denying"));
        }
        TenancyDecision::Allow | TenancyDecision::RepoMissing { .. } => unreachable!(),
    }
}

// --- TenancyDenial Display: the deny text reaches the user verbatim in the
// `kubectl apply` rejection, so each variant's message is pinned here — the
// typed refactor must not drift the historical strings. ---

#[test]
fn not_allowed_message_is_byte_identical_to_the_historical_string() {
    let d = TenancyDenial::NotAllowed {
        consumer_namespace: "evil".into(),
        repo_name: "shared".into(),
    };
    assert_eq!(
        d.to_string(),
        "namespace \"evil\" is not in the allowedNamespaces of ClusterRepository \"shared\""
    );
}

#[test]
fn every_fail_closed_variant_says_so() {
    let denials = [
        TenancyDenial::SelectorLabelsUnresolved {
            consumer_namespace: "ns".into(),
            repo_name: "repo".into(),
        },
        TenancyDenial::NoClient {
            consumer_namespace: "ns".into(),
            repo_name: "repo".into(),
        },
        TenancyDenial::NoConsumerNamespace,
    ];
    for d in denials {
        let msg = d.to_string();
        assert!(msg.contains("denying"), "{msg}");
    }
}

#[test]
fn selector_match_expressions_in_allows_and_denies() {
    let sel = LabelSelector {
        match_expressions: Some(vec![LabelSelectorRequirement {
            key: "kopiur.home-operations.com/tier".into(),
            operator: "In".into(),
            values: Some(vec!["gold".into(), "platinum".into()]),
        }]),
        ..Default::default()
    };
    let allowed = AllowedNamespaces::Selector(sel);
    assert!(
        evaluate_tenancy(
            "ns",
            "repo",
            &allowed,
            Some(&labels(&[("kopiur.home-operations.com/tier", "gold")]))
        )
        .is_allow()
    );
    assert!(
        !evaluate_tenancy(
            "ns",
            "repo",
            &allowed,
            Some(&labels(&[("kopiur.home-operations.com/tier", "bronze")]))
        )
        .is_allow()
    );
}

#[test]
fn selector_match_expressions_exists_evaluated_not_fail_open() {
    // The api crate would treat matchExpressions as "no constraint" (fail open).
    // We evaluate it: Exists on a missing key must DENY (fail closed).
    let sel = LabelSelector {
        match_expressions: Some(vec![LabelSelectorRequirement {
            key: "kopiur.home-operations.com/team".into(),
            operator: "Exists".into(),
            values: None,
        }]),
        ..Default::default()
    };
    let allowed = AllowedNamespaces::Selector(sel);
    assert!(
        evaluate_tenancy(
            "ns",
            "repo",
            &allowed,
            Some(&labels(&[("kopiur.home-operations.com/team", "x")]))
        )
        .is_allow()
    );
    assert!(!evaluate_tenancy("ns", "repo", &allowed, Some(&labels(&[("other", "y")]))).is_allow());
}

#[test]
fn selector_unknown_operator_fails_closed() {
    let sel = LabelSelector {
        match_expressions: Some(vec![LabelSelectorRequirement {
            key: "k".into(),
            operator: "Bogus".into(),
            values: None,
        }]),
        ..Default::default()
    };
    let allowed = AllowedNamespaces::Selector(sel);
    assert!(!evaluate_tenancy("ns", "repo", &allowed, Some(&labels(&[("k", "v")]))).is_allow());
}

#[tokio::test]
async fn resolve_without_client_fails_closed() {
    let d = resolve_tenancy_inputs(None, "ns", "repo").await;
    assert!(!d.is_allow());
}

/// A `Client` answering every request with `code`/`reason` as a Kubernetes
/// `Status` body.
fn status_client(code: u16, reason: &'static str) -> Client {
    let svc = tower::service_fn(move |_req: http::Request<kube::client::Body>| async move {
        let body = serde_json::json!({
            "apiVersion": "v1", "kind": "Status", "status": "Failure",
            "message": reason, "reason": reason, "code": code,
        });
        Ok::<_, std::convert::Infallible>(
            http::Response::builder()
                .status(code)
                .header("content-type", "application/json")
                .body(kube::client::Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
    });
    Client::new(svc, "test-ns")
}

/// Issue #677: a ClusterRepository that does not exist yet is NOT a denial —
/// there is no gate to evaluate until it exists, and the controller enforces
/// it then.
#[tokio::test]
async fn a_missing_cluster_repository_is_repo_missing_not_a_denial() {
    let client = status_client(404, "NotFound");
    match resolve_tenancy_inputs(Some(&client), "billing", "onsite").await {
        TenancyDecision::RepoMissing { repo_name } => assert_eq!(repo_name, "onsite"),
        other => panic!("expected RepoMissing, got {other:?}"),
    }
}

/// Every OTHER read failure keeps failing closed.
#[tokio::test]
async fn an_unreadable_cluster_repository_still_denies() {
    for (code, reason) in [(403, "Forbidden"), (500, "InternalError")] {
        let client = status_client(code, reason);
        match resolve_tenancy_inputs(Some(&client), "billing", "onsite").await {
            TenancyDecision::Deny(TenancyDenial::RepoUnresolvable { .. }) => {}
            other => panic!("{code}: expected a RepoUnresolvable deny, got {other:?}"),
        }
    }
}
