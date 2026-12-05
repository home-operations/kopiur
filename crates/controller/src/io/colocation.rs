//! Source-PVC node co-location: resolve which node a `ReadWriteOnce` (RWO)
//! source/destination PVC is attached to and decide whether (and where) to pin the
//! mover pod, to avoid a Kubernetes **Multi-Attach error** (the RWO multi-attach fix).
//!
//! A RWO PVC can only be *attached* to one node at a time, but it *can* be mounted by
//! multiple pods **on that same node**. When an app pod already holds an RWO PVC on
//! node A and the mover lands on node B, the kubelet on B cannot attach the volume and
//! the mover pod is stuck `Multi-Attach error`. We resolve the attached node — via the
//! consuming pod, the bound PV's `nodeAffinity`, or a `VolumeAttachment` (the CSI ground
//! truth) — and pin the mover there so it co-locates with the workload. The mover also
//! inherits the holder pod's tolerations so a hostname pin can still schedule onto a
//! tainted node the app tolerates.
//!
//! `ReadWriteOncePod` (RWOP) is **not** RWO: a second pod cannot mount an in-use RWOP
//! volume even on the same node, so co-location cannot help — a held RWOP volume fails
//! with actionable guidance instead.
//!
//! The cluster IO (the three `list`/`get` calls) lives in [`resolve_source_colocation`];
//! every decision is a pure function ([`decide_colocation`], [`classify_access`],
//! [`pick_holder_pod`], …) unit-tested without a cluster, mirroring
//! [`super::mover::inherited_security_context_from_pods`].

use k8s_openapi::api::core::v1::{PersistentVolume, PersistentVolumeClaim, Pod, Toleration};
use k8s_openapi::api::storage::v1::VolumeAttachment;
use kube::Api;
use kube::api::ListParams;

use kopiur_api::common::SourceColocationMode;

use super::detach::{AttachmentList, AttachmentListRead};
use crate::error::{Error, Result};
use crate::jobs::{HOSTNAME_LABEL, NodePin};

/// How a PVC's access modes affect node co-location.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessClass {
    /// `ReadWriteMany`/`ReadOnlyMany`: attachable to many nodes — no Multi-Attach
    /// risk, so the mover schedules freely.
    Shareable,
    /// `ReadWriteOnce`: one node at a time, but many pods on that node. Co-locate.
    Rwo,
    /// `ReadWriteOncePod`: one pod cluster-wide. A second (mover) pod cannot mount it
    /// while a workload holds it — co-location cannot help.
    Rwop,
}

/// Classify a PVC's bound access modes. `ReadWriteMany`/`ReadOnlyMany` win (the volume
/// is genuinely multi-node-attachable); then `ReadWriteOncePod`; otherwise (including an
/// empty/unknown list) the conservative `ReadWriteOnce`.
pub fn classify_access(modes: &[String]) -> AccessClass {
    if modes
        .iter()
        .any(|m| m == "ReadWriteMany" || m == "ReadOnlyMany")
    {
        AccessClass::Shareable
    } else if modes.iter().any(|m| m == "ReadWriteOncePod") {
        AccessClass::Rwop
    } else {
        AccessClass::Rwo
    }
}

/// Whether the claim is bound to a `PersistentVolume` yet (`spec.volumeName`).
///
/// Separates the two very different "no node found" cases (#832): a BOUND RWO
/// volume whose node Kopiur could not discover (it exists somewhere, and a
/// mover on the wrong node would hit Multi-Attach), and an UNBOUND
/// `WaitForFirstConsumer` claim that has no volume yet — nothing is attached
/// anywhere, so there is nothing to collide with, and the mover, as its first
/// consumer, is what decides where the volume is provisioned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimBinding {
    /// `spec.volumeName` is set: a volume exists and may be attached to a node.
    Bound,
    /// No volume yet (late binding): the claim's first consumer picks the node.
    Unbound,
}

impl ClaimBinding {
    /// Read the binding from a claim's `spec.volumeName`.
    pub fn of(pvc: &PersistentVolumeClaim) -> Self {
        match pvc.spec.as_ref().and_then(|s| s.volume_name.as_deref()) {
            Some(v) if !v.is_empty() => ClaimBinding::Bound,
            Some(_) | None => ClaimBinding::Unbound,
        }
    }
}

/// What the cluster reads told us about the source PVC — the pure input to
/// [`decide_colocation`]. Not `Eq`: embeds `k8s-openapi` `Toleration` (`PartialEq` only).
#[derive(Debug, Clone, PartialEq)]
pub struct SourceFacts {
    /// The PVC's access-mode class.
    pub access: AccessClass,
    /// The node the volume is attached to (consumer pod `nodeName`, the claim's
    /// `selected-node`, PV `nodeAffinity`, or `VolumeAttachment`), if discoverable.
    pub node: Option<NodePin>,
    /// Tolerations copied from the holder pod, so a hostname pin can land on the same
    /// tainted node. Empty when no holder pod was found.
    pub tolerations: Vec<Toleration>,
    /// Whether a live pod currently mounts the PVC (drives the held-RWOP failure).
    pub held_by_pod: bool,
    /// Whether the claim has a volume yet (decides what `Required` does when no
    /// node was found).
    pub binding: ClaimBinding,
}

/// The co-location outcome the reconciler acts on. Not `Eq`: a `Pin` carries
/// `k8s-openapi` `Toleration`s (`PartialEq` only).
#[derive(Debug, Clone, PartialEq)]
pub enum ColocationDecision {
    /// Pin the mover to `node` and union `tolerations` (from the holder) into the pod.
    Pin {
        /// The node the RWO volume is attached to.
        node: NodePin,
        /// Tolerations inherited from the holder pod.
        tolerations: Vec<Toleration>,
    },
    /// No pin needed: `Shareable`, an unheld RWO/RWOP volume (the mover can attach it),
    /// an unbound unheld claim (the mover is its first consumer), or `Disabled`. The
    /// mover follows its resolved placement (recipe `mover`, else `moverDefaults`).
    Free,
    /// A bound (or pod-held) RWO volume's node could not be determined and
    /// `mode: Required`. Transient — the workload may start. The `String` is an
    /// actionable message.
    MissingNode(String),
    /// A `ReadWriteOncePod` volume is held by a live pod — co-mount is impossible.
    /// Structural — the user must scale the workload down or change the access mode.
    RwopHeld(String),
}

/// What [`resolve_source_colocation`] found: a co-location decision, or the
/// typed fact that the PVC does not exist. Absence is deliberately NOT an
/// `Error` here — the same read serves three different PVC kinds (a Snapshot's
/// direct source, an operator-staged claim, a Restore target), and only the
/// caller knows which one vanished and what that means (issue #382: flattening
/// absence into `Error::MissingDependency` inside this helper condemned the
/// permanently-deleted-source case to a 30-60s retry-forever loop). Callers
/// `match` exhaustively — no `_ =>`. Not `Eq`: embeds [`ColocationDecision`].
#[derive(Debug, Clone, PartialEq)]
pub enum ColocationOutcome {
    /// The PVC exists; act on the decision ([`apply_colocation`]).
    Resolved(ColocationDecision),
    /// The PVC does not exist (a live-confirmed 404, never a read error).
    SourcePvcAbsent {
        /// The namespace the PVC was looked up in.
        namespace: String,
        /// The PVC name that does not exist.
        name: String,
    },
}

/// Decide co-location from the (pure) facts. Exhaustive `match` over the mode + access
/// class — the type-safety thesis (ADR §5.5): a new mode/class cannot compile until it
/// is handled. `pvc` is the `namespace/name` used in the actionable failure messages.
pub fn decide_colocation(
    mode: SourceColocationMode,
    facts: &SourceFacts,
    pvc: &str,
) -> ColocationDecision {
    match mode {
        SourceColocationMode::Disabled => ColocationDecision::Free,
        SourceColocationMode::Auto | SourceColocationMode::Required => match facts.access {
            // Multi-node attachable → no Multi-Attach risk.
            AccessClass::Shareable => ColocationDecision::Free,
            AccessClass::Rwop => {
                if facts.held_by_pod {
                    ColocationDecision::RwopHeld(format!(
                        "PVC `{pvc}` is ReadWriteOncePod and held by a running pod, so the mover \
                         cannot mount it. Fix: scale the workload down before backing it up, \
                         switch the PVC to ReadWriteMany, or set \
                         moverDefaults.sourceColocation.mode=Disabled"
                    ))
                } else {
                    // Nothing holds it → the mover is the sole pod; attach freely.
                    ColocationDecision::Free
                }
            }
            AccessClass::Rwo => match &facts.node {
                Some(node) => ColocationDecision::Pin {
                    node: node.clone(),
                    tolerations: facts.tolerations.clone(),
                },
                None => rwo_without_node(mode, facts, pvc),
            },
        },
    }
}

/// An RWO claim whose node Kopiur could not find. Under `Auto` (and `Disabled`,
/// which [`decide_colocation`] short-circuits before reaching here) the mover can
/// attach it anywhere. Under `Required` Kopiur refuses rather than guess — EXCEPT
/// for an unbound claim nothing holds (#832): there is no volume to Multi-Attach,
/// and refusing would requeue forever, because the mover is the claim's first
/// consumer and no node can appear until it runs. Exhaustive over both enums.
fn rwo_without_node(
    mode: SourceColocationMode,
    facts: &SourceFacts,
    pvc: &str,
) -> ColocationDecision {
    match mode {
        SourceColocationMode::Disabled | SourceColocationMode::Auto => ColocationDecision::Free,
        SourceColocationMode::Required => match (facts.binding, facts.held_by_pod) {
            (ClaimBinding::Unbound, false) => ColocationDecision::Free,
            // A volume exists (or a pod is about to claim one) on a node we could
            // not see: guessing could Multi-Attach.
            (ClaimBinding::Bound, _) | (ClaimBinding::Unbound, true) => {
                ColocationDecision::MissingNode(format!(
                    "PVC `{pvc}` is ReadWriteOnce and kopiur could not determine which node \
                     it is attached to (sourceColocation.mode is Required). Fix: start the \
                     workload that uses it, switch the PVC to ReadWriteMany, or set \
                     moverDefaults.sourceColocation.mode=Disabled"
                ))
            }
        },
    }
}

/// Does this pod mount `claim_name` via a `persistentVolumeClaim` volume? Delegates to the
/// canonical scanner in `kopiur_api::secctx_compat` so the colocation and securityContext-
/// compatibility paths can never drift on what "mounts this claim" means.
pub fn pod_mounts_claim(pod: &Pod, claim_name: &str) -> bool {
    kopiur_api::secctx_compat::pod_mounts_claim(pod, claim_name)
}

/// Pick the pod that best represents the volume's current holder: a `Running` mounter
/// preferred (its `nodeName` is the live attach node), otherwise a non-running one
/// (e.g. a `Pending` pod that has already reserved the volume); ties broken by
/// `(namespace, name)` so the pick is independent of apiserver list order.
///
/// Kopiur's own pods stay eligible, unlike the security-context inheritance pick: a
/// live prior mover genuinely holds the RWO volume's attach node, which is exactly
/// the question asked here.
pub fn pick_holder_pod<'a>(pods: &'a [Pod], claim_name: &str) -> Option<&'a Pod> {
    let mut mounters: Vec<&Pod> = pods
        .iter()
        .filter(|p| pod_mounts_claim(p, claim_name))
        .collect();
    kopiur_api::secctx_compat::sort_running_first(&mut mounters);
    mounters.first().copied()
}

/// Extract the `kubernetes.io/hostname` value from a PV's `spec.nodeAffinity.required`
/// (topology-pinned local/CSI volumes advertise their node this way). Returns the first
/// `In` hostname found across the required terms.
pub fn pv_hostname_from_affinity(pv: &PersistentVolume) -> Option<String> {
    let required = pv
        .spec
        .as_ref()?
        .node_affinity
        .as_ref()?
        .required
        .as_ref()?;
    required
        .node_selector_terms
        .iter()
        .filter_map(|t| t.match_expressions.as_ref())
        .flatten()
        .find(|e| e.key == HOSTNAME_LABEL && e.operator == "In")
        .and_then(|e| e.values.as_ref())
        .and_then(|vals| vals.first().cloned())
}

/// From a list of `VolumeAttachment`s, return the node a PV is *currently attached* to:
/// the attachment whose `spec.source.persistentVolumeName` matches `pv_name` and whose
/// `status.attached` is true. (During a node-to-node handoff two attachments can exist;
/// we take the attached one.)
pub fn attached_node_from_list(attachments: &[VolumeAttachment], pv_name: &str) -> Option<String> {
    attachments
        .iter()
        .find(|va| {
            va.spec.source.persistent_volume_name.as_deref() == Some(pv_name)
                && va.status.as_ref().map(|s| s.attached).unwrap_or(false)
        })
        .map(|va| va.spec.node_name.clone())
}

/// Resolve the co-location decision for the PVC `pvc_name` in `pvc_ns`, under `mode`.
///
/// `Disabled` short-circuits (no reads). Otherwise: read the PVC — a 404 is the
/// typed [`ColocationOutcome::SourcePvcAbsent`], for the CALLER to classify —
/// and classify its access modes; for RWO/RWOP, find the holder pod (its
/// `nodeName` + tolerations); if no node yet and RWO, fall back to the bound
/// PV's `nodeAffinity` then a `VolumeAttachment`. The decision itself is the
/// pure [`decide_colocation`]. A read ERROR (not a 404) keeps today's transient
/// `MissingDependency` shape: the apiserver may be blipping, so absence is
/// never inferred from a failed read.
pub async fn resolve_source_colocation(
    client: &kube::Client,
    pvc_ns: &str,
    pvc_name: &str,
    mode: SourceColocationMode,
) -> Result<ColocationOutcome> {
    if matches!(mode, SourceColocationMode::Disabled) {
        return Ok(ColocationOutcome::Resolved(ColocationDecision::Free));
    }
    let id = format!("{pvc_ns}/{pvc_name}");

    let pvc: PersistentVolumeClaim = match Api::namespaced(client.clone(), pvc_ns)
        .get_opt(pvc_name)
        .await
        .map_err(|e| {
            Error::MissingDependency(format!(
                "cannot read source PVC `{id}` to find its node: {e}"
            ))
        })? {
        Some(pvc) => pvc,
        None => {
            return Ok(ColocationOutcome::SourcePvcAbsent {
                namespace: pvc_ns.to_string(),
                name: pvc_name.to_string(),
            });
        }
    };

    let modes = pvc
        .status
        .as_ref()
        .and_then(|s| s.access_modes.clone())
        .or_else(|| pvc.spec.as_ref().and_then(|s| s.access_modes.clone()))
        .unwrap_or_default();
    let access = classify_access(&modes);
    let binding = ClaimBinding::of(&pvc);

    // Shareable volumes never need a node — skip the pod/PV/VA reads entirely.
    if access == AccessClass::Shareable {
        return Ok(ColocationOutcome::Resolved(decide_colocation(
            mode,
            &SourceFacts {
                access,
                node: None,
                tolerations: Vec::new(),
                held_by_pod: false,
                binding,
            },
            &id,
        )));
    }

    // Primary: the consuming pod's nodeName (and tolerations).
    let pods: Vec<Pod> = Api::<Pod>::namespaced(client.clone(), pvc_ns)
        .list(&ListParams::default())
        .await?
        .items;
    let holder = pick_holder_pod(&pods, pvc_name);
    let held_by_pod = holder.is_some();
    // The holder's `nodeName` keeps the hostname-label pin it has always had.
    let mut node = holder
        .and_then(|p| p.spec.as_ref().and_then(|s| s.node_name.clone()))
        .map(NodePin::Hostname);
    let tolerations = holder
        .and_then(|p| p.spec.as_ref().and_then(|s| s.tolerations.clone()))
        .unwrap_or_default();

    // An unbound late-binding claim the scheduler already placed (its first
    // consumer was scheduled, or the populator stamped its prime) is provisioned
    // on `selected-node`: put the mover there, where the volume will appear. The
    // annotation holds a Node's name, which need not match its hostname label.
    if node.is_none() && access == AccessClass::Rwo && binding == ClaimBinding::Unbound {
        node = selected_node(&pvc).map(NodePin::Name);
    }

    // Fallbacks (RWO only — RWOP's outcome is decided by `held_by_pod`): the bound PV's
    // nodeAffinity, then the CSI VolumeAttachment ground truth.
    let pv_name = pvc.spec.as_ref().and_then(|s| s.volume_name.clone());
    if node.is_none()
        && access == AccessClass::Rwo
        && let Some(pv_name) = pv_name
    {
        // PV nodeAffinity (topology-pinned volumes with no consumer pod).
        if let Ok(pv) = Api::<PersistentVolume>::all(client.clone())
            .get(&pv_name)
            .await
        {
            node = pv_hostname_from_affinity(&pv).map(NodePin::Hostname);
        }
        // VolumeAttachment (volume still attached though the pod is gone).
        // Cluster-scoped: a namespaced install's Role RBAC can never grant it,
        // so a 403 degrades to "no node discovered" (the RBAC's documented
        // contract — co-location there relies on the consuming-pod lookup
        // above) instead of wedging the whole reconcile.
        if node.is_none() {
            // A consistent read, unlike the detach wait's: a stale answer
            // here pins the mover to the wrong node.
            match super::detach::list_volume_attachments(client, AttachmentListRead::Consistent)
                .await
                .map_err(Error::Kube)?
            {
                AttachmentList::Listed(attachments) => {
                    node = attached_node_from_list(&attachments, &pv_name).map(NodePin::Hostname);
                }
                AttachmentList::Forbidden => {
                    tracing::debug!(
                        pv = %pv_name,
                        "cannot list VolumeAttachments (namespaced install); using the \
                         consuming pod to find the node"
                    );
                }
            }
        }
    }

    Ok(ColocationOutcome::Resolved(decide_colocation(
        mode,
        &SourceFacts {
            access,
            node,
            tolerations,
            held_by_pod,
            binding,
        },
        &id,
    )))
}

/// The node a late-binding claim's provisioning was scheduled to
/// (`volume.kubernetes.io/selected-node`), if the scheduler (or the populator)
/// set one.
pub fn selected_node(pvc: &PersistentVolumeClaim) -> Option<String> {
    pvc.metadata
        .annotations
        .as_ref()?
        .get(SELECTED_NODE_ANNOTATION)
        .filter(|n| !n.is_empty())
        .cloned()
}

/// The annotation a late-binding (`WaitForFirstConsumer`) PVC carries once the
/// scheduler picks a node for its first consuming pod.
pub const SELECTED_NODE_ANNOTATION: &str = "volume.kubernetes.io/selected-node";

/// Convert a [`ColocationDecision`] into the merged `(affinity, tolerations)` for the
/// mover pod, or an actionable error. On [`ColocationDecision::Pin`] the node pin is
/// AND-merged into `base_affinity` ([`crate::jobs::pin_affinity`]) and the
/// holder's tolerations are unioned onto `base_tolerations`. `Free` passes the base
/// through unchanged. `MissingNode`/`RwopHeld` become the classified errors.
pub fn apply_colocation(
    decision: ColocationDecision,
    base_affinity: Option<k8s_openapi::api::core::v1::Affinity>,
    base_tolerations: Option<Vec<Toleration>>,
) -> Result<(
    Option<k8s_openapi::api::core::v1::Affinity>,
    Option<Vec<Toleration>>,
)> {
    match decision {
        ColocationDecision::Free => Ok((base_affinity, base_tolerations)),
        ColocationDecision::Pin { node, tolerations } => {
            let affinity = Some(crate::jobs::pin_affinity(base_affinity, &node));
            let merged = union_tolerations(base_tolerations, tolerations);
            Ok((affinity, merged))
        }
        // Transient: the workload may start and the node become resolvable.
        ColocationDecision::MissingNode(msg) => Err(Error::MissingDependency(msg)),
        // Structural: the user must change the workload/PVC for this to ever succeed.
        ColocationDecision::RwopHeld(msg) => Err(Error::Validation(msg)),
    }
}

/// Union the holder's tolerations onto the mover's base tolerations, dropping exact
/// duplicates (so a pin onto a tainted node the operator already tolerates doesn't
/// double up). Order: base first, then any holder tolerations not already present.
pub fn union_tolerations(
    base: Option<Vec<Toleration>>,
    extra: Vec<Toleration>,
) -> Option<Vec<Toleration>> {
    if extra.is_empty() {
        return base;
    }
    let mut out = base.unwrap_or_default();
    for t in extra {
        if !out.contains(&t) {
            out.push(t);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests;
