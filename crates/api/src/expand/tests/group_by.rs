use super::*;

// --- groupBy: VolumeGroupSnapshot -------------------------------------------

fn grouped_policy(sources: Vec<Source>) -> SnapshotPolicy {
    let mut p = policy_with(sources);
    p.spec.group_by = Some(crate::snapshot_policy::GroupBy::VolumeGroupSnapshot);
    p
}

#[test]
fn a_multi_member_group_pins_one_shared_volumegroupsnapshot_per_namespace() {
    // A VolumeGroupSnapshot is namespaced and its source.selector is
    // namespace-local, so a selector spanning namespaces yields ONE GROUP PER
    // NAMESPACE — the consistency guarantee is per-namespace, and pretending
    // otherwise would promise crash-consistency the CSI layer cannot give.
    let p = grouped_policy(vec![selector_source(
        Some(SourcePathStrategy::PvcNamespacedName),
        vec!["billing", "web"],
    )]);
    let matched = BTreeMap::from([(
        0,
        vec![
            target("billing", "a"),
            target("billing", "b"),
            target("web", "c"),
            target("web", "d"),
        ],
    )]);
    let members = expand_sources(&p, "nightly-1", &matched).unwrap().unwrap();
    assert_eq!(members.len(), 4);

    let group_of = |ns: &str| -> String {
        members
            .iter()
            .find(|m| match &m.source.target {
                SnapshotSourceTarget::Pvc(t) => t.namespace == ns,
            })
            .and_then(|m| m.source.group.as_ref())
            .map(|g| g.volume_group_snapshot_name.clone())
            .expect("group present")
    };
    let billing = group_of("billing");
    let web = group_of("web");
    assert_ne!(billing, web, "one group per namespace, not one overall");

    // Every member of a namespace must pin the IDENTICAL name — that is what
    // makes their racing server-side-applies converge on one object.
    for m in &members {
        let SnapshotSourceTarget::Pvc(t) = &m.source.target;
        let g = m.source.group.as_ref().expect("group present");
        assert_eq!(g.namespace, t.namespace);
        let want = if t.namespace == "billing" {
            &billing
        } else {
            &web
        };
        assert_eq!(&g.volume_group_snapshot_name, want);
    }
}

#[test]
fn a_single_member_group_degrades_to_the_plain_per_pvc_path() {
    // A one-PVC "group" buys nothing and costs a VolumeGroupSnapshotClass — plus
    // a Beta API group most clusters do not serve. Requiring it there would make
    // `groupBy: VolumeGroupSnapshot` fail on setups where it is meaningless.
    let p = grouped_policy(vec![selector_source(None, vec![])]);
    let matched = BTreeMap::from([(0, vec![target("billing", "only")])]);
    let members = expand_sources(&p, "nightly-1", &matched).unwrap().unwrap();
    assert_eq!(members.len(), 1);
    assert!(members[0].source.group.is_none());
}

#[test]
fn group_by_none_never_pins_a_group() {
    let mut p = policy_with(vec![selector_source(None, vec![])]);
    p.spec.group_by = Some(crate::snapshot_policy::GroupBy::None);
    let matched = BTreeMap::from([(0, vec![target("billing", "a"), target("billing", "b")])]);
    let members = expand_sources(&p, "n", &matched).unwrap().unwrap();
    assert!(members.iter().all(|m| m.source.group.is_none()));
}

#[test]
fn group_names_are_deterministic_and_bounded() {
    assert_eq!(
        group_name("base", "ns", 0, None),
        group_name("base", "ns", 0, None)
    );
    assert_ne!(
        group_name("base", "ns", 0, None),
        group_name("base", "other", 0, None)
    );
    // Two selector sources in ONE namespace are two separate captures, built
    // from two different label selectors — they must not share an object.
    assert_ne!(
        group_name("base", "ns", 0, None),
        group_name("base", "ns", 1, None)
    );
    let n = group_name(&"a".repeat(200), "ns", 0, None);
    assert!(n.len() <= 63, "len {} for {n}", n.len());
    assert!(n.ends_with("-grp"), "{n}");
}

#[test]
fn two_sources_matching_one_pvc_are_refused() {
    // Both land on the same kopia path AND the same child name, so the second
    // would force-server-side-apply over the first and one backup would vanish
    // with no error — the same silent-overwrite class as a clipped slot stamp.
    let p = policy_with(vec![
        selector_source(None, vec![]),
        selector_source(None, vec![]),
    ]);
    let matched = BTreeMap::from([
        (0, vec![target("billing", "shared")]),
        (1, vec![target("billing", "shared")]),
    ]);
    let err = expand_sources(&p, "n", &matched).expect_err("overlapping selectors must be refused");
    let msg = err.to_string();
    assert!(msg.contains("billing/shared"), "must name the PVC: {msg}");
    assert!(
        msg.contains("narrow the selectors"),
        "must name the fix: {msg}"
    );
}

#[test]
fn a_cross_namespace_namespace_selector_is_refused_at_admission() {
    // Structural, not a kopiur limitation: a mover Pod can only mount PVCs in
    // its OWN namespace, and the Job runs in the Snapshot's (= the policy's).
    // Accepting it would either fail at reconcile with "source PVC not found"
    // or — with a same-named PVC present locally — silently snapshot the WRONG
    // volume under the matched one's identity.
    let src = selector_source(None, vec!["other"]);
    let err = crate::validate::validate_source(&src).expect_err("must be refused");
    let msg = err.to_string();
    assert!(msg.contains("own namespace"), "must say why: {msg}");
    assert!(
        msg.contains("one SnapshotPolicy per namespace"),
        "must name the fix: {msg}"
    );
    // The policy's own namespace is fine (it is the only reachable one).
    assert!(crate::validate::validate_source(&selector_source(None, vec![])).is_ok());
}

#[test]
fn an_unusable_match_expression_is_refused_not_dropped() {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, LabelSelectorRequirement};
    let with_expr = |op: &str, values: Option<Vec<String>>| {
        let mut s = selector_source(None, vec![]);
        s.pvc_selector = Some(PvcSelector {
            namespace_selector: None,
            label_selector: Some(LabelSelector {
                match_labels: None,
                match_expressions: Some(vec![LabelSelectorRequirement {
                    key: "tier".into(),
                    operator: op.into(),
                    values,
                }]),
            }),
        });
        s
    };
    // A typo would otherwise be silently dropped — WIDENING the selector, so
    // PVCs the user meant to exclude get backed up.
    let err = crate::validate::validate_source(&with_expr("in", Some(vec!["db".into()])))
        .expect_err("a bad operator must be refused");
    assert!(
        err.to_string().contains("not a label-selector operator"),
        "{err}"
    );

    // `In` with no values renders as `tier in ()`, which the API server rejects
    // with a 400 that would abort the whole schedule fire.
    let err = crate::validate::validate_source(&with_expr("In", Some(vec![])))
        .expect_err("an empty value list must be refused");
    assert!(err.to_string().contains("at least one value"), "{err}");

    assert!(crate::validate::validate_source(&with_expr("Exists", None)).is_ok());
    assert!(crate::validate::validate_source(&with_expr("NotIn", Some(vec!["db".into()]))).is_ok());
}
