use super::*;

// --- mint_cells: the members × repositories cross product (#368) ------------

/// A multi-repo policy fixture in `billing`, spec constructed directly (the
/// same shape admission now accepts — the M7 feature gate is lifted).
fn multi_repo_policy() -> SnapshotPolicy {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "app", "namespace": "billing" },
        "spec": {
            "repositories": [
                { "kind": "Repository", "name": "nas" },
                { "kind": "ClusterRepository", "name": "offsite" },
            ],
            "sources": [ { "pvc": { "name": "data" } } ],
        }
    }))
    .expect("multi-repo policy fixture")
}

#[test]
fn mint_cells_single_repo_is_byte_identical_legacy() {
    let policy = policy_with(vec![Source {
        pvc: Some(PvcSource {
            name: "data".into(),
        }),
        ..Default::default()
    }]);
    // No selector: exactly the one bare, pin-free cell.
    assert_eq!(
        mint_cells(&policy, "nightly-20260805020000", None),
        vec![MintCell {
            name: "nightly-20260805020000".into(),
            source: None,
            repository: None,
        }]
    );
    // Selector members: names + sources pass through verbatim, no pins.
    let member = ExpandedMember {
        name: fanout_child_name("base", "billing", "billing", "pgdata"),
        source: SnapshotSourceRef {
            source_index: 0,
            target: SnapshotSourceTarget::Pvc(PvcTargetRef {
                namespace: "billing".into(),
                name: "pgdata".into(),
            }),
            group: None,
        },
    };
    let cells = mint_cells(&policy, "base", Some(vec![member.clone()]));
    assert_eq!(cells.len(), 1);
    assert_eq!(cells[0].name, member.name);
    assert_eq!(cells[0].source.as_ref(), Some(&member.source));
    assert_eq!(cells[0].repository, None);
    // A selector that matched nothing yields no cells (the caller warns).
    assert!(mint_cells(&policy, "base", Some(Vec::new())).is_empty());
}

#[test]
fn mint_cells_multi_repo_crosses_and_pins_normalized() {
    let policy = multi_repo_policy();
    // No selector: one cell per repository, `-repo-` names, normalized pins.
    let cells = mint_cells(&policy, "nightly-20260805020000", None);
    assert_eq!(cells.len(), 2);
    assert!(
        cells[0]
            .name
            .starts_with("nightly-20260805020000-repo-nas-"),
        "{}",
        cells[0].name
    );
    assert!(
        cells[1]
            .name
            .starts_with("nightly-20260805020000-repo-offsite-"),
        "{}",
        cells[1].name
    );
    // Normalization: the namespaced Repository pin carries its EFFECTIVE
    // namespace explicitly; the ClusterRepository pin carries none.
    let nas = cells[0].repository.as_ref().unwrap();
    assert_eq!(nas.namespace.as_deref(), Some("billing"));
    let offsite = cells[1].repository.as_ref().unwrap();
    assert_eq!(offsite.namespace, None);
    assert!(cells.iter().all(|c| c.source.is_none()));

    // Members × repos: 2 members × 2 repos = 4 distinct names, each pinned.
    let member = |pvc: &str| ExpandedMember {
        name: fanout_child_name("base", "billing", "billing", pvc),
        source: SnapshotSourceRef {
            source_index: 0,
            target: SnapshotSourceTarget::Pvc(PvcTargetRef {
                namespace: "billing".into(),
                name: pvc.into(),
            }),
            group: None,
        },
    };
    let cells = mint_cells(&policy, "base", Some(vec![member("a"), member("b")]));
    assert_eq!(cells.len(), 4);
    let mut names: Vec<&str> = cells.iter().map(|c| c.name.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), 4, "all four (member, repo) names are distinct");
    assert!(cells.iter().all(|c| c.repository.is_some()));
    assert!(
        cells
            .iter()
            .all(|c| c.name.contains("-pvc-") && c.name.contains("-repo-")),
        "combined form carries both markers"
    );
}

#[test]
fn mint_cells_multi_repo_rederives_group_names_per_repository() {
    let policy = multi_repo_policy();
    let member = ExpandedMember {
        name: fanout_child_name("base", "billing", "billing", "pgdata"),
        source: SnapshotSourceRef {
            source_index: 0,
            target: SnapshotSourceTarget::Pvc(PvcTargetRef {
                namespace: "billing".into(),
                name: "pgdata".into(),
            }),
            group: Some(SnapshotSourceGroup {
                namespace: "billing".into(),
                // The legacy repo-less group name, as expand_sources builds it.
                volume_group_snapshot_name: group_name("base", "billing", 0, None),
            }),
        },
    };
    let cells = mint_cells(&policy, "base", Some(vec![member]));
    assert_eq!(cells.len(), 2);
    let g0 = cells[0].source.as_ref().unwrap().group.as_ref().unwrap();
    let g1 = cells[1].source.as_ref().unwrap().group.as_ref().unwrap();
    // Each repo's members are an independent capture wave: N repos = N groups,
    // and neither reuses the repo-less legacy name.
    assert_ne!(g0.volume_group_snapshot_name, g1.volume_group_snapshot_name);
    let legacy = group_name("base", "billing", 0, None);
    assert_ne!(g0.volume_group_snapshot_name, legacy);
    assert_ne!(g1.volume_group_snapshot_name, legacy);
}
