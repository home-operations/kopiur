use super::*;

// --- issue #677: controller-side tenancy + the unresolved-ref report ----

#[test]
fn consumer_tenancy_refusal_permits_listed_namespaces_and_refuses_others() {
    use kopiur_api::AllowedNamespaces;
    let allowed = AllowedNamespaces::List(vec!["billing".into()]);
    assert_eq!(
        consumer_tenancy_refusal("billing", "onsite", &allowed, None),
        None
    );
    let msg = consumer_tenancy_refusal("evil", "onsite", &allowed, None)
        .expect("an unlisted namespace is refused");
    // what / why / fix: names the namespace, the repository, and the lever.
    assert!(msg.contains("evil"), "{msg}");
    assert!(msg.contains("onsite"), "{msg}");
    assert!(msg.contains("spec.allowedNamespaces"), "{msg}");
    assert!(
        consumer_tenancy_refusal("any", "onsite", &AllowedNamespaces::All(true), None).is_none()
    );
}

#[test]
fn consumer_tenancy_refusal_fails_closed_on_selectors() {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, LabelSelectorRequirement};
    use kopiur_api::AllowedNamespaces;
    let allowed = AllowedNamespaces::Selector(LabelSelector {
        match_expressions: Some(vec![LabelSelectorRequirement {
            key: "tier".into(),
            operator: "In".into(),
            values: Some(vec!["gold".into()]),
        }]),
        ..Default::default()
    });
    // Unresolved labels → refused.
    assert!(consumer_tenancy_refusal("ns", "r", &allowed, None).is_some());
    let gold = std::collections::BTreeMap::from([("tier".to_string(), "gold".to_string())]);
    let bronze = std::collections::BTreeMap::from([("tier".to_string(), "bronze".to_string())]);
    assert!(consumer_tenancy_refusal("ns", "r", &allowed, Some(&gold)).is_none());
    // matchExpressions are enforced, not treated as "no constraint".
    assert!(consumer_tenancy_refusal("ns", "r", &allowed, Some(&bronze)).is_some());
}

#[test]
fn a_missing_repository_is_reported_as_missing_dependency_on_ready() {
    let (reason, message) = unresolved_repository_report(
        &Error::MissingDependency("ClusterRepository onsite".into()),
        "source repository",
    )
    .expect("a missing referent is a status-worthy hold");
    assert_eq!(reason, crate::consts::MISSING_DEPENDENCY_REASON);
    assert!(message.contains("ClusterRepository onsite"), "{message}");
    assert!(message.contains("starts automatically"), "{message}");

    let (reason, _) = unresolved_repository_report(
        &Error::BlockedOnGrant("not allowed".into()),
        "source repository",
    )
    .expect("a refused grant is a status-worthy hold");
    assert_eq!(reason, crate::consts::BLOCKED_ON_GRANT_REASON);

    // A transient API failure is the error policy's to report, not a
    // reference problem.
    assert!(
        unresolved_repository_report(&Error::Invariant("x".into()), "source repository").is_none()
    );
}

// --- read_from_store: the one gating decision, exhaustively -------------

#[test]
fn read_from_store_truth_table() {
    // Only present AND synced may consult the cache; everything else goes
    // live (R1 — an unset or cold store must never answer at all, and even
    // a consulted store's MISS is still live-confirmed by the callers).
    assert!(read_from_store(true, true));
    assert!(!read_from_store(true, false), "present but cold: go live");
    assert!(!read_from_store(false, true), "unset store: go live");
    assert!(!read_from_store(false, false));
}
