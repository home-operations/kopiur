//! The group-capture half of staging: converge on the shared group, pick its
//! class, and resolve this member's `GroupStage`.

use kube::ResourceExt;

use super::{
    GROUP_SNAPSHOT_GROUP, GROUP_SNAPSHOT_VERSION, GroupMember, VgsWait,
    build_volume_group_snapshot, member_wait_outcome, read_group, resolve_group_members, vgs_api,
    vgs_wait_outcome, volume_group_snapshot_class_ar,
};
use crate::error::Result;
use crate::io::apply::apply;
use crate::io::staging::list_csi_classes;

/// Create (or converge on) the shared group. Idempotent: N racing members
/// server-side-apply the same object over the same deterministic name.
pub async fn ensure_group(
    client: &kube::Client,
    ns: &str,
    name: &str,
    selector: &k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector,
    class: &str,
) -> Result<()> {
    let obj = build_volume_group_snapshot(name, ns, selector, class, name);
    apply(&vgs_api(client, ns), name, &obj).await?;
    Ok(())
}

/// The group-capture half's outcome, mirroring [`crate::io::staging::StagingOutcome`]
/// but scoped to "is my member snapshot ready".
#[derive(Debug, Clone, PartialEq)]
pub enum GroupStage {
    /// This PVC's member snapshot exists and is usable.
    Ready {
        /// The member snapshot to restore the staged PVC from.
        member: GroupMember,
    },
    /// Not ready yet — requeue.
    Waiting {
        /// kstatus condition reason.
        reason: &'static str,
        /// Deterministic message (no `now()`).
        message: String,
    },
    /// Terminal for this member.
    Failed {
        /// kstatus condition reason.
        reason: &'static str,
        /// Actionable what/why/fix message.
        message: String,
    },
}

/// The annotation marking the default `VolumeGroupSnapshotClass` for a driver.
///
/// **Not** [`crate::io::staging::DEFAULT_CLASS_ANNOTATION`], and not derivable from
/// the API group either: external-snapshotter uses `groupsnapshot.storage.`
/// **`kubernetes`**`.io/is-default-class` (`pkg/utils/util.go`
/// `IsDefaultGroupSnapshotClassAnnotation`), while the API group is
/// `groupsnapshot.storage.`**`k8s`**`.io`. Reading the per-volume annotation
/// here silently marks every group class non-default, so a cluster with two
/// classes for one driver fails `AmbiguousClass` even though it annotated one
/// exactly as the CSI docs say to.
pub const DEFAULT_GROUP_CLASS_ANNOTATION: &str =
    "groupsnapshot.storage.kubernetes.io/is-default-class";

/// List `VolumeGroupSnapshotClass`es. `None` when the API group is not served
/// (the group-snapshot stack is not installed), which is a distinct and much
/// more actionable answer than "no class matched".
pub async fn list_group_classes(
    client: &kube::Client,
) -> Result<Option<Vec<crate::io::staging::ClassInfo>>> {
    list_csi_classes(
        client,
        &volume_group_snapshot_class_ar(),
        DEFAULT_GROUP_CLASS_ANNOTATION,
    )
    .await
}

/// Drive the shared capture for one member: resolve the class, converge the
/// group, wait for it, then find THIS PVC's member snapshot.
///
/// Every member runs this independently against the same object, which is what
/// makes their outcome consistent without any coordination.
#[allow(clippy::too_many_arguments)]
pub async fn resolve_group_stage(
    client: &kube::Client,
    policy: &kopiur_api::SnapshotPolicy,
    group: &kopiur_api::SnapshotSourceGroup,
    source_index: usize,
    pvc_namespace: &str,
    pvc_name: &str,
    provisioner: Option<&str>,
    timeout: Option<std::time::Duration>,
) -> Result<GroupStage> {
    let ns = group.namespace.as_str();
    let name = group.volume_group_snapshot_name.as_str();

    let Some(selector) = policy
        .spec
        .sources
        .get(source_index)
        .and_then(|s| s.pvc_selector.as_ref())
        .and_then(|s| s.label_selector.as_ref())
    else {
        return Ok(GroupStage::Failed {
            reason: crate::consts::REASON_GROUP_MEMBER_MISSING,
            message: format!(
                "this Snapshot uses VolumeGroupSnapshot `{ns}/{name}`, but SnapshotPolicy `{}` source \
                 #{source_index} no longer has a pvcSelector with a labelSelector (the policy \
                 changed mid-run). Delete this Snapshot and let the schedule re-run.",
                policy.name_any(),
            ),
        });
    };

    // Class resolution mirrors the per-volume path, including the
    // stack-not-installed distinction: `groupsnapshot.storage.k8s.io` is a
    // separate, Beta API group that many clusters do not serve at all.
    let Some(provisioner) = provisioner else {
        return Ok(GroupStage::Failed {
            reason: crate::consts::REASON_NO_GROUP_CLASS,
            message: format!(
                "PVC `{pvc_namespace}/{pvc_name}` has no StorageClass, so no \
                 VolumeGroupSnapshotClass can be matched. Fix: set `copyMethod: Direct`, or \
                 `groupBy: None`."
            ),
        });
    };
    let Some(classes) = list_group_classes(client).await? else {
        return Ok(GroupStage::Failed {
            reason: crate::consts::REASON_NO_GROUP_CLASS,
            message: format!(
                "`groupBy: VolumeGroupSnapshot` needs the \
                 {GROUP_SNAPSHOT_GROUP}/{GROUP_SNAPSHOT_VERSION} API, which this cluster does not \
                 serve. Fix: install or upgrade to external-snapshotter 8.6+ (the first release \
                 that serves {GROUP_SNAPSHOT_VERSION}), or set `groupBy: None`."
            ),
        });
    };
    let class = match crate::io::staging::decide_class(&classes, provisioner, None) {
        crate::io::staging::ClassDecision::Use(name) => name,
        crate::io::staging::ClassDecision::NoneForDriver(driver)
        | crate::io::staging::ClassDecision::ExplicitNotFound(driver) => {
            return Ok(GroupStage::Failed {
                reason: crate::consts::REASON_NO_GROUP_CLASS,
                message: format!(
                    "no VolumeGroupSnapshotClass exists for CSI driver `{driver}`. Fix: create one, \
                     or set `groupBy: None` (many drivers support only per-volume snapshots)."
                ),
            });
        }
        crate::io::staging::ClassDecision::Ambiguous { driver, candidates } => {
            return Ok(GroupStage::Failed {
                reason: crate::consts::REASON_NO_GROUP_CLASS,
                message: format!(
                    "multiple VolumeGroupSnapshotClasses match driver `{driver}` ({}) and none is \
                     the default. Fix: annotate one {DEFAULT_GROUP_CLASS_ANNOTATION}=true",
                    candidates.join(", ")
                ),
            });
        }
    };

    // Converge the shared object. N members race here by design.
    ensure_group(client, ns, name, selector, &class).await?;

    match read_group(client, ns, name).await? {
        None => Ok(GroupStage::Waiting {
            reason: crate::consts::GROUP_STAGING_WAITING_REASON,
            message: format!("waiting for VolumeGroupSnapshot `{ns}/{name}` to become readyToUse"),
        }),
        Some(obs) => match vgs_wait_outcome(&obs, ns, name, &class, timeout, chrono::Utc::now()) {
            VgsWait::Waiting(message) => Ok(GroupStage::Waiting {
                reason: crate::consts::GROUP_STAGING_WAITING_REASON,
                message,
            }),
            VgsWait::Failed { reason, message } => Ok(GroupStage::Failed { reason, message }),
            VgsWait::Ready => {
                let members = resolve_group_members(client, ns, name).await?;
                match members.get(&(pvc_namespace.to_string(), pvc_name.to_string())) {
                    Some(member) => Ok(GroupStage::Ready {
                        member: member.clone(),
                    }),
                    // Not terminal on sight: the member snapshots lag the
                    // group's readiness, and a genuinely excluded PVC (the
                    // selector re-evaluates at CREATE time, so the captured set
                    // can differ from what the expander matched) is named only
                    // once the staging deadline passes — never staged from a
                    // neighbour's snapshot. See [`member_wait_outcome`].
                    None => Ok(member_wait_outcome(
                        &obs,
                        ns,
                        name,
                        pvc_namespace,
                        pvc_name,
                        timeout,
                        chrono::Utc::now(),
                    )),
                }
            }
        },
    }
}
