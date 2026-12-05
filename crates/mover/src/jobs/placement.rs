//! Mover pod placement: the hard hostname pin that co-locates a mover with the
//! node an RWO PVC is attached to.

use k8s_openapi::api::core::v1::{
    Affinity, NodeAffinity, NodeSelector, NodeSelectorRequirement, NodeSelectorTerm,
};

/// The well-known node label carrying a node's hostname — the topology key a
/// mover is pinned to so it co-locates with the node an RWO PVC is attached to.
pub const HOSTNAME_LABEL: &str = "kubernetes.io/hostname";

/// The node field a [`NodePin::Name`] pin matches (`matchFields`; the only field
/// the scheduler supports there).
pub const NODE_NAME_FIELD: &str = "metadata.name";

/// The node a mover is pinned to, and so what the pin must match: a node's
/// name need not equal its `kubernetes.io/hostname` label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodePin {
    /// A `kubernetes.io/hostname` label value, matched through `matchExpressions`.
    Hostname(String),
    /// A Node's `metadata.name`, matched through `matchFields`.
    Name(String),
}

impl NodePin {
    /// AND this pin into one node selector term.
    fn add_to(&self, term: &mut NodeSelectorTerm) {
        let (list, key, node) = match self {
            NodePin::Hostname(n) => (&mut term.match_expressions, HOSTNAME_LABEL, n),
            NodePin::Name(n) => (&mut term.match_fields, NODE_NAME_FIELD, n),
        };
        list.get_or_insert_with(Vec::new)
            .push(NodeSelectorRequirement {
                key: key.to_string(),
                operator: "In".to_string(),
                values: Some(vec![node.clone()]),
            });
    }
}

/// Merge a **hard** `kubernetes.io/hostname == node` constraint into `existing`
/// affinity, pinning a mover pod to the node a `ReadWriteOnce` source/destination
/// PVC is attached to (RWO Multi-Attach fix). RWO allows multiple pods on one node,
/// so this co-locates the mover with the app pod already holding the volume.
///
/// **Kubernetes semantics are load-bearing here:** within
/// `requiredDuringSchedulingIgnoredDuringExecution`, multiple `nodeSelectorTerms` are
/// **OR'd** while `matchExpressions` within one term are **AND'd**. To *constrain*
/// (AND) the hostname requirement onto any user-supplied required nodeAffinity we
/// append the `hostname In [node]` expression to **every** existing term (creating a
/// single term when none exist). Appending a new *term* would OR it — letting the
/// scheduler satisfy the user's term *instead of* the hostname pin and defeating
/// co-location. `podAffinity`, the `preferred*` lists, and the flat `nodeSelector`
/// are preserved untouched. A hard (not preferred) pin is required: a soft pin lets
/// the scheduler pick another node, guaranteeing the Multi-Attach error.
pub fn pin_affinity_to_node(existing: Option<Affinity>, node: &str) -> Affinity {
    pin_affinity(existing, &NodePin::Hostname(node.to_string()))
}

/// [`pin_affinity_to_node`] for either kind of [`NodePin`]: the same AND-merge
/// into every required term, matching the hostname label or the node's name.
pub fn pin_affinity(existing: Option<Affinity>, pin: &NodePin) -> Affinity {
    let mut affinity = existing.unwrap_or_default();
    let node_affinity = affinity
        .node_affinity
        .get_or_insert_with(NodeAffinity::default);
    match node_affinity
        .required_during_scheduling_ignored_during_execution
        .as_mut()
    {
        // AND the pin into each existing term (OR'd terms stay OR'd, but every
        // alternative now also demands our node; a term's matchExpressions and
        // matchFields are AND'd too).
        Some(selector) if !selector.node_selector_terms.is_empty() => {
            for term in &mut selector.node_selector_terms {
                pin.add_to(term);
            }
        }
        // No required selector (or an empty term list): create one term carrying it.
        _ => {
            let mut term = NodeSelectorTerm::default();
            pin.add_to(&mut term);
            node_affinity.required_during_scheduling_ignored_during_execution =
                Some(NodeSelector {
                    node_selector_terms: vec![term],
                });
        }
    }
    affinity
}
