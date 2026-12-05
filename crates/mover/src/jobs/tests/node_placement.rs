//! Where the mover pod lands: the RWO multi-attach hostname pin and the
//! node selector / tolerations / affinity passthrough.

use super::*;

// --- RWO multi-attach: pin_affinity_to_node hostname merge ---

/// Extract the required nodeAffinity terms for assertions.
fn required_terms(a: &Affinity) -> Vec<NodeSelectorTerm> {
    a.node_affinity
        .as_ref()
        .and_then(|na| {
            na.required_during_scheduling_ignored_during_execution
                .as_ref()
        })
        .map(|sel| sel.node_selector_terms.clone())
        .unwrap_or_default()
}

fn hostname_req(node: &str) -> NodeSelectorRequirement {
    NodeSelectorRequirement {
        key: HOSTNAME_LABEL.to_string(),
        operator: "In".to_string(),
        values: Some(vec![node.to_string()]),
    }
}

#[test]
fn pin_affinity_from_none_creates_single_hostname_term() {
    let a = pin_affinity_to_node(None, "node-a");
    let terms = required_terms(&a);
    assert_eq!(terms.len(), 1, "exactly one term");
    assert_eq!(
        terms[0].match_expressions.as_deref(),
        Some([hostname_req("node-a")].as_slice()),
    );
}

#[test]
fn pin_affinity_ands_into_every_existing_term() {
    // Two OR'd user terms (zoneA OR zoneB). The hostname pin must AND into BOTH,
    // not become a third OR'd term (which would let the scheduler ignore it).
    let zone_req = |z: &str| NodeSelectorRequirement {
        key: "topology.kubernetes.io/zone".to_string(),
        operator: "In".to_string(),
        values: Some(vec![z.to_string()]),
    };
    let existing = Affinity {
        node_affinity: Some(NodeAffinity {
            required_during_scheduling_ignored_during_execution: Some(NodeSelector {
                node_selector_terms: vec![
                    NodeSelectorTerm {
                        match_expressions: Some(vec![zone_req("a")]),
                        ..Default::default()
                    },
                    NodeSelectorTerm {
                        match_expressions: Some(vec![zone_req("b")]),
                        ..Default::default()
                    },
                ],
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    let a = pin_affinity_to_node(Some(existing), "node-a");
    let terms = required_terms(&a);
    assert_eq!(
        terms.len(),
        2,
        "still two OR'd terms — no new term appended"
    );
    for (term, zone) in terms.iter().zip(["a", "b"]) {
        let exprs = term.match_expressions.as_ref().unwrap();
        assert_eq!(exprs.len(), 2, "zone AND hostname");
        assert_eq!(exprs[0], zone_req(zone));
        assert_eq!(exprs[1], hostname_req("node-a"));
    }
}

#[test]
fn pin_affinity_preserves_pod_affinity() {
    use k8s_openapi::api::core::v1::{PodAffinity, PodAffinityTerm};
    let existing = Affinity {
        pod_affinity: Some(PodAffinity {
            required_during_scheduling_ignored_during_execution: Some(vec![PodAffinityTerm {
                topology_key: "kubernetes.io/hostname".to_string(),
                ..Default::default()
            }]),
            ..Default::default()
        }),
        ..Default::default()
    };
    let a = pin_affinity_to_node(Some(existing), "node-a");
    // podAffinity untouched.
    assert!(a.pod_affinity.is_some());
    // nodeAffinity now carries the hostname pin.
    assert_eq!(required_terms(&a).len(), 1);
}

#[test]
fn a_name_pin_matches_the_node_name_field_not_the_hostname_label() {
    // A Node's name need not equal its `kubernetes.io/hostname` label, so a pin
    // from a node name goes through `matchFields` on `metadata.name`.
    let a = pin_affinity(None, &NodePin::Name("node-a".into()));
    let terms = required_terms(&a);
    assert_eq!(terms.len(), 1);
    assert_eq!(terms[0].match_expressions, None);
    assert_eq!(
        terms[0].match_fields,
        Some(vec![NodeSelectorRequirement {
            key: NODE_NAME_FIELD.to_string(),
            operator: "In".to_string(),
            values: Some(vec!["node-a".to_string()]),
        }])
    );
}

#[test]
fn a_name_pin_is_anded_into_every_existing_term() {
    let existing = pin_affinity_to_node(None, "zone-host");
    let a = pin_affinity(Some(existing), &NodePin::Name("node-a".into()));
    let terms = required_terms(&a);
    assert_eq!(
        terms.len(),
        1,
        "AND-merged into the term, not OR'd as a new one"
    );
    assert_eq!(
        terms[0].match_expressions,
        Some(vec![hostname_req("zone-host")])
    );
    assert_eq!(
        terms[0].match_fields.as_ref().map(|f| f[0].values.clone()),
        Some(Some(vec!["node-a".to_string()]))
    );
}

#[test]
fn a_hostname_pin_is_the_same_as_pin_affinity_to_node() {
    assert_eq!(
        pin_affinity(None, &NodePin::Hostname("node-a".into())),
        pin_affinity_to_node(None, "node-a")
    );
}

#[test]
fn node_selector_tolerations_and_affinity_flow_to_the_pod() {
    // moverDefaults pod placement (nodeSelector/tolerations/affinity) reaches the
    // mover pod spec (ADR-0004 §1).
    use k8s_openapi::api::core::v1::{Affinity, NodeAffinity, Toleration};
    let ws = sample_work_spec();
    let mut i = inputs(&ws, JobLimits::default());
    i.node_selector = Some(BTreeMap::from([(
        "disktype".to_string(),
        "ssd".to_string(),
    )]));
    i.tolerations = Some(vec![Toleration {
        key: Some("dedicated".into()),
        operator: Some("Exists".into()),
        ..Default::default()
    }]);
    i.affinity = Some(Affinity {
        node_affinity: Some(NodeAffinity::default()),
        ..Default::default()
    });
    let pod = build_job(&i).unwrap().spec.unwrap().template.spec.unwrap();
    assert_eq!(pod.node_selector.unwrap()["disktype"], "ssd");
    assert_eq!(
        pod.tolerations.unwrap()[0].key.as_deref(),
        Some("dedicated")
    );
    assert!(pod.affinity.unwrap().node_affinity.is_some());

    // Unset → pod placement fields stay None (no churn for the common case).
    let bare = build_job(&inputs(&ws, JobLimits::default()))
        .unwrap()
        .spec
        .unwrap()
        .template
        .spec
        .unwrap();
    assert!(bare.node_selector.is_none());
    assert!(bare.tolerations.is_none());
    assert!(bare.affinity.is_none());
}
