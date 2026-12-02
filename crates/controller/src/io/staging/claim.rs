//! The staged-claim tail every staging path shares: build the private staged
//! PVC, apply it at its site (in-namespace, or central with a `ReferenceGrant`
//! and cross-namespace `dataSourceRef`), and gate on the bind.

use k8s_openapi::api::core::v1::{PersistentVolumeClaim, TypedLocalObjectReference};
use kube::Api;

use kopiur_api::StagingSpec;

use super::{
    StagedSource, StagingOutcome, build_staged_pvc, mark_staged_class_inferred,
    staged_pvc_bind_gate,
};
use crate::error::{Error, Result};
use crate::io::apply::apply;
use crate::io::central::{CentralSite, MoverSite};

/// Everything the staged-PVC tail of [`resolve_staging`](super::resolve_staging) shares across the
/// group, `Snapshot` and `Clone` paths: where the claim goes, what it is
/// shaped from, and the deadline budget pinned to status.
pub(super) struct StageContext<'a> {
    pub(super) client: &'a kube::Client,
    pub(super) site: &'a MoverSite,
    /// The workload namespace holding the source PVC and its `VolumeSnapshot`.
    pub(super) ns: &'a str,
    pub(super) snapshot_cr: &'a str,
    /// The `Snapshot` CR, as an owner reference.
    pub(super) owner: &'a k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference,
    pub(super) source_name: &'a str,
    pub(super) source_pvc: &'a PersistentVolumeClaim,
    /// The effective staging spec (with any inferred staged class applied).
    pub(super) staging: Option<&'a StagingSpec>,
    /// Whether the staged class was inferred (#686), marked on the claim.
    pub(super) class_inferred: bool,
    pub(super) stage_ns: &'a str,
    pub(super) stage_api: &'a Api<PersistentVolumeClaim>,
    pub(super) staged_pvc: &'a str,
    pub(super) timeout: Option<std::time::Duration>,
    pub(super) staging_timeout_seconds: i64,
}

/// What a staged PVC is filled from: its `dataSource`, the size the capture
/// reported, and the object a central claim is granted access to.
pub(super) struct StagedFill<'b> {
    pub(super) data_source: TypedLocalObjectReference,
    pub(super) restore_size: Option<&'b str>,
    pub(super) from: crate::io::central::CrossNamespaceSource<'b>,
}

impl StageContext<'_> {
    /// The shared tail of every staging path: build this run's private staged
    /// PVC from `fill`, apply it at its site, gate on the bind, and report it
    /// `Ready` with the capture names and `copy_method` status records.
    pub(super) async fn stage_pvc(
        &self,
        fill: StagedFill<'_>,
        volume_snapshot_name: Option<String>,
        volume_group_snapshot_name: Option<String>,
        copy_method: &'static str,
    ) -> Result<StagingOutcome> {
        let mut staged = build_staged_pvc(
            self.staged_pvc,
            self.stage_ns,
            self.source_pvc,
            fill.data_source,
            fill.restore_size,
            self.staging,
            self.owner.clone(),
        );
        mark_staged_class_inferred(&mut staged, self.class_inferred);
        if let Some(outcome) = apply_stage(
            self.client,
            self.stage_api,
            &StageTarget {
                site: self.site,
                source_ns: self.ns,
                source: fill.from,
                snapshot_cr: self.snapshot_cr,
                owner: self.owner,
            },
            self.staged_pvc,
            &mut staged,
        )
        .await?
        {
            return Ok(outcome);
        }
        // Gate on the bind for Immediate classes: minting the Job while the CSI
        // restore is in flight is exactly the wedge-then-delete-the-VS race.
        if let Some(outcome) = staged_pvc_bind_gate(
            self.client,
            self.stage_api,
            self.stage_ns,
            &staged,
            self.staged_pvc,
            self.timeout,
        )
        .await?
        {
            return Ok(central_bind_hint(self.site, outcome));
        }
        Ok(StagingOutcome::Ready(StagedSource {
            storage_class_name: staged_class_of(&staged),
            pvc_name: self.staged_pvc.to_string(),
            volume_snapshot_name,
            volume_group_snapshot_name,
            copy_method,
            staging_timeout_seconds: self.staging_timeout_seconds,
        }))
    }
}

/// The outcome for a staged-PVC name already taken by another Snapshot's claim
/// (see [`MoverSite::is_foreign`]): a wait while that claim is being deleted (a
/// just-deleted Snapshot of the same name), else a failure, because nothing this
/// run does will free the name.
pub(super) fn foreign_stage_outcome(
    foreign: &PersistentVolumeClaim,
    stage_ns: &str,
    staged_pvc: &str,
) -> StagingOutcome {
    let message =
        crate::io::central::name_conflict_message("PersistentVolumeClaim", stage_ns, staged_pvc);
    match foreign.metadata.deletion_timestamp {
        Some(_) => StagingOutcome::Waiting {
            reason: crate::consts::STAGED_PVC_BINDING_REASON,
            message,
        },
        None => StagingOutcome::Failed {
            reason: crate::io::central::REASON_CENTRAL_NAME_CONFLICT,
            message,
        },
    }
}

/// Where a staged PVC goes and what it is filled from.
struct StageTarget<'a> {
    site: &'a MoverSite,
    /// The workload namespace holding the source PVC and its `VolumeSnapshot`.
    source_ns: &'a str,
    /// What the staged PVC is filled from, in `source_ns`.
    source: crate::io::central::CrossNamespaceSource<'a>,
    snapshot_cr: &'a str,
    /// The `Snapshot` CR, as an owner reference (its UID marks central objects).
    owner: &'a k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference,
}

/// Apply the staged PVC at its site. In the Snapshot's own namespace that is
/// the claim as built. Under central execution it is
/// [`apply_central_stage`]. Returns `Some(outcome)` to surface instead of
/// continuing, `None` when the claim is in place.
async fn apply_stage(
    client: &kube::Client,
    stage_api: &Api<PersistentVolumeClaim>,
    stage: &StageTarget<'_>,
    staged_pvc: &str,
    staged: &mut PersistentVolumeClaim,
) -> Result<Option<StagingOutcome>> {
    match stage.site {
        MoverSite::InNamespace => {
            apply(stage_api, staged_pvc, staged).await?;
            Ok(None)
        }
        MoverSite::Central(central) => {
            apply_central_stage(client, stage_api, stage, central, staged_pvc, staged).await
        }
    }
}

/// Create the central staged PVC: grant the operator namespace access to the
/// source object, apply the claim with its cross-namespace `dataSourceRef`,
/// and prove the API server kept that reference. Returns `Some(outcome)` to
/// surface instead of continuing, `None` when the claim is in place.
async fn apply_central_stage(
    client: &kube::Client,
    stage_api: &Api<PersistentVolumeClaim>,
    stage: &StageTarget<'_>,
    site: &CentralSite,
    staged_pvc: &str,
    staged: &mut PersistentVolumeClaim,
) -> Result<Option<StagingOutcome>> {
    let uid = &stage.owner.uid;
    // The grant goes first: the provisioner refuses the claim until it sees one.
    let grant_name = crate::io::central::reference_grant_name(stage.snapshot_cr);
    let grant = crate::io::central::build_reference_grant(
        &grant_name,
        stage.source_ns,
        &site.namespace,
        stage.source,
        stage.owner.clone(),
    );
    let grant_api = crate::io::central::reference_grant_api(client, stage.source_ns);
    match apply(&grant_api, &grant_name, &grant).await {
        Ok(_) => {}
        // An unserved kind answers 404 to an apply (a served one creates).
        Err(Error::Kube(kube::Error::Api(e))) if e.code == 404 => {
            return Ok(Some(StagingOutcome::Failed {
                reason: crate::io::central::REASON_REFERENCE_GRANT_MISSING,
                message: crate::io::central::reference_grant_missing_message(),
            }));
        }
        Err(e) => return Err(e),
    }

    crate::io::central::centralize_staged_pvc(
        staged,
        stage.source_ns,
        stage.source,
        stage.snapshot_cr,
        uid,
    );
    let stored = apply(stage_api, staged_pvc, staged).await?;
    if !crate::io::central::cross_namespace_ref_survived(&stored, stage.source_ns, stage.source) {
        // The reconciler's failure path reaps the claim (and any empty volume
        // already provisioned for it) before anything can mount it.
        return Ok(Some(StagingOutcome::Failed {
            reason: crate::io::central::REASON_CROSS_NAMESPACE_DISABLED,
            message: crate::io::central::cross_namespace_disabled_message(
                &site.namespace,
                staged_pvc,
            ),
        }));
    }
    Ok(None)
}

/// Add the central-execution bind hint to a bind failure (see
/// [`MoverSite::with_bind_hint`]); every other outcome passes through.
fn central_bind_hint(site: &MoverSite, outcome: StagingOutcome) -> StagingOutcome {
    match outcome {
        StagingOutcome::Failed { reason, message } => StagingOutcome::Failed {
            reason,
            message: site.with_bind_hint(message),
        },
        outcome @ (StagingOutcome::NotApplicable
        | StagingOutcome::Ready(_)
        | StagingOutcome::Waiting { .. }) => outcome,
    }
}

/// The `storageClassName` actually written to a built staged PVC's spec — the single
/// source for what `status.staged.storageClassName` records.
pub(super) fn staged_class_of(staged: &PersistentVolumeClaim) -> Option<String> {
    staged
        .spec
        .as_ref()
        .and_then(|s| s.storage_class_name.clone())
}
