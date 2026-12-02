//! [`resolve_staging`]: the applicability decision and the staging entry point
//! that drives a capture through to a `Ready` staged PVC.

use k8s_openapi::api::core::v1::PersistentVolumeClaim;
use k8s_openapi::api::storage::v1::StorageClass;
use kube::Api;

use kopiur_api::{CopyMethod, SnapshotPolicy, StagingSpec};

use super::{
    REASON_SOURCE_NOT_CSI, StageContext, StagedFill, StagingOutcome, data_source_for,
    foreign_stage_outcome, namespaced_install_cannot_group_stage_message,
    namespaced_install_cannot_stage_message, read_source_storage, resolve_staged_class,
    source_pvc_not_found_message, stage_from_volume_snapshot, stage_group_member,
    staged_class_plan, staged_class_preflight, volume_snapshot_name,
};
use crate::error::{Error, Result};
use crate::io::central::MoverSite;

/// What a source's shape + `copyMethod` + install scope imply for staging,
/// BEFORE any cluster read.
///
/// Pure so the ORDER is pinned by unit tests. The order was wrong: the
/// namespaced-install refusal used to run *before* the source-shape checks, so
/// an NFS-source policy under the defaulted `copyMethod: Snapshot` failed
/// TERMINALLY on a namespaced install — when it should mount the live export
/// and succeed. Nothing about an NFS source needs a cluster-scoped read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StagingApplicability<'a> {
    /// `Direct`, or a non-PVC source (NFS, or a `pvcSelector` that produced no
    /// concrete PVC): mount the live source, stage nothing.
    NotApplicable,
    /// A PVC source that wants staging, on an install whose Role RBAC cannot
    /// read the cluster-scoped objects staging requires.
    ClusterScopeRequired,
    /// Stage this PVC.
    Proceed {
        /// The concrete source PVC name.
        source_name: &'a str,
    },
}

/// Decide [`StagingApplicability`]. See the enum for why the order matters.
pub(crate) fn staging_applicability(
    copy_method: CopyMethod,
    source_pvc: Option<&str>,
    namespaced_install: bool,
) -> StagingApplicability<'_> {
    // 1. Opted out entirely.
    if copy_method == CopyMethod::Direct {
        return StagingApplicability::NotApplicable;
    }
    // 2. Nothing to stage. Checked BEFORE the install-scope gate: every
    //    cluster-scoped read staging performs (StorageClass, VolumeSnapshotClass,
    //    the PersistentVolume reclaim patch) is on the PVC path only.
    let Some(name) = source_pvc else {
        return StagingApplicability::NotApplicable;
    };
    // 3. Now the gate is meaningful: this source really does need the
    //    cluster-scoped reads a namespaced install's Role cannot make.
    if namespaced_install {
        return StagingApplicability::ClusterScopeRequired;
    }
    StagingApplicability::Proceed { source_name: name }
}

/// Resolve staging for a backup. Performs the cluster IO (preflight, create
/// VolumeSnapshot, wait `readyToUse`, create staged PVC) and returns a [`StagingOutcome`]
/// — **no** status side effects (the reconciler maps the outcome). Idempotent: every
/// create is SSA over a deterministic name.
///
/// `site` is where the staged PVC goes: beside the source, or, under central
/// execution, the operator namespace, restored there through a cross-namespace
/// `dataSourceRef` (see [`crate::io::central`]). The `VolumeSnapshot` is always cut in
/// `ns`, beside the source.
#[allow(clippy::too_many_arguments)]
pub async fn resolve_staging(
    client: &kube::Client,
    scope: &crate::config::WatchScope,
    policy: &SnapshotPolicy,
    pin: Option<&kopiur_api::SnapshotSourceRef>,
    ns: &str,
    snapshot_cr: &str,
    owner: &k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference,
    site: &MoverSite,
) -> Result<StagingOutcome> {
    let copy_method = policy.spec.copy_method;
    refuse_central_foreign_group(site, pin, ns)?;
    // The source THIS run covers. Without the pin a fanned-out child would
    // stage `sources[0]`, which for a `pvcSelector` policy has no PVC at all —
    // so every child would silently skip staging and read its live volume
    // instead of a point-in-time copy (#346).
    let eff = crate::expand::effective_source(policy, pin)
        .map_err(|e| Error::Validation(e.to_string()))?;
    let pinned_pvc = eff.pvc.as_ref().map(|p| p.name.clone());
    let source_name = match applicable_source(site, pin, copy_method, pinned_pvc.as_deref(), scope)?
    {
        Ok(source_name) => source_name,
        Err(outcome) => return Ok(outcome),
    };
    let source_name = &source_name;

    // Read the source PVC (needed for sizing + provisioner + shape).
    let pvc_api: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), ns);
    let Some(source_pvc) = pvc_api.get_opt(source_name).await? else {
        return Ok(StagingOutcome::Failed {
            reason: REASON_SOURCE_NOT_CSI,
            message: source_pvc_not_found_message(ns, source_name, copy_method),
        });
    };

    let staged_pvc = site.staged_pvc_name(snapshot_cr);
    let stage_ns = site.namespace(ns);
    let stage_api: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), stage_ns);
    let vs_name = volume_snapshot_name(snapshot_cr);
    let staging = policy.spec.staging.as_ref();

    // The staging deadline budget — bounds the VolumeSnapshot readyToUse wait and
    // the staged-PVC bind wait (each phase gets a fresh budget anchored at its
    // object's creation), and is pinned to status for the running-Job watchdog.
    let timeout = kopiur_api::resolve_timeout(
        staging.and_then(|s| s.timeout.as_deref()),
        crate::consts::DEFAULT_STAGING_TIMEOUT,
    );
    let staging_timeout_seconds = timeout.map(|d| d.as_secs() as i64).unwrap_or(0);

    // Source CSI driver: required for `Snapshot` class selection, and the reference
    // for the staged-class preflight (both methods).
    let storage = read_source_storage(client, &source_pvc).await?;
    let provisioner = storage.driver.clone();

    if let Some(outcome) =
        preflight_staging_override(client, staging, provisioner.as_deref()).await?
    {
        return Ok(outcome);
    }

    // A statically-provisioned CSI source has no StorageClass that provisions its driver
    // (#686). Pick one for the staged PVC up front — before any VolumeSnapshot exists —
    // or fail now with the fix, instead of a staged PVC that can never bind.
    let plan = staged_class_plan(
        copy_method,
        staging
            .and_then(|s| s.storage_class_name.as_deref())
            .is_some(),
        &storage,
    );
    // The staged PVC's name is derived, and central and in-namespace runs share
    // the operator namespace: a claim of this name may be another Snapshot's.
    // Using it would back up that Snapshot's data; cleanup would delete it.
    let existing_stage = stage_api.get_opt(&staged_pvc).await?;
    if let Some(foreign) = existing_stage
        .as_ref()
        .filter(|pvc| site.is_foreign(&pvc.metadata, &owner.uid))
    {
        return Ok(foreign_stage_outcome(foreign, stage_ns, &staged_pvc));
    }
    let resolved = match resolve_staged_class(
        client,
        existing_stage.as_ref(),
        plan,
        staging,
        ns,
        source_name,
        snapshot_cr,
    )
    .await?
    {
        Ok(resolved) => resolved,
        Err((reason, message)) => return Ok(StagingOutcome::Failed { reason, message }),
    };
    let stage = StageContext {
        client,
        site,
        ns,
        snapshot_cr,
        owner,
        source_name,
        source_pvc: &source_pvc,
        staging: resolved.staging.as_ref().or(staging),
        class_inferred: resolved.inferred,
        stage_ns,
        stage_api: &stage_api,
        staged_pvc: &staged_pvc,
        timeout,
        staging_timeout_seconds,
    };

    // `groupBy: VolumeGroupSnapshot`: the capture is ONE shared object across
    // every member of the expansion, so the create/wait/pick-my-member half is
    // replaced — but the staged-PVC build and bind gate below are reused
    // verbatim, because each member still restores into its own private
    // `<cr>-src` PVC from its own private member snapshot.
    if let Some(group) = pin.and_then(|p| p.group.as_ref())
        && copy_method != CopyMethod::Clone
    {
        let Some(pvc) = eff.pvc.as_ref() else {
            return Ok(StagingOutcome::NotApplicable);
        };
        return stage_group_member(
            &stage,
            policy,
            group,
            eff.index,
            pvc,
            provisioner.as_deref(),
        )
        .await;
    }

    // `Snapshot` needs a VolumeSnapshotClass + a ready VolumeSnapshot; `Clone` stages
    // straight from the source PVC.
    if copy_method != CopyMethod::Clone {
        return stage_from_volume_snapshot(&stage, policy, provisioner, storage.bound, &vs_name)
            .await;
    }

    // Clone: stage straight from the source PVC (CSI volume clone). No VolumeSnapshot.
    // A CSI clone crosses namespaces the same way a snapshot restore does: a
    // cross-namespace `dataSourceRef`, here to the source PVC itself. The bind gate
    // in the shared tail matters most here — a CSI full clone is the SLOWEST staging
    // method there is, so skipping the gate would reproduce the original bug
    // verbatim for `copyMethod: Clone`.
    stage
        .stage_pvc(
            StagedFill {
                data_source: data_source_for(CopyMethod::Clone, source_name, &vs_name),
                restore_size: None,
                from: crate::io::central::CrossNamespaceSource::Pvc(source_name),
            },
            None,
            None,
            "Clone",
        )
        .await
}

/// A central stage is granted access to an object in `ns`, by a
/// ReferenceGrant this Snapshot owns. A group pinned to another namespace
/// would need a grant there, which the Snapshot cannot own.
fn refuse_central_foreign_group(
    site: &MoverSite,
    pin: Option<&kopiur_api::SnapshotSourceRef>,
    ns: &str,
) -> Result<()> {
    if let MoverSite::Central(_) = site
        && pin
            .and_then(|p| p.group.as_ref())
            .is_some_and(|g| g.namespace != ns)
    {
        return Err(Error::Invariant(
            "central execution reached staging with a group in another namespace".into(),
        ));
    }
    Ok(())
}

/// Decide, before touching the cluster, whether staging applies at all and
/// whether this install can do it: `Ok(Ok(source))` stages that PVC,
/// `Ok(Err(outcome))` surfaces `outcome` instead. The decision is the pure,
/// unit-tested [`staging_applicability`], because the ORDER is the load-bearing
/// part and [`resolve_staging`] itself is async and Client-bound (so only the
/// e2e tier reaches it).
fn applicable_source(
    site: &MoverSite,
    pin: Option<&kopiur_api::SnapshotSourceRef>,
    copy_method: CopyMethod,
    pinned_pvc: Option<&str>,
    scope: &crate::config::WatchScope,
) -> Result<std::result::Result<String, StagingOutcome>> {
    match staging_applicability(
        copy_method,
        pinned_pvc,
        matches!(scope, crate::config::WatchScope::Namespaced(_)),
    ) {
        StagingApplicability::NotApplicable => match site {
            MoverSite::InNamespace => Ok(Err(StagingOutcome::NotApplicable)),
            // An unstaged source is mounted live by the mover pod: a PVC
            // under `copyMethod: Direct`, or an NFS export. A central
            // mover does neither, and the reconciler refuses both first.
            MoverSite::Central(_) => Err(Error::Invariant(
                "central execution reached staging with a source that is not staged".into(),
            )),
        },
        StagingApplicability::ClusterScopeRequired => {
            // Group staging is STRICTLY more cluster-scoped than single-volume
            // staging — on top of StorageClasses it needs cluster-scoped
            // VolumeGroupSnapshotClasses, VolumeSnapshotContents and
            // PersistentVolumes (the three-hop member→PVC reconstruction) — so
            // it gets its own message rather than one that only mentions
            // `copyMethod: Direct`.
            let message = if pin.and_then(|p| p.group.as_ref()).is_some() {
                namespaced_install_cannot_group_stage_message()
            } else {
                namespaced_install_cannot_stage_message()
            };
            Ok(Err(StagingOutcome::Failed {
                reason: REASON_SOURCE_NOT_CSI,
                message,
            }))
        }
        StagingApplicability::Proceed { source_name } => Ok(Ok(source_name.to_string())),
    }
}

/// Fail fast on a bad `spec.staging.storageClassName` — missing, or on a
/// different driver than the source — instead of letting the staged PVC sit
/// Pending until the bind deadline with no explanation. `Some(outcome)` is the
/// failure to surface; `None` (no override, or a good one) continues.
async fn preflight_staging_override(
    client: &kube::Client,
    staging: Option<&StagingSpec>,
    provisioner: Option<&str>,
) -> Result<Option<StagingOutcome>> {
    let Some(override_class) = staging.and_then(|s| s.storage_class_name.as_deref()) else {
        return Ok(None);
    };
    let sc_api: Api<StorageClass> = Api::all(client.clone());
    let override_provisioner = sc_api
        .get_opt(override_class)
        .await?
        .map(|sc| sc.provisioner);
    Ok(
        staged_class_preflight(override_class, override_provisioner.as_deref(), provisioner)
            .map(|(reason, message)| StagingOutcome::Failed { reason, message }),
    )
}
