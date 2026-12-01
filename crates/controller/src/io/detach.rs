//! Wait for a volume's CSI detach before deleting its claim (#784).
//!
//! Deleting a PVC whose pod just went away releases the PV to the CSI
//! provisioner at once, while the detach (`ControllerUnpublishVolume`, which
//! removes the `VolumeAttachment`) is still running. The provisioner refuses to
//! delete a volume that a `VolumeAttachment` still names, logs a
//! `VolumeFailedDelete` Warning on the PV, and retries. Nothing leaks, but every
//! staged backup leaves a few Warning events that read like a storage fault.
//!
//! So a bound claim is deleted only once no `VolumeAttachment` names its PV. The
//! wait is bounded ([`DETACH_WAIT_WINDOW_SECS`]) and anchored on the claim
//! ([`DETACH_WAIT_STARTED_ANNOTATION`]); past it, or whenever the attachments
//! cannot be read, the claim is deleted as before.
//!
//! The decisions ([`detach_wait`], [`pv_has_attachment`], [`detach_target`],
//! [`detach_gate_after_job_delete`]) are pure. [`claim_detach_gate`] does the
//! reads and the one annotation patch.

use k8s_openapi::api::core::v1::PersistentVolumeClaim;
use k8s_openapi::api::storage::v1::VolumeAttachment;
use kube::api::{ListParams, Patch, PatchParams};
use kube::core::ObjectMeta;
use kube::{Api, ResourceExt};

use crate::consts::{DETACH_WAIT_STARTED_ANNOTATION, DETACH_WAIT_WINDOW_SECS};

/// What a read of the `VolumeAttachment`s said about one PV.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentRead {
    /// A `VolumeAttachment` names the PV (attached, or still detaching).
    Attached,
    /// No `VolumeAttachment` names the PV.
    Detached,
    /// The controller may not list `VolumeAttachment`s (a namespaced install:
    /// the kind is cluster-scoped).
    Forbidden,
    /// The list failed for another reason.
    Unreadable,
}

/// What to do about a claim that is about to be deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetachWait {
    /// Delete the claim now.
    DeleteNow,
    /// The volume is still attached and the wait is not over. Look again
    /// shortly, and delete nothing yet.
    Wait,
    /// The volume is still attached after the whole wait. Delete the claim
    /// anyway.
    TimedOut {
        /// How long the wait lasted, in seconds.
        waited_secs: i64,
    },
}

/// Whether the caller knows that nothing will start a new pod on the claim.
///
/// The cleanup deletes the mover's pods before it waits. A mover Job that is
/// still live replaces them, the replacement attaches the volume again, and the
/// wait would then last its whole window for nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetachGate {
    /// The mover Job is finished or gone: wait for the detach.
    Enforce,
    /// A mover Job may still be live: do not wait.
    Skip,
}

/// The gate to use after an attempt to delete the mover Job. Only a Job that is
/// known to be gone (deleted now, or already absent) lets the cleanup wait.
/// Pure.
pub fn detach_gate_after_job_delete<T>(deleted: &Result<T, kube::Error>) -> DetachGate {
    match deleted {
        Ok(_) => DetachGate::Enforce,
        Err(kube::Error::Api(e)) if e.code == 404 => DetachGate::Enforce,
        Err(_) => DetachGate::Skip,
    }
}

/// Whether any of `attachments` names the PV `pv_name`. One that is still
/// detaching (`status.attached: false`, or being deleted) counts: the CSI
/// provisioner refuses to delete the volume until the object itself is gone.
/// Pure.
pub fn pv_has_attachment(attachments: &[VolumeAttachment], pv_name: &str) -> bool {
    attachments
        .iter()
        .any(|va| va.spec.source.persistent_volume_name.as_deref() == Some(pv_name))
}

/// The PV whose detach the deletion of `pvc` should wait for: the PV a live
/// claim is bound to. `None` for an unbound claim (nothing can be attached) and
/// for one that is already being deleted (the delete was issued; waiting
/// changes nothing). Pure.
pub fn detach_target(pvc: &PersistentVolumeClaim) -> Option<&str> {
    if pvc.metadata.deletion_timestamp.is_some() {
        return None;
    }
    pvc.spec
        .as_ref()
        .and_then(|s| s.volume_name.as_deref())
        .filter(|v| !v.is_empty())
}

/// When the detach wait of the claim `meta` began (unix seconds), read off
/// [`DETACH_WAIT_STARTED_ANNOTATION`]. `None` when the claim carries no mark,
/// or one that is not a time. Pure.
pub fn detach_wait_started(meta: &ObjectMeta) -> Option<i64> {
    let value = meta
        .annotations
        .as_ref()?
        .get(DETACH_WAIT_STARTED_ANNOTATION)?;
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|t| t.timestamp())
}

/// Decide whether a claim may be deleted, from what the read said, when the
/// wait began (`None`: it has not), and the clock `now` (unix seconds). Pure
/// and exhaustive (no `_ =>`): a new read outcome must decide here.
///
/// Only a positive "still attached" waits. A read that could not answer falls
/// back to deleting at once, which is what happened before this wait existed.
/// A wait that began in the future (a clock that moved back) counts as over, so
/// the wait can never outlast its window.
pub fn detach_wait(read: AttachmentRead, wait_started: Option<i64>, now: i64) -> DetachWait {
    match read {
        AttachmentRead::Detached | AttachmentRead::Forbidden | AttachmentRead::Unreadable => {
            DetachWait::DeleteNow
        }
        AttachmentRead::Attached => match wait_started {
            None => DetachWait::Wait,
            Some(started) => {
                let waited_secs = now - started;
                if (0..DETACH_WAIT_WINDOW_SECS).contains(&waited_secs) {
                    DetachWait::Wait
                } else {
                    DetachWait::TimedOut {
                        waited_secs: waited_secs.max(0),
                    }
                }
            }
        },
    }
}

/// How fresh a list of `VolumeAttachment`s must be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentListRead {
    /// A quorum read. For a decision a stale answer would get wrong (which
    /// node to pin a mover to).
    Consistent,
    /// Served from the API server's watch cache. For a poll that a slightly
    /// old answer only delays.
    Cached,
}

/// The `VolumeAttachment`s of the cluster, or that the controller may not list
/// them.
#[derive(Debug)]
pub enum AttachmentList {
    /// Every `VolumeAttachment`.
    Listed(Vec<VolumeAttachment>),
    /// HTTP 403. The kind is cluster-scoped, so the Role of a namespaced
    /// install can never grant it.
    Forbidden,
}

/// List every `VolumeAttachment`. A 403 is an answer ([`AttachmentList::Forbidden`]),
/// not an error; any other failure is returned for the caller to classify.
pub async fn list_volume_attachments(
    client: &kube::Client,
    read: AttachmentListRead,
) -> Result<AttachmentList, kube::Error> {
    let params = match read {
        AttachmentListRead::Consistent => ListParams::default(),
        AttachmentListRead::Cached => ListParams::default().match_any(),
    };
    match Api::<VolumeAttachment>::all(client.clone())
        .list(&params)
        .await
    {
        Ok(list) => Ok(AttachmentList::Listed(list.items)),
        Err(kube::Error::Api(e)) if e.code == 403 => Ok(AttachmentList::Forbidden),
        Err(e) => Err(e),
    }
}

/// Decide whether `pvc` may be deleted now ([`detach_wait`]), reading the
/// `VolumeAttachment`s only for a claim [`detach_target`] names a PV for.
///
/// The first pass that finds the volume attached stamps
/// [`DETACH_WAIT_STARTED_ANNOTATION`] on the claim. If that stamp cannot be
/// written the wait would have no deadline, so the answer is
/// [`DetachWait::DeleteNow`] instead. Never fails: every problem ends in
/// "delete now".
///
/// Call it only when nothing can start a new pod on the claim
/// ([`DetachGate::Enforce`]). `now` is the decision clock (unix seconds).
pub async fn claim_detach_gate(
    client: &kube::Client,
    pvc_api: &Api<PersistentVolumeClaim>,
    pvc: &PersistentVolumeClaim,
    now: i64,
) -> DetachWait {
    let Some(pv_name) = detach_target(pvc) else {
        return DetachWait::DeleteNow;
    };
    let read = read_attachment(client, pv_name).await;
    let started = detach_wait_started(&pvc.metadata);
    let decision = detach_wait(read, started, now);
    match decision {
        DetachWait::DeleteNow => DetachWait::DeleteNow,
        DetachWait::Wait => {
            if started.is_none() && !stamp_detach_wait(pvc_api, pvc, now).await {
                return DetachWait::DeleteNow;
            }
            tracing::debug!(pv = %pv_name, claim = %pvc.name_any(),
                "volume is still attached; waiting for the detach before deleting the claim");
            DetachWait::Wait
        }
        DetachWait::TimedOut { waited_secs } => {
            tracing::warn!(pv = %pv_name, claim = %pvc.name_any(), waited_secs,
                "PV is still attached after the detach wait; deleting its claim anyway. \
                 Fix: if `VolumeFailedDelete` events keep coming, check the CSI driver's attacher.");
            decision
        }
    }
}

/// Read whether a `VolumeAttachment` names the PV `pv_name`, from the API
/// server's watch cache: a slightly old answer only delays the poll by a pass.
async fn read_attachment(client: &kube::Client, pv_name: &str) -> AttachmentRead {
    match list_volume_attachments(client, AttachmentListRead::Cached).await {
        Ok(AttachmentList::Listed(attachments)) => {
            if pv_has_attachment(&attachments, pv_name) {
                AttachmentRead::Attached
            } else {
                AttachmentRead::Detached
            }
        }
        Ok(AttachmentList::Forbidden) => AttachmentRead::Forbidden,
        Err(e) => {
            tracing::debug!(pv = %pv_name, error = %e,
                "cannot list VolumeAttachments; deleting the claim without waiting for the detach");
            AttachmentRead::Unreadable
        }
    }
}

/// Stamp [`DETACH_WAIT_STARTED_ANNOTATION`] on `pvc`. The patch carries the UID
/// of `pvc`, so it can only mark the claim that was read. `false` when the
/// stamp was not written.
async fn stamp_detach_wait(
    pvc_api: &Api<PersistentVolumeClaim>,
    pvc: &PersistentVolumeClaim,
    now: i64,
) -> bool {
    let stamp = chrono::DateTime::from_timestamp(now, 0)
        .unwrap_or_else(chrono::Utc::now)
        .to_rfc3339();
    let patch = serde_json::json!({
        "metadata": {
            "uid": pvc.metadata.uid,
            "annotations": { DETACH_WAIT_STARTED_ANNOTATION: stamp },
        },
    });
    match pvc_api
        .patch(
            &pvc.name_any(),
            &PatchParams::default(),
            &Patch::Merge(&patch),
        )
        .await
    {
        Ok(_) => true,
        Err(e) => {
            tracing::debug!(claim = %pvc.name_any(), error = %e,
                "cannot record the start of the detach wait; deleting the claim without waiting");
            false
        }
    }
}

#[cfg(test)]
mod tests;
