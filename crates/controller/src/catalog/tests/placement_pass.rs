use super::*;

// --- plan_placements: the placement pass, with a stubbed ns_allowed resolver ---

#[test]
fn placement_pass_over_a_mixed_listing_yields_correct_ignore_set_count_and_decisions() {
    let listing = vec![
        entry("own1", ("u", "billing.east", "/p"), t(5)), // OwnCluster, allowed
        entry("foreign1", ("u", "billing.west", "/p"), t(5)), // ForeignCluster
        entry("bareown1", ("u", "checkout", "/p"), t(5)), // Bare, allowed
        entry("bareunknown1", ("u", "ghost", "/p"), t(5)), // Bare, disallowed
    ];
    let mut ns_allowed = BTreeMap::new();
    ns_allowed.insert("billing".to_string(), true);
    ns_allowed.insert("checkout".to_string(), true);
    ns_allowed.insert("ghost".to_string(), false);
    let allowed = AllowedNamespaces::List(vec!["billing".into(), "checkout".into()]);
    let placement = Placement::Cluster {
        allowed: &allowed,
        fallback: None,
    };
    let pass = plan_placements(
        &direct(),
        &listing,
        &[],
        Some("east"),
        ForeignSnapshots::Ignore,
        &placement,
        &ns_allowed,
    );

    assert_eq!(
        pass.decisions.get(&policy_host("billing.east")),
        Some(&PlacementDecision::Place("billing".to_string()))
    );
    assert_eq!(
        pass.decisions.get(&policy_host("billing.west")),
        Some(&PlacementDecision::ForeignIgnored)
    );
    assert_eq!(
        pass.decisions.get(&policy_host("checkout")),
        Some(&PlacementDecision::Place("checkout".to_string()))
    );
    // cluster mode on, ns disallowed, Ignore → treated the same as ForeignCluster.
    assert_eq!(
        pass.decisions.get(&policy_host("ghost")),
        Some(&PlacementDecision::ForeignIgnored)
    );

    assert_eq!(
        pass.foreign_ignored_ids,
        ["foreign1".to_string(), "bareunknown1".to_string()].into()
    );
    assert_eq!(pass.foreign_count, 2);
    assert_eq!(pass.foreign_suffix_counts.get("west"), Some(&1));
    // The bare-unknown host has no suffix, so it's keyed by the full hostname.
    assert_eq!(pass.foreign_suffix_counts.get("ghost"), Some(&1));
}

#[test]
fn placement_pass_over_the_namespace_kind_never_does_cluster_ios_or_looks_at_ns_allowed() {
    let listing = vec![
        entry("a", ("u", "checkout", "/p"), t(5)),
        entry("b", ("u", "billing.west", "/p"), t(5)),
    ];
    let placement = Placement::Namespace("prod");
    // Empty ns_allowed map: the Namespace placement kind must never consult it.
    let pass = plan_placements(
        &direct(),
        &listing,
        &[],
        Some("east"),
        ForeignSnapshots::Ignore,
        &placement,
        &BTreeMap::new(),
    );
    assert_eq!(
        pass.decisions.get(&policy_host("checkout")),
        Some(&PlacementDecision::Place("prod".to_string()))
    );
    assert_eq!(
        pass.decisions.get(&policy_host("billing.west")),
        Some(&PlacementDecision::ForeignIgnored)
    );
}

#[test]
fn namespaced_placement_pass_with_cluster_identity_places_own_and_bare_ignores_foreign() {
    // M5: a namespaced Repository with identityDefaults.cluster set gets the
    // SAME cluster-aware placement pass a ClusterRepository does — own-cluster
    // and bare hostnames still land in the repo's own namespace; a
    // foreign-cluster hostname is ignored (never materialized) but still
    // counted (status.catalog.foreignSnapshotCount).
    let listing = vec![
        entry("own1", ("u", "prod.east", "/p"), t(5)), // OwnCluster
        entry("bare1", ("u", "legacy", "/p"), t(5)),   // Bare (pre-cluster-identity hostname)
        entry("foreign1", ("u", "prod.west", "/p"), t(5)), // ForeignCluster
    ];
    let placement = Placement::Namespace("prod");
    let pass = plan_placements(
        &direct(),
        &listing,
        &[],
        Some("east"),
        ForeignSnapshots::Ignore,
        &placement,
        &BTreeMap::new(),
    );
    assert_eq!(
        pass.decisions.get(&policy_host("prod.east")),
        Some(&PlacementDecision::Place("prod".to_string())),
        "OwnCluster host must place into the repo's own namespace"
    );
    assert_eq!(
        pass.decisions.get(&policy_host("legacy")),
        Some(&PlacementDecision::Place("prod".to_string())),
        "Bare host must place into the repo's own namespace"
    );
    assert_eq!(
        pass.decisions.get(&policy_host("prod.west")),
        Some(&PlacementDecision::ForeignIgnored),
        "ForeignCluster host must be ignored, never materialized"
    );
    assert_eq!(pass.foreign_ignored_ids, ["foreign1".to_string()].into());
    assert_eq!(pass.foreign_count, 1, "the foreign entry is still counted");
    assert_eq!(pass.foreign_suffix_counts.get("west"), Some(&1));
}
