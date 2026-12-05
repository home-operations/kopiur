//! #832: per-recipe mover placement reaches the rendered mover POD, through the
//! exact data path the reconcilers use — the recipe layers (`Snapshot.mover` over
//! `SnapshotPolicy.mover`, or a `Restore.mover`) → `resolve_mover_spec_with_contexts`
//! over `moverDefaults` → RWO co-location (`apply_colocation`) → `build_job`. A
//! field dropped at any link fails here.

use super::*;
use k8s_openapi::api::core::v1::{Affinity, PodSpec, Toleration};
use kopiur_api::common::{MoverDefaults, ResolvedMover, resolve_mover_spec_with_contexts};

fn pod(job: &k8s_openapi::api::batch::v1::Job) -> PodSpec {
    job.spec
        .as_ref()
        .and_then(|s| s.template.spec.clone())
        .expect("pod spec")
}

fn repo_defaults() -> MoverDefaults {
    serde_json::from_value(serde_json::json!({
        "nodeSelector": { "pool": "general" },
        "tolerations": [{ "key": "repo-wide", "operator": "Exists" }]
    }))
    .expect("valid moverDefaults")
}

/// The placement half of a reconciler's Job build: co-location over the
/// resolved base, then the pod fields exactly as the backup/restore sites set them.
fn render(resolved: &ResolvedMover, decision: io::ColocationDecision) -> PodSpec {
    let (affinity, tolerations) = io::apply_colocation(
        decision,
        resolved.affinity.clone(),
        resolved.tolerations.clone(),
    )
    .expect("co-location applies");
    let placed = ResolvedMover {
        affinity,
        tolerations,
        ..resolved.clone()
    };
    pod(&render_mover_job(BTreeMap::new(), &placed))
}

fn hostnames(affinity: &Option<Affinity>) -> Vec<String> {
    affinity
        .as_ref()
        .and_then(|a| a.node_affinity.as_ref())
        .and_then(|n| {
            n.required_during_scheduling_ignored_during_execution
                .as_ref()
        })
        .map(|r| {
            r.node_selector_terms
                .iter()
                .flat_map(|t| t.match_expressions.clone().unwrap_or_default())
                .flat_map(|e| e.values.unwrap_or_default())
                .collect()
        })
        .unwrap_or_default()
}

fn keys(tolerations: &Option<Vec<Toleration>>) -> Vec<String> {
    tolerations
        .iter()
        .flatten()
        .filter_map(|t| t.key.clone())
        .collect()
}

#[test]
fn issue_832_a_restore_recipe_places_its_mover_pod_on_an_unbound_claim() {
    // The reported case: a Restore into an unbound WaitForFirstConsumer claim.
    // Co-location has nothing to pin (Free, now also under Required), so the
    // recipe's placement alone decides the node the volume is provisioned on.
    let restore: kopiur_api::Restore = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": "rebuild", "namespace": "app" },
        "spec": {
            "source": { "snapshotRef": { "name": "nightly" } },
            "target": { "pvcRef": { "name": "data" } },
            "mover": {
                "nodeSelector": { "kubernetes.io/hostname": "node-a" },
                "tolerations": [{ "key": "local-disk", "operator": "Exists" }]
            }
        }
    }))
    .expect("a Restore decodes the cluster's way");
    let resolved = resolve_mover_spec_with_contexts(
        Some(&repo_defaults()),
        restore.spec.mover.as_ref(),
        None,
        None,
    );
    let pod = render(&resolved, io::ColocationDecision::Free);
    assert_eq!(
        pod.node_selector,
        Some(BTreeMap::from([(
            "kubernetes.io/hostname".to_string(),
            "node-a".to_string()
        )])),
        "the recipe's nodeSelector replaces the repository's `pool: general` whole"
    );
    assert_eq!(keys(&pod.tolerations), vec!["local-disk".to_string()]);
}

#[test]
fn a_backup_recipe_affinity_is_and_merged_with_the_rwo_pin() {
    let policy = policy_with_mover(serde_json::json!({
        "affinity": { "nodeAffinity": { "requiredDuringSchedulingIgnoredDuringExecution": {
            "nodeSelectorTerms": [{ "matchExpressions": [{
                "key": "kubernetes.io/hostname", "operator": "In", "values": ["node-a", "node-b"]
            }]}]
        }}}
    }));
    // The Snapshot narrows tolerations for this run only.
    let backup = backup_with_mover(serde_json::json!({ "tolerations": [] }));
    let merged = kopiur_api::snapshot::effective_backup_mover(&backup.spec, &policy.spec);
    let resolved =
        resolve_mover_spec_with_contexts(Some(&repo_defaults()), merged.as_ref(), None, None);
    let pod = render(
        &resolved,
        io::ColocationDecision::Pin {
            node: crate::jobs::NodePin::Hostname("node-b".into()),
            tolerations: vec![Toleration {
                key: Some("holder".into()),
                operator: Some("Exists".into()),
                ..Default::default()
            }],
        },
    );
    let pinned = hostnames(&pod.affinity);
    assert!(pinned.contains(&"node-b".to_string()), "{pinned:?}");
    assert!(
        pinned.contains(&"node-a".to_string()),
        "the recipe's own affinity survives the pin (AND-merged): {pinned:?}"
    );
    assert_eq!(
        keys(&pod.tolerations),
        vec!["holder".to_string()],
        "`tolerations: []` dropped the repository's; only the holder's are added"
    );
    assert_eq!(
        pod.node_selector,
        Some(BTreeMap::from([(
            "pool".to_string(),
            "general".to_string()
        )])),
        "an unset recipe nodeSelector falls through to moverDefaults"
    );
}
