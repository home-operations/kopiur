use super::*;

fn pod(name: &str, claims: &[&str]) -> Pod {
    let volumes: Vec<serde_json::Value> = claims
            .iter()
            .enumerate()
            .map(|(i, c)| {
                serde_json::json!({ "name": format!("v{i}"), "persistentVolumeClaim": { "claimName": c } })
            })
            .collect();
    serde_json::from_value(serde_json::json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": { "name": name },
        "spec": { "containers": [{ "name": "c", "image": "busybox" }], "volumes": volumes },
    }))
    .expect("pod JSON")
}

/// The `populator_fanout` retry poisoning, as a pure rule: the leftover
/// reader of a failed try mounts the claim the retry re-seeds, so it MUST be
/// among the Pods the teardown deletes — not only the seed Pod the caller
/// happens to know by name. Before the fix, `drop_csi_pvc` deleted exactly
/// `<claim>-seed` and waited forever on the reader's pvc-protection hold.
#[test]
fn a_leftover_reader_of_an_earlier_try_is_a_consumer_the_teardown_must_delete() {
    let pods = vec![
        pod("e2e-popfan-alpha-seed", &["e2e-popfan-alpha"]),
        pod("e2e-popfan-alpha-reader", &["e2e-popfan-alpha"]),
        pod("e2e-popfan-bravo-seed", &["e2e-popfan-bravo"]),
        pod("unrelated", &[]),
    ];
    assert_eq!(
        pods_mounting_claim(&pods, "e2e-popfan-alpha"),
        BTreeSet::from([
            "e2e-popfan-alpha-reader".to_string(),
            "e2e-popfan-alpha-seed".to_string(),
        ])
    );
}

#[test]
fn a_pod_mounting_several_claims_is_a_consumer_of_each() {
    let pods = vec![pod("multi", &["a", "b"])];
    assert_eq!(
        pods_mounting_claim(&pods, "b"),
        BTreeSet::from(["multi".to_string()])
    );
    assert!(pods_mounting_claim(&pods, "c").is_empty());
}

#[test]
fn a_pod_without_a_spec_or_volumes_mounts_nothing() {
    let mut bare = pod("bare", &[]);
    bare.spec = None;
    assert!(pods_mounting_claim(&[bare, pod("novol", &[])], "a").is_empty());
}
