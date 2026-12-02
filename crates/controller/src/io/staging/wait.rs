//! The bounded readiness waits: `VolumeSnapshot` `readyToUse` and the staged
//! PVC's bind gate (issue #198 — an error alone is never fatal; only the
//! deadline fails staging).

use k8s_openapi::api::core::v1::PersistentVolumeClaim;
use k8s_openapi::api::storage::v1::StorageClass;
use kube::Api;

use super::{
    CsiSnapshotStatus, REASON_STAGED_PVC_BIND_TIMEOUT, REASON_STAGED_PVC_LOST,
    REASON_STAGING_TIMEOUT, REASON_VS_FAILED, StagingOutcome, csi_snapshot_status, deadline_suffix,
    is_marked_inferred, list_storage_classes, staged_class_of, staging_deadline,
    volume_snapshot_api,
};
use crate::error::Result;

/// One observation of a staged VolumeSnapshot's state, as read from the cluster.
/// Plain data so [`vs_wait_outcome`] — the decision over it — stays pure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VsObservation {
    /// `status.readyToUse` (`false` when absent/unset).
    pub ready: bool,
    /// `status.restoreSize`, normalized to a string quantity.
    pub restore_size: Option<String>,
    /// `status.error.message`, if the last snapshot-controller sync failed. Inherently
    /// transient: set on any failed attempt (including a benign 409-conflict retry)
    /// and cleared on the next successful one, independently of `readyToUse`.
    pub error: Option<String>,
    /// `metadata.creationTimestamp` — the staging deadline anchor. Stable across the
    /// idempotent SSA re-applies each reconcile performs.
    pub created_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Read a VolumeSnapshot's state; `None` when it doesn't exist.
pub(super) async fn read_volume_snapshot(
    client: &kube::Client,
    ns: &str,
    name: &str,
) -> Result<Option<VsObservation>> {
    let api = volume_snapshot_api(client, ns);
    let Some(vs) = api.get_opt(name).await? else {
        return Ok(None);
    };
    let restore_size = vs
        .data
        .get("status")
        .and_then(|s| s.get("restoreSize"))
        .and_then(|r| {
            r.as_str()
                .map(str::to_string)
                .or_else(|| r.as_i64().map(|n| n.to_string()))
        });
    let CsiSnapshotStatus {
        ready,
        error,
        created_at,
    } = csi_snapshot_status(&vs);
    Ok(Some(VsObservation {
        ready,
        restore_size,
        error,
        created_at,
    }))
}

/// What [`vs_wait_outcome`] decided about an observed VolumeSnapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VsWait {
    /// `readyToUse` — provision the staged PVC. Overrides any error/deadline: a ready
    /// snapshot is a usable snapshot.
    Ready { restore_size: Option<String> },
    /// Not ready, deadline not passed — hold `Pending` and requeue.
    Waiting(String),
    /// Not ready when the deadline passed — terminal for this Snapshot CR.
    Failed {
        reason: &'static str,
        message: String,
    },
}

/// Decide the wait outcome for one VolumeSnapshot observation. Pure / clock-injected
/// (issue #198): a `status.error` NEVER fails staging on sight — external-snapshotter
/// sets it transiently during benign retry loops (e.g. a 409 finalizer-add conflict)
/// and clears it once a retry succeeds, so the only failure signal is the deadline
/// (`created_at + timeout`, `timeout == None` ⇒ indefinite). Because a `Failed`
/// Snapshot is terminal (one-shot discipline), the bar here is deliberately high.
pub(crate) fn vs_wait_outcome(
    obs: &VsObservation,
    ns: &str,
    vs_name: &str,
    class: &str,
    timeout: Option<std::time::Duration>,
    now: chrono::DateTime<chrono::Utc>,
) -> VsWait {
    if obs.ready {
        return VsWait::Ready {
            restore_size: obs.restore_size.clone(),
        };
    }
    let deadline = staging_deadline(timeout, obs.created_at);
    let expired = deadline.is_some_and(|d| now >= d);
    if !expired {
        let mut msg = format!("waiting for VolumeSnapshot `{ns}/{vs_name}` to become readyToUse");
        if let Some(err) = &obs.error {
            // Surface the error as diagnostic context, framed as what it is: a
            // possibly-transient condition the snapshot-controller retries itself.
            msg.push_str(&format!("; last error (retried automatically): {err}"));
        }
        msg.push_str(&deadline_suffix(deadline, "if still not ready"));
        return VsWait::Waiting(msg);
    }
    // Rendered the way the CRD field is written (`1h`/`10m`/`90s`), so the
    // terminal message echoes a value the user can paste into spec.staging.timeout.
    let waited = kopiur_api::render_go_duration(timeout.expect("expired implies a timeout"));
    match &obs.error {
        Some(err) => VsWait::Failed {
            reason: REASON_VS_FAILED,
            message: format!(
                "VolumeSnapshot `{ns}/{vs_name}` was not readyToUse within {waited} \
                 (spec.staging.timeout, default 10m); last error: {err}. Fix: check \
                 VolumeSnapshotClass `{class}` and the CSI driver, or raise spec.staging.timeout. \
                 The next scheduled run (or a new Snapshot) retries"
            ),
        },
        None => VsWait::Failed {
            reason: REASON_STAGING_TIMEOUT,
            message: format!(
                "VolumeSnapshot `{ns}/{vs_name}` was not readyToUse within {waited} \
                 (spec.staging.timeout, default 10m) and reported no error. Fix: check the CSI \
                 driver and snapshot-controller, or raise spec.staging.timeout. The next \
                 scheduled run (or a new Snapshot) retries"
            ),
        },
    }
}

/// `StorageClass.volumeBindingMode` as staging cares about it. Unset ⇒ `Immediate`
/// (the Kubernetes API default).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BindingMode {
    /// The PVC binds (and the CSI restore/clone runs) at provision time — the bind
    /// gate must wait for `Bound` before minting the mover Job.
    Immediate,
    /// Binding happens when the first consuming pod schedules — the pre-Job gate
    /// skips the wait (the running-Job watchdog covers a hung bind instead).
    WaitForFirstConsumer,
}

/// Classify a `StorageClass.volumeBindingMode` string; unset ⇒ `Immediate`.
pub(crate) fn effective_binding_mode(volume_binding_mode: Option<&str>) -> BindingMode {
    match volume_binding_mode {
        Some("WaitForFirstConsumer") => BindingMode::WaitForFirstConsumer,
        _ => BindingMode::Immediate,
    }
}

/// One observation of the staged PVC's state, as read from the cluster. Plain data
/// so [`pvc_bind_outcome`] — the decision over it — stays pure (mirrors
/// [`VsObservation`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StagedPvcObservation {
    /// `status.phase` (`Pending`/`Bound`/`Lost`).
    pub phase: Option<String>,
    /// `metadata.creationTimestamp` — the bind-deadline anchor. Stable across the
    /// idempotent SSA re-applies each reconcile performs.
    pub created_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Whether Kopiur inferred the PVC's StorageClass
    /// ([`STAGED_CLASS_INFERRED_ANNOTATION`](super::STAGED_CLASS_INFERRED_ANNOTATION)) — a bind timeout then names the override.
    pub class_inferred: bool,
}

/// Extract a [`StagedPvcObservation`] from a read PVC (pure — shared by the
/// pre-Job bind gate and the running-Job watchdog in the snapshot reconciler).
pub(crate) fn staged_pvc_observation(pvc: &PersistentVolumeClaim) -> StagedPvcObservation {
    StagedPvcObservation {
        phase: pvc.status.as_ref().and_then(|s| s.phase.clone()),
        created_at: pvc
            .metadata
            .creation_timestamp
            .as_ref()
            .and_then(|t| chrono::DateTime::<chrono::Utc>::from_timestamp(t.0.as_second(), 0)),
        class_inferred: is_marked_inferred(&pvc.metadata),
    }
}

/// What [`pvc_bind_outcome`] decided about an observed staged PVC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PvcBindWait {
    /// `Bound` — the stage is usable. Overrides the deadline: an operator restart
    /// after a slow-but-successful bind must not terminally fail a good stage.
    Bound,
    /// Still binding, deadline not passed — hold `Pending` and requeue.
    Waiting(String),
    /// Bind deadline passed (or the PVC is `Lost`) — terminal for this Snapshot CR.
    Failed {
        reason: &'static str,
        message: String,
    },
}

/// Render the class portion of a bind message: the known class name, or a neutral
/// phrase when the staged PVC rides the source's/cluster-default class.
fn bind_class_phrase(class: Option<&str>) -> String {
    match class {
        Some(c) => format!("StorageClass `{c}`"),
        None => "its StorageClass".to_string(),
    }
}

/// Decide the bind-wait outcome for one staged-PVC observation. Pure /
/// clock-injected, mirroring [`vs_wait_outcome`] exactly: `Bound` is checked FIRST
/// (ready wins over deadline), a missing `creationTimestamp` is never expired, the
/// deadline is `created_at + timeout` (`timeout == None` ⇒ indefinite), and the
/// Waiting message embeds the fixed RFC3339 deadline — deterministic per PVC, so
/// `patch_status_if_changed` doesn't churn. `Lost` is terminal immediately: the
/// bound PV vanished and no amount of waiting brings the stage back.
pub(crate) fn pvc_bind_outcome(
    obs: &StagedPvcObservation,
    ns: &str,
    pvc_name: &str,
    class: Option<&str>,
    timeout: Option<std::time::Duration>,
    now: chrono::DateTime<chrono::Utc>,
) -> PvcBindWait {
    match obs.phase.as_deref() {
        Some("Bound") => return PvcBindWait::Bound,
        Some("Lost") => {
            return PvcBindWait::Failed {
                reason: REASON_STAGED_PVC_LOST,
                message: format!(
                    "staged PVC `{ns}/{pvc_name}` is Lost (its PersistentVolume disappeared). \
                     Check the CSI driver. The next scheduled run (or a new Snapshot) retries"
                ),
            };
        }
        _ => {}
    }
    let deadline = staging_deadline(timeout, obs.created_at);
    let expired = deadline.is_some_and(|d| now >= d);
    if !expired {
        let mut msg = format!(
            "waiting for staged PVC `{ns}/{pvc_name}` ({}) to bind",
            bind_class_phrase(class)
        );
        msg.push_str(&deadline_suffix(deadline, "if still unbound"));
        return PvcBindWait::Waiting(msg);
    }
    // Rendered the way the CRD field is written (`1h`/`10m`/`90s`), so the
    // terminal message echoes a value the user can paste into spec.staging.timeout.
    let waited = kopiur_api::render_go_duration(timeout.expect("expired implies a timeout"));
    // An inferred class matched the driver but may still be wrong for this volume
    // (e.g. another storage pool) — only the user can name the right one.
    let inferred_note = if obs.class_inferred {
        " Kopiur picked this StorageClass because the source has none that provisions its \
         driver; if it can't restore this volume (e.g. a different storage pool), set \
         spec.staging.storageClassName to one that can."
    } else {
        ""
    };
    PvcBindWait::Failed {
        reason: REASON_STAGED_PVC_BIND_TIMEOUT,
        message: format!(
            "staged PVC `{ns}/{pvc_name}` did not bind within {waited} (spec.staging.timeout, \
             default 10m); the copy is still provisioning or {} cannot provision it. Fix: check \
             `kubectl describe pvc -n {ns} {pvc_name}`, raise spec.staging.timeout, or on CephFS \
             set spec.staging.storageClassName to a `backingSnapshot: \"true\"` class.\
             {inferred_note} The next scheduled run (or a new Snapshot) retries",
            bind_class_phrase(class)
        ),
    }
}

/// The staged PVC's *effective* StorageClass name: what its spec pins, else the
/// cluster's default-annotated class (what the PV controller will use), else
/// `None` (nothing to look up — the bind gate then skips, preserving pre-gate
/// behavior for classless setups).
async fn effective_staged_class(
    client: &kube::Client,
    staged: &PersistentVolumeClaim,
) -> Result<Option<String>> {
    if let Some(c) = staged_class_of(staged) {
        return Ok(Some(c));
    }
    Ok(list_storage_classes(client)
        .await?
        .into_iter()
        .find(|c| c.is_default)
        .map(|c| c.name))
}

/// Gate `Ready` on the staged PVC actually binding when its StorageClass binds
/// `Immediate` (the CSI restore/clone runs at provision time — a mover Job minted
/// now would sit Unschedulable on the unbound claim until the wedged-pod deadline
/// killed the run *and the VolumeSnapshot under the in-flight restore*).
/// `WaitForFirstConsumer` classes return immediately: their bind happens at pod
/// schedule, and the running-Job watchdog covers a hang there. Returns `None` when
/// the gate passes (mint the Job) or `Some(outcome)` to surface instead. A class
/// that has vanished mid-flight is treated as `Immediate` (the API default), so a
/// never-binding PVC becomes a bounded, actionable failure rather than a wedge.
pub(super) async fn staged_pvc_bind_gate(
    client: &kube::Client,
    pvc_api: &Api<PersistentVolumeClaim>,
    ns: &str,
    staged: &PersistentVolumeClaim,
    pvc_name: &str,
    timeout: Option<std::time::Duration>,
) -> Result<Option<StagingOutcome>> {
    let Some(class) = effective_staged_class(client, staged).await? else {
        return Ok(None);
    };
    let sc_api: Api<StorageClass> = Api::all(client.clone());
    let binding = sc_api
        .get_opt(&class)
        .await?
        .map(|sc| effective_binding_mode(sc.volume_binding_mode.as_deref()))
        .unwrap_or(BindingMode::Immediate);
    match binding {
        BindingMode::WaitForFirstConsumer => Ok(None),
        BindingMode::Immediate => {
            let outcome = match pvc_api.get_opt(pvc_name).await? {
                // SSA create still propagating → requeue.
                None => PvcBindWait::Waiting(format!(
                    "waiting for staged PVC `{ns}/{pvc_name}` ({}) to bind",
                    bind_class_phrase(Some(&class))
                )),
                Some(pvc) => pvc_bind_outcome(
                    &staged_pvc_observation(&pvc),
                    ns,
                    pvc_name,
                    Some(&class),
                    timeout,
                    chrono::Utc::now(),
                ),
            };
            Ok(match outcome {
                PvcBindWait::Bound => None,
                PvcBindWait::Waiting(message) => Some(StagingOutcome::Waiting {
                    reason: crate::consts::STAGED_PVC_BINDING_REASON,
                    message,
                }),
                PvcBindWait::Failed { reason, message } => {
                    Some(StagingOutcome::Failed { reason, message })
                }
            })
        }
    }
}
