use super::*;

// --- expand_sources ---------------------------------------------------------

#[test]
fn a_policy_with_no_selector_expands_to_none_not_to_an_empty_list() {
    // `None` means "mint one child, unpinned" (today's behavior); an empty Vec
    // would mean "a selector matched nothing", which is a different and much
    // louder situation.
    let p = policy_with(vec![pvc_source("data")]);
    assert_eq!(expand_sources(&p, "base", &BTreeMap::new()).unwrap(), None);
}

#[test]
fn a_selector_expands_to_one_pinned_member_per_matched_pvc() {
    let p = policy_with(vec![selector_source(None, vec![])]);
    let matched = BTreeMap::from([(0, vec![target("billing", "a"), target("billing", "b")])]);
    let members = expand_sources(&p, "nightly-1", &matched)
        .unwrap()
        .expect("selector present");
    assert_eq!(members.len(), 2);
    assert_eq!(members[0].source.source_index, 0);
    match &members[0].source.target {
        SnapshotSourceTarget::Pvc(t) => assert_eq!(t.name, "a"),
    }
    assert_ne!(members[0].name, members[1].name);
}

#[test]
fn a_selector_that_matches_nothing_expands_to_an_empty_list() {
    let p = policy_with(vec![selector_source(None, vec![])]);
    let matched = BTreeMap::from([(0, vec![])]);
    let members = expand_sources(&p, "nightly-1", &matched).unwrap().unwrap();
    assert!(members.is_empty());
}

#[test]
fn same_named_pvcs_in_two_namespaces_are_refused_under_pvcname() {
    // Defense in depth: a cross-namespace selector is now refused outright
    // (`validate_source`), because a mover Pod cannot mount a PVC from another
    // namespace anyway. This guard stays because the failure it prevents is
    // silent data loss — both PVCs resolve to `/pvc/data`, so two volumes'
    // histories would merge into one kopia source and prune each other — and
    // `detect_identity_collision` cannot see it (it compares ACROSS policies
    // and skips self).
    let p = policy_with(vec![selector_source(None, vec!["billing", "web"])]);
    let matched = BTreeMap::from([(0, vec![target("billing", "data"), target("web", "data")])]);
    let err = expand_sources(&p, "nightly-1", &matched).expect_err("must refuse");
    let msg = err.to_string();
    assert!(msg.contains("/pvc/data"), "must name the path: {msg}");
    assert!(
        msg.contains("PvcNamespacedName"),
        "must name the fix: {msg}"
    );
}

#[test]
fn pvcnamespacedname_resolves_the_collision() {
    let p = policy_with(vec![selector_source(
        Some(SourcePathStrategy::PvcNamespacedName),
        vec!["billing", "web"],
    )]);
    let matched = BTreeMap::from([(0, vec![target("billing", "data"), target("web", "data")])]);
    let members = expand_sources(&p, "nightly-1", &matched)
        .expect("no collision")
        .unwrap();
    assert_eq!(members.len(), 2);
}

#[test]
fn the_same_pvc_matched_twice_is_not_a_collision() {
    // Idempotence: re-listing the same PVC must not read as two volumes
    // fighting over one path.
    let p = policy_with(vec![selector_source(None, vec![])]);
    let matched = BTreeMap::from([(
        0,
        vec![target("billing", "data"), target("billing", "data")],
    )]);
    assert!(expand_sources(&p, "n", &matched).is_ok());
}

/// The selector matcher's own table, moved here with
/// [`labels_match_selector`] from `kopiur_controller::snapshot_schedule` so the
/// three consumers that now share it also share its coverage.
#[test]
fn labels_match_selector_covers_labels_and_every_expression_operator() {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, LabelSelectorRequirement};
    use std::collections::BTreeMap;

    let labels = BTreeMap::from([
        ("tier".to_string(), "critical".to_string()),
        ("app".to_string(), "pg".to_string()),
    ]);
    // matchLabels: exact value present → match.
    let ml = LabelSelector {
        match_labels: Some(BTreeMap::from([(
            "tier".to_string(),
            "critical".to_string(),
        )])),
        ..Default::default()
    };
    assert!(labels_match_selector(&labels, &ml));
    // Wrong value → no match.
    let ml_wrong = LabelSelector {
        match_labels: Some(BTreeMap::from([("tier".to_string(), "low".to_string())])),
        ..Default::default()
    };
    assert!(!labels_match_selector(&labels, &ml_wrong));
    // Empty selector matches everything.
    assert!(labels_match_selector(&labels, &LabelSelector::default()));
    // matchExpressions: In / Exists / DoesNotExist.
    let me = LabelSelector {
        match_expressions: Some(vec![
            LabelSelectorRequirement {
                key: "tier".into(),
                operator: "In".into(),
                values: Some(vec!["critical".into(), "high".into()]),
            },
            LabelSelectorRequirement {
                key: "app".into(),
                operator: "Exists".into(),
                values: None,
            },
            LabelSelectorRequirement {
                key: "deprecated".into(),
                operator: "DoesNotExist".into(),
                values: None,
            },
        ]),
        ..Default::default()
    };
    assert!(labels_match_selector(&labels, &me));
    // NotIn that excludes the present value → no match.
    let not_in = LabelSelector {
        match_expressions: Some(vec![LabelSelectorRequirement {
            key: "tier".into(),
            operator: "NotIn".into(),
            values: Some(vec!["critical".into()]),
        }]),
        ..Default::default()
    };
    assert!(!labels_match_selector(&labels, &not_in));
}

/// A `matchExpressions`-only selector is the case a `matchLabels`-only
/// approximation gets exactly backwards: it constrains, but an implementation
/// that ignored it would report a match for every object in the namespace.
#[test]
fn a_match_expressions_only_selector_still_excludes() {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, LabelSelectorRequirement};
    use std::collections::BTreeMap;

    let selector = LabelSelector {
        match_expressions: Some(vec![LabelSelectorRequirement {
            key: "tier".into(),
            operator: "In".into(),
            values: Some(vec!["gold".into()]),
        }]),
        ..Default::default()
    };
    let gold = BTreeMap::from([("tier".to_string(), "gold".to_string())]);
    let silver = BTreeMap::from([("tier".to_string(), "silver".to_string())]);
    let unlabelled = BTreeMap::new();

    assert!(labels_match_selector(&gold, &selector));
    assert!(!labels_match_selector(&silver, &selector));
    assert!(
        !labels_match_selector(&unlabelled, &selector),
        "an object with no labels at all must not match an In constraint"
    );
}

// --- pvc_selector_namespaces / finalize_pvc_matches (X-2) --------------------

fn selector(names: Option<Vec<&str>>) -> PvcSelector {
    PvcSelector {
        namespace_selector: names.map(|n| NamespaceSelector {
            match_names: n.into_iter().map(String::from).collect(),
        }),
        label_selector: None,
    }
}

#[test]
fn pvc_selector_namespaces_rule() {
    let own = || Ok(vec!["billing".to_string()]);
    assert_eq!(pvc_selector_namespaces("billing", &selector(None)), own());
    assert_eq!(
        pvc_selector_namespaces("billing", &selector(Some(vec![]))),
        own()
    );
    assert_eq!(
        pvc_selector_namespaces("billing", &selector(Some(vec!["billing"]))),
        own()
    );
    for names in [vec!["other"], vec!["billing", "other"]] {
        let err = pvc_selector_namespaces("billing", &selector(Some(names.clone())))
            .expect_err("a foreign namespace must be refused");
        let msg = err.to_string();
        assert!(msg.contains("\"other\""), "names the foreign ns: {msg}");
        assert!(
            !msg.contains("\"billing\""),
            "only foreign names listed: {msg}"
        );
        assert!(msg.contains("own namespace (`billing`)"), "{msg}");
        assert!(
            msg.contains("Fix: use one SnapshotPolicy per namespace"),
            "{msg}"
        );
    }
}

#[test]
fn finalize_pvc_matches_sorts_by_namespace_then_name_and_dedups() {
    let got = finalize_pvc_matches(vec![
        target("b", "x"),
        target("a", "z"),
        target("a", "y"),
        target("a", "z"),
    ]);
    assert_eq!(
        got,
        vec![target("a", "y"), target("a", "z"), target("b", "x")]
    );
}
