//! Member → PVC mapping: which member `VolumeSnapshot` of a shared group
//! captured which PVC (via its content and PV).

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::PersistentVolume;
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use kube::api::ListParams;
use kube::core::DynamicObject;
use kube::{Api, ResourceExt};

use crate::error::Result;

/// One member `VolumeSnapshot` of a group, as far as the mapping cares.
// No `Eq`: `Quantity` is `PartialEq` only (the k8s-openapi rule in CLAUDE.md).
#[derive(Debug, Clone, PartialEq)]
pub struct MemberVs {
    /// The member's `metadata.name`.
    pub name: String,
    /// `status.volumeGroupSnapshotName` — the back-pointer to its group.
    pub group: Option<String>,
    /// `status.boundVolumeSnapshotContentName`.
    pub content: Option<String>,
    /// `status.restoreSize`, used to size the staged PVC.
    pub restore_size: Option<Quantity>,
}

/// A `VolumeSnapshotContent`, reduced to the one field that identifies a volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentInfo {
    /// `metadata.name`.
    pub name: String,
    /// `spec.source.volumeHandle` — the CSI `volume_id` the snapshot came from.
    pub volume_handle: Option<String>,
}

/// A `PersistentVolume`, reduced to the CSI handle and the claim it is bound to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PvInfo {
    /// `spec.csi.volumeHandle`.
    pub volume_handle: String,
    /// `spec.claimRef.namespace`.
    pub claim_namespace: String,
    /// `spec.claimRef.name`.
    pub claim_name: String,
}

/// The member snapshot that captured one PVC.
// No `Eq`: see `MemberVs`.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupMember {
    /// The member `VolumeSnapshot`'s name — what the staged PVC restores from.
    pub volume_snapshot_name: String,
    /// Its `restoreSize`, if reported.
    pub restore_size: Option<Quantity>,
}

/// **Pure.** Map each member `VolumeSnapshot` of `group` to the PVC it captured.
///
/// `VolumeGroupSnapshotStatus` carries only
/// `boundVolumeGroupSnapshotContentName`, `creationTime`, `readyToUse` and
/// `error` — there is **no member list** (the information lives on the
/// *content*). So the mapping is reconstructed in three hops:
///
/// 1. member `VolumeSnapshot`s, by `status.volumeGroupSnapshotName`;
/// 2. each one's bound `VolumeSnapshotContent` → `spec.source.volumeHandle`
///    (**required**, not optional: a group-created member is content-sourced,
///    so its own `spec.source.persistentVolumeClaimName` is empty);
/// 3. the `PersistentVolume` with that CSI handle → `spec.claimRef`.
///
/// A member whose content or PV cannot be resolved is **omitted, not guessed**.
/// The caller turns a missing self-entry into a named terminal failure, which is
/// also the correct handling for the inherent race that the snapshot-controller
/// re-evaluates the group's selector at create time.
pub fn map_group_members(
    members: &[MemberVs],
    contents: &[ContentInfo],
    pvs: &[PvInfo],
    group: &str,
) -> BTreeMap<(String, String), GroupMember> {
    let handle_by_content: BTreeMap<&str, &str> = contents
        .iter()
        .filter_map(|c| c.volume_handle.as_deref().map(|h| (c.name.as_str(), h)))
        .collect();
    let claim_by_handle: BTreeMap<&str, (&str, &str)> = pvs
        .iter()
        .map(|p| {
            (
                p.volume_handle.as_str(),
                (p.claim_namespace.as_str(), p.claim_name.as_str()),
            )
        })
        .collect();

    let mut out = BTreeMap::new();
    for m in members {
        if m.group.as_deref() != Some(group) {
            continue;
        }
        let Some(content) = m.content.as_deref() else {
            continue;
        };
        let Some(handle) = handle_by_content.get(content) else {
            continue;
        };
        let Some((ns, name)) = claim_by_handle.get(handle) else {
            continue;
        };
        out.insert(
            ((*ns).to_string(), (*name).to_string()),
            GroupMember {
                volume_snapshot_name: m.name.clone(),
                restore_size: m.restore_size.clone(),
            },
        );
    }
    out
}

/// Read everything [`map_group_members`] needs and run it.
pub async fn resolve_group_members(
    client: &kube::Client,
    ns: &str,
    group: &str,
) -> Result<BTreeMap<(String, String), GroupMember>> {
    let vs_api: Api<DynamicObject> = Api::namespaced_with(
        client.clone(),
        ns,
        &crate::io::staging::volume_snapshot_ar_pub(),
    );
    let members: Vec<MemberVs> = vs_api
        .list(&ListParams::default())
        .await?
        .items
        .iter()
        .map(|o| {
            let status = o.data.get("status");
            MemberVs {
                name: o.name_any(),
                group: status
                    .and_then(|s| s.get("volumeGroupSnapshotName"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
                content: status
                    .and_then(|s| s.get("boundVolumeSnapshotContentName"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
                restore_size: status
                    .and_then(|s| s.get("restoreSize"))
                    .and_then(serde_json::Value::as_str)
                    .map(|s| Quantity(s.to_string())),
            }
        })
        .collect();
    if members.iter().all(|m| m.group.as_deref() != Some(group)) {
        return Ok(BTreeMap::new());
    }

    let content_api: Api<DynamicObject> = Api::all_with(
        client.clone(),
        &crate::io::staging::volume_snapshot_content_ar_pub(),
    );
    let contents: Vec<ContentInfo> = content_api
        .list(&ListParams::default())
        .await?
        .items
        .iter()
        .map(|o| ContentInfo {
            name: o.name_any(),
            volume_handle: o
                .data
                .get("spec")
                .and_then(|s| s.get("source"))
                .and_then(|s| s.get("volumeHandle"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
        })
        .collect();

    let pv_api: Api<PersistentVolume> = Api::all(client.clone());
    let pvs: Vec<PvInfo> = pv_api
        .list(&ListParams::default())
        .await?
        .items
        .iter()
        .filter_map(|pv| {
            let spec = pv.spec.as_ref()?;
            let handle = spec.csi.as_ref()?.volume_handle.clone();
            let claim = spec.claim_ref.as_ref()?;
            Some(PvInfo {
                volume_handle: handle,
                claim_namespace: claim.namespace.clone()?,
                claim_name: claim.name.clone()?,
            })
        })
        .collect();

    Ok(map_group_members(&members, &contents, &pvs, group))
}
