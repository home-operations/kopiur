//! Group lifetime: the fail-closed refcount reap gate over sibling members and
//! the release of the group's source protection.

use kube::api::{DeleteParams, ListParams};
use kube::core::DynamicObject;
use kube::{Api, ResourceExt};

use kopiur_api::{Snapshot, SnapshotPhase};

use super::vgs_api;
use crate::error::Result;

/// One sibling's state, as the reap gate sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SiblingState {
    /// Whether the member reached a terminal phase (no further Job can launch).
    pub terminal: bool,
    /// Whether its staged `-src` PVC still EXISTS in the cluster.
    ///
    /// Observed live, deliberately NOT read from `status.staged.ready`. That
    /// field is set when staging succeeds and is never cleared on the success
    /// path, so trusting it would make every member that ever staged look
    /// permanently un-reapable — the group would then leak until the sweep's
    /// min-age floor expired, on every single grouped run.
    pub staged_pvc_present: bool,
}

/// **Pure.** Whether the shared group may be reaped, given its members.
///
/// Reapable only when EVERY sibling is terminal **and** none still holds a
/// staged PVC restoring from a member snapshot. Deleting it earlier cascades
/// onto the member `VolumeSnapshot`s and pulls the rug from under an in-flight
/// CSI restore.
///
/// Fails **closed**: the caller passes `None` when it could not enumerate
/// siblings, and a read it could not complete must never look like "nobody
/// needs it".
pub fn group_reapable(siblings: Option<&[SiblingState]>) -> bool {
    let Some(siblings) = siblings else {
        return false;
    };
    siblings.iter().all(|s| s.terminal && !s.staged_pvc_present)
}

/// Observe each member's terminal-ness and whether its staged PVC still exists.
///
/// `None` means a read failed — the caller must then leave the group alone.
/// Split out of [`cleanup_group_if_unused`] so the reap path stays a short,
/// readable sequence of gates.
async fn sibling_states(
    client: &kube::Client,
    ns: &str,
    group: &str,
    members: &[&Snapshot],
) -> Option<Vec<SiblingState>> {
    let mut states = Vec::with_capacity(members.len());
    for m in members {
        // A central member's stage is in the operator namespace, under a name
        // that carries a hash. Looking only beside the group would read such a
        // member as "no stage" and reap the group under its restore.
        let site = crate::io::central::MoverSite::pinned(
            m.status.as_ref().and_then(|st| st.job.as_ref()),
            ns,
            &m.name_any(),
        );
        let pvc_api: Api<k8s_openapi::api::core::v1::PersistentVolumeClaim> =
            Api::namespaced(client.clone(), site.namespace(ns));
        let staged = site.staged_pvc_name(&m.name_any());
        let uid = m.uid().unwrap_or_default();
        let staged_pvc_present = match pvc_api.get_opt(&staged).await {
            // A claim of that name that belongs to another run is not this
            // member's stage.
            Ok(p) => p.is_some_and(|pvc| !site.is_foreign(&pvc.metadata, &uid)),
            // Same fail-closed rule as the LIST: an unreadable PVC must never
            // read as "gone", or the group is deleted under a live restore.
            Err(e) => {
                tracing::warn!(group = %group, snapshot = %m.name_any(), error = %e, "could not check a group member's staged PVC; leaving the VolumeGroupSnapshot in place");
                return None;
            }
        };
        states.push(SiblingState {
            // Exhaustive, NOT `SnapshotPhase::is_terminal()`: this set
            // deliberately EXCLUDES `Discovered` (a catalog row is never a
            // group member with a stage to release) — the two sets differ, so
            // they must not be collapsed.
            terminal: match m.status.as_ref().and_then(|st| st.phase.as_ref()) {
                Some(
                    SnapshotPhase::Succeeded | SnapshotPhase::Failed | SnapshotPhase::Unchanged,
                ) => true,
                Some(
                    SnapshotPhase::Pending
                    | SnapshotPhase::Running
                    | SnapshotPhase::Deleting
                    | SnapshotPhase::Discovered,
                )
                | None => false,
                // A sibling in an unreadable phase is NOT done: keeping the
                // shared VolumeGroupSnapshot alive is the fail-closed answer
                // (deleting it under a live member loses the stage).
                Some(SnapshotPhase::Unknown(_)) => false,
            },
            staged_pvc_present,
        });
    }
    Some(states)
}

/// Reap the shared `VolumeGroupSnapshot` if no sibling still needs it.
///
/// Deleting the group cascades onto its member `VolumeSnapshot`s (they carry an
/// ownerReference to it), which is exactly why the members are never deleted
/// directly here — that would race the as-source-protection ordering
/// `cleanup_staged_source` was written for.
pub async fn cleanup_group_if_unused(client: &kube::Client, ns: &str, group: &str) -> Result<bool> {
    let snaps: Api<Snapshot> = Api::namespaced(client.clone(), ns);
    // Siblings are found by the SPEC field that pins the group, NOT by a label.
    //
    // A label would have to be stamped by three independent minting paths (the
    // schedule, `kubectl kopiur snapshot now`, and a hand-applied CR), and
    // missing it in any one is catastrophic rather than cosmetic: the list comes
    // back empty, `group_reapable` is vacuously true, and the FIRST member to
    // finish deletes the shared capture out from under its siblings — cascading
    // onto their member VolumeSnapshots mid-restore. Reading `spec.source.group`
    // cannot drift: it is the same field that told this member which group to
    // wait on in the first place.
    //
    // Fail closed on a list error: pretending "nobody needs it" would delete a
    // capture N live backups are restoring from.
    let all = match snaps.list(&ListParams::default()).await {
        Ok(list) => list.items,
        Err(e) => {
            tracing::warn!(group = %group, error = %e, "could not list group members; leaving the VolumeGroupSnapshot in place");
            return Ok(false);
        }
    };
    let members: Vec<&Snapshot> = all
        .iter()
        .filter(|s| {
            s.spec
                .source
                .as_ref()
                .and_then(|src| src.group.as_ref())
                .is_some_and(|g| g.volume_group_snapshot_name == group)
        })
        .collect();

    // `None` = a read failed; the reap then fails closed.
    let Some(states) = sibling_states(client, ns, group, &members).await else {
        return Ok(false);
    };
    if !group_reapable(Some(&states)) {
        return Ok(false);
    }
    match vgs_api(client, ns)
        .delete(group, &DeleteParams::background())
        .await
    {
        Ok(_) => {
            tracing::info!(group = %group, namespace = %ns, "deleted shared VolumeGroupSnapshot (all members finished)");
            Ok(true)
        }
        Err(kube::Error::Api(e)) if e.code == 404 => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Release the member `VolumeSnapshot`s of a deleted group from the CSI
/// provisioner's stale finalizer (see
/// [`crate::io::central::release_source_protection`]). Central runs only: an
/// in-namespace restore does not leave that finalizer behind.
///
/// Every member is tried, because the group is shared: this run's own member
/// and each sibling's go with the group. Each one is released only on its own
/// proof, so a member whose restore was never seen to finish is left to the
/// provisioner.
///
/// `reaped` is whether this pass deleted the group. The members then follow by
/// garbage collection, at a moment nothing here observes. They are deleted
/// directly as well, so that each carries its deletion timestamp NOW: that
/// timestamp is what the release checks, and what bounds its retries. It is
/// safe at this point and only at this point: the group was reapable, so no
/// sibling is still restoring from a member.
///
/// Best effort, like the single-snapshot path: a read or a delete that fails
/// is logged and reads as "nothing to release".
pub async fn release_group_source_protection(
    client: &kube::Client,
    ns: &str,
    group: &str,
    reaped: bool,
) -> crate::io::central::StageCleanup {
    let vs_api: Api<DynamicObject> = Api::namespaced_with(
        client.clone(),
        ns,
        &crate::io::staging::volume_snapshot_ar_pub(),
    );
    let members = match vs_api.list(&ListParams::default()).await {
        Ok(list) => list.items,
        Err(e) => {
            tracing::warn!(group = %group, error = %e, "could not list the group's member VolumeSnapshots; leaving their finalizers to the provisioner");
            return crate::io::central::StageCleanup::Complete;
        }
    };
    let mut outcome = crate::io::central::StageCleanup::Complete;
    for member in members.iter().filter(|vs| is_member_of(vs, group)) {
        let name = member.name_any();
        if reaped
            && member.metadata.deletion_timestamp.is_none()
            && let Err(e) = vs_api.delete(&name, &DeleteParams::background()).await
        {
            tracing::warn!(group = %group, volume_snapshot = %name, error = %e, "could not delete a member VolumeSnapshot of the deleted group; leaving it to the garbage collector");
        }
        match crate::io::central::release_source_protection(client, ns, &name).await {
            crate::io::central::StageCleanup::Complete => {}
            crate::io::central::StageCleanup::Retry => {
                outcome = crate::io::central::StageCleanup::Retry
            }
        }
    }
    outcome
}

/// **Pure.** Whether the `VolumeSnapshot` `vs` is a member of the group named
/// `group`: its `status.volumeGroupSnapshotName` says so.
pub(super) fn is_member_of(vs: &DynamicObject, group: &str) -> bool {
    vs.data
        .get("status")
        .and_then(|s| s.get("volumeGroupSnapshotName"))
        .and_then(serde_json::Value::as_str)
        == Some(group)
}
