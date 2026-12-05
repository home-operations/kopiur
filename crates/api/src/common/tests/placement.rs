use super::*;
use k8s_openapi::api::core::v1::{
    Affinity, NodeAffinity, NodeSelector, NodeSelectorRequirement, NodeSelectorTerm, Toleration,
};
use std::collections::BTreeMap;

// --- per-recipe mover placement: nodeSelector / tolerations / affinity ---

/// A `nodeSelector` distinct per `tag`.
pub(super) fn selector(tag: i64) -> BTreeMap<String, String> {
    BTreeMap::from([(format!("key-{tag}"), tag.to_string())])
}

/// Tolerations distinct per `tag`.
pub(super) fn tolerations(tag: i64) -> Vec<Toleration> {
    vec![Toleration {
        key: Some(format!("taint-{tag}")),
        operator: Some("Exists".to_string()),
        ..Default::default()
    }]
}

/// A required node affinity distinct per `tag`.
pub(super) fn affinity(tag: i64) -> Affinity {
    Affinity {
        node_affinity: Some(NodeAffinity {
            required_during_scheduling_ignored_during_execution: Some(NodeSelector {
                node_selector_terms: vec![NodeSelectorTerm {
                    match_expressions: Some(vec![NodeSelectorRequirement {
                        key: "kubernetes.io/hostname".to_string(),
                        operator: "In".to_string(),
                        values: Some(vec![format!("node-{tag}")]),
                    }]),
                    ..Default::default()
                }],
            }),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn placed_defaults(tag: i64) -> MoverDefaults {
    MoverDefaults {
        node_selector: Some(selector(tag)),
        tolerations: Some(tolerations(tag)),
        affinity: Some(affinity(tag)),
        ..Default::default()
    }
}

fn placed_spec(tag: i64) -> MoverSpec {
    MoverSpec {
        node_selector: Some(selector(tag)),
        tolerations: Some(tolerations(tag)),
        affinity: Some(affinity(tag)),
        ..Default::default()
    }
}

#[test]
fn recipe_placement_replaces_mover_defaults_as_whole_values() {
    let m = resolve_mover_spec(Some(&placed_defaults(1)), Some(&placed_spec(2)));
    // Whole value: the recipe's map/list/object stands alone. Nothing of the
    // repository's survives, so `key-1` and `taint-1` are gone rather than merged in.
    assert_eq!(m.node_selector, Some(selector(2)));
    assert_eq!(m.tolerations, Some(tolerations(2)));
    assert_eq!(m.affinity, Some(affinity(2)));
}

#[test]
fn unset_recipe_placement_falls_through_per_field() {
    // A recipe that names only a nodeSelector keeps the repository's tolerations and
    // affinity: each of the three is its own whole value.
    let spec = MoverSpec {
        node_selector: Some(selector(2)),
        ..Default::default()
    };
    let m = resolve_mover_spec(Some(&placed_defaults(1)), Some(&spec));
    assert_eq!(m.node_selector, Some(selector(2)));
    assert_eq!(m.tolerations, Some(tolerations(1)));
    assert_eq!(m.affinity, Some(affinity(1)));
}

#[test]
fn recipe_placement_applies_without_mover_defaults() {
    let m = resolve_mover_spec(None, Some(&placed_spec(3)));
    assert_eq!(m.node_selector, Some(selector(3)));
    assert_eq!(m.tolerations, Some(tolerations(3)));
    assert_eq!(m.affinity, Some(affinity(3)));
}

#[test]
fn no_mover_block_keeps_the_repository_placement() {
    let m = resolve_mover_spec(Some(&placed_defaults(1)), None);
    assert_eq!(m.node_selector, Some(selector(1)));
    assert_eq!(m.tolerations, Some(tolerations(1)));
    assert_eq!(m.affinity, Some(affinity(1)));
    // And with nothing anywhere, nothing is invented.
    let bare = resolve_mover_spec(None, None);
    assert_eq!(bare.node_selector, None);
    assert_eq!(bare.tolerations, None);
    assert_eq!(bare.affinity, None);
}

#[test]
fn an_empty_recipe_value_still_replaces() {
    // `nodeSelector: {}` / `tolerations: []` are explicit values, not "unset": a recipe
    // can use them to opt out of the repository's placement for its own movers.
    let spec = MoverSpec {
        node_selector: Some(BTreeMap::new()),
        tolerations: Some(Vec::new()),
        ..Default::default()
    };
    let m = resolve_mover_spec(Some(&placed_defaults(1)), Some(&spec));
    assert_eq!(m.node_selector, Some(BTreeMap::new()));
    assert_eq!(m.tolerations, Some(Vec::new()));
    assert_eq!(m.affinity, Some(affinity(1)));
}

#[test]
fn placement_on_the_effective_context_path_too() {
    // Backup, restore and maintenance resolve through the `_with_contexts` shape;
    // placement must not depend on which shape the reconciler picked.
    let m = resolve_mover_spec_with_contexts(
        Some(&placed_defaults(1)),
        Some(&placed_spec(2)),
        None,
        None,
    );
    assert_eq!(m.node_selector, Some(selector(2)));
    assert_eq!(m.tolerations, Some(tolerations(2)));
    assert_eq!(m.affinity, Some(affinity(2)));
}

#[test]
fn snapshot_layer_placement_wins_over_the_policy_then_over_defaults() {
    // SnapshotPolicy.mover ⊂ Snapshot.mover (merge_over), then ⊂ over moverDefaults.
    let policy = MoverSpec {
        node_selector: Some(selector(2)),
        tolerations: Some(tolerations(2)),
        ..Default::default()
    };
    let snapshot = MoverSpec {
        node_selector: Some(selector(3)),
        ..Default::default()
    };
    let merged = snapshot.merge_over(Some(&policy));
    let m = resolve_mover_spec(Some(&placed_defaults(1)), Some(&merged));
    assert_eq!(m.node_selector, Some(selector(3)));
    assert_eq!(m.tolerations, Some(tolerations(2)));
    assert_eq!(m.affinity, Some(affinity(1)));
}

#[test]
fn recipe_placement_parses_the_cluster_way() {
    let spec: MoverSpec = crate::testutil::from_yaml(
        r#"
nodeSelector:
  kubernetes.io/hostname: node-a
tolerations:
  - key: dedicated
    operator: Equal
    value: backup
    effect: NoSchedule
affinity:
  nodeAffinity:
    requiredDuringSchedulingIgnoredDuringExecution:
      nodeSelectorTerms:
        - matchExpressions:
            - key: kubernetes.io/hostname
              operator: In
              values: [node-a]
"#,
    );
    assert_eq!(
        spec.node_selector
            .as_ref()
            .map(|s| s["kubernetes.io/hostname"].as_str()),
        Some("node-a")
    );
    assert_eq!(
        spec.tolerations
            .as_ref()
            .and_then(|t| t[0].value.as_deref()),
        Some("backup")
    );
    assert!(spec.affinity.and_then(|a| a.node_affinity).is_some());
}
