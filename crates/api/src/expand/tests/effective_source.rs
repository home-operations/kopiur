use super::*;

// --- effective_source -------------------------------------------------------

#[test]
fn an_unpinned_snapshot_resolves_the_first_source_exactly_as_before() {
    // The single-source path must be byte-for-byte unchanged: any drift here
    // re-identifies every existing policy's kopia source.
    let p = policy_with(vec![pvc_source("data")]);
    let eff = effective_source(&p, None).expect("resolves");
    assert_eq!(eff.index, 0);
    assert_eq!(eff.pvc.as_ref().map(|t| t.name.as_str()), Some("data"));
    assert_eq!(
        eff.kopia_source_path(SourcePathStrategy::PvcName)
            .as_deref(),
        Some("/pvc/data")
    );
}

#[test]
fn a_pinned_child_uses_its_own_pvc_and_the_indexed_sources_knobs() {
    let mut sel = selector_source(Some(SourcePathStrategy::PvcNamespacedName), vec![]);
    sel.read_only = Some(false);
    let p = policy_with(vec![pvc_source("ignored"), sel]);
    let pin = SnapshotSourceRef {
        source_index: 1,
        target: SnapshotSourceTarget::Pvc(target("web", "assets")),
        group: None,
    };
    let eff = effective_source(&p, Some(&pin)).expect("resolves");
    assert_eq!(eff.index, 1);
    assert_eq!(eff.pvc.as_ref().unwrap().namespace, "web");
    assert!(!eff.read_only, "knobs come from sources[sourceIndex]");
    assert_eq!(
        eff.kopia_source_path(SourcePathStrategy::PvcNamespacedName)
            .as_deref(),
        Some("/pvc/web/assets")
    );
}

#[test]
fn an_out_of_range_source_index_fails_loudly_instead_of_falling_back() {
    // Silently backing up a DIFFERENT volume than the CR names is the worst
    // possible failure mode for a backup operator, so this must never degrade
    // to `sources[0]`.
    let p = policy_with(vec![pvc_source("data")]);
    let pin = SnapshotSourceRef {
        source_index: 7,
        target: SnapshotSourceTarget::Pvc(target("billing", "gone")),
        group: None,
    };
    let err = effective_source(&p, Some(&pin)).expect_err("must not fall back");
    let msg = err.to_string();
    assert!(msg.contains("sourceIndex"), "got: {msg}");
    assert!(msg.contains("edited"), "message must say why: {msg}");
}

#[test]
fn source_path_override_wins_over_every_strategy() {
    let mut s = selector_source(Some(SourcePathStrategy::PvcNamespacedName), vec![]);
    s.source_path_override = Some("/mnt/custom".into());
    let p = policy_with(vec![s]);
    let pin = SnapshotSourceRef {
        source_index: 0,
        target: SnapshotSourceTarget::Pvc(target("billing", "d")),
        group: None,
    };
    let eff = effective_source(&p, Some(&pin)).unwrap();
    assert_eq!(
        eff.kopia_source_path(SourcePathStrategy::PvcNamespacedName)
            .as_deref(),
        Some("/mnt/custom")
    );
}

// --- strategy_for -----------------------------------------------------------

#[test]
fn strategy_is_ignored_for_a_plain_pvc_source() {
    // Honoring it there would change `/pvc/<name>` for existing single-PVC
    // policies, re-identifying their kopia source and orphaning every manifest.
    let mut s = pvc_source("data");
    s.source_path_strategy = Some(SourcePathStrategy::PvcNamespacedName);
    assert_eq!(strategy_for(&s), SourcePathStrategy::PvcName);
}

#[test]
fn strategy_is_honored_for_a_selector_source() {
    let s = selector_source(Some(SourcePathStrategy::PvcNamespacedName), vec![]);
    assert_eq!(strategy_for(&s), SourcePathStrategy::PvcNamespacedName);
    let s = selector_source(None, vec![]);
    assert_eq!(strategy_for(&s), SourcePathStrategy::PvcName);
}
