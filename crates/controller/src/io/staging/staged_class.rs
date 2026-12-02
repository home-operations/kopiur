//! The staged PVC's StorageClass: the source's storage shape, the plan/inference
//! for statically-provisioned sources (#686), the per-run pin that keeps an
//! inferred choice stable, and its cluster-side resolution.

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::{PersistentVolume, PersistentVolumeClaim};
use k8s_openapi::api::storage::v1::StorageClass;
use kube::api::{ListParams, Patch, PatchParams};
use kube::core::ObjectMeta;
use kube::{Api, ResourceExt};

use kopiur_api::{CopyMethod, StagingSpec};

use super::{
    ClassDecision, ClassInfo, REASON_NO_STAGED_CLASS, STAGED_CLASS_ANNOTATION,
    STAGED_CLASS_INFERRED_ANNOTATION, ambiguous_staged_class_message,
    clone_needs_source_class_message, decide_class, no_staged_class_for_driver_message,
    staged_class_of,
};
use crate::error::Result;

/// The annotation marking the cluster's default `StorageClass`.
const DEFAULT_STORAGE_CLASS_ANNOTATION: &str = "storageclass.kubernetes.io/is-default-class";
/// The legacy beta spelling of [`DEFAULT_STORAGE_CLASS_ANNOTATION`], still honored by
/// the apiserver's DefaultStorageClass admission plugin.
const DEFAULT_STORAGE_CLASS_ANNOTATION_BETA: &str =
    "storageclass.beta.kubernetes.io/is-default-class";

/// The source PVC's `storageClassName`, with an empty string (the explicit "no class"
/// spelling a static PVC uses) normalized to `None`.
pub(super) fn source_class_name(source_pvc: &PersistentVolumeClaim) -> Option<&str> {
    source_pvc
        .spec
        .as_ref()
        .and_then(|s| s.storage_class_name.as_deref())
        .filter(|c| !c.is_empty())
}

/// What staging knows about the source PVC's storage — see [`source_storage`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceStorage {
    /// The CSI driver backing the source; `None` = not a CSI volume, or unbound.
    pub driver: Option<String>,
    /// Whether the source's own StorageClass exists AND provisions `driver` — i.e.
    /// whether the staged PVC can simply copy the source's class.
    pub class_provisions_driver: bool,
    /// Whether the source PVC is bound to a PV (`spec.volumeName` set).
    pub bound: bool,
}

/// Resolve the source's CSI driver. **Pure** over what the caller read. The bound PV's
/// `spec.csi.driver` is authoritative — it is the driver that actually owns the volume,
/// and the only place a statically-provisioned CSI volume names it (#686), whether its
/// PVC has no class, a class with no `StorageClass` object (e.g. `manual`), or a
/// placeholder class (`kubernetes.io/no-provisioner`). The StorageClass `provisioner`
/// is the fallback for non-CSI PVs (in-tree volumes keep their old behavior).
pub(crate) fn source_storage(
    class_provisioner: Option<&str>,
    bound_pv: Option<&PersistentVolume>,
    bound: bool,
) -> SourceStorage {
    let class_provisioner = class_provisioner.filter(|p| !p.is_empty());
    let driver = bound_pv
        .and_then(|pv| pv.spec.as_ref())
        .and_then(|s| s.csi.as_ref())
        .map(|csi| csi.driver.as_str())
        .filter(|d| !d.is_empty())
        .or(class_provisioner)
        .map(str::to_string);
    SourceStorage {
        class_provisions_driver: class_provisioner.is_some()
            && class_provisioner == driver.as_deref(),
        driver,
        bound,
    }
}

/// How the staged PVC gets its StorageClass — see [`staged_class_plan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StagedClassPlan<'a> {
    /// Build from `spec.staging` as configured: the override when set, else the
    /// source's class (which provisions the driver). Also used when the source has no
    /// CSI driver at all — that is reported separately (`SourceNotCSIProvisioned`).
    AsConfigured,
    /// The source's class can't provision this driver (none, missing, or a
    /// placeholder) — pick a StorageClass of the driver for the staged PVC.
    Infer(&'a str),
    /// As `Infer`, but under `copyMethod: Clone`, where CSI requires the clone to be in
    /// the source's own StorageClass — so no class can work.
    CloneNeedsSourceClass(&'a str),
}

/// Decide how the staged PVC gets its StorageClass. **Pure.**
pub(crate) fn staged_class_plan(
    copy_method: CopyMethod,
    override_set: bool,
    storage: &SourceStorage,
) -> StagedClassPlan<'_> {
    match storage.driver.as_deref() {
        _ if override_set => StagedClassPlan::AsConfigured,
        None => StagedClassPlan::AsConfigured,
        Some(_) if storage.class_provisions_driver => StagedClassPlan::AsConfigured,
        Some(driver) if copy_method == CopyMethod::Clone => {
            StagedClassPlan::CloneNeedsSourceClass(driver)
        }
        Some(driver) => StagedClassPlan::Infer(driver),
    }
}

/// Pick the staged PVC's StorageClass for a source whose own class can't provision its
/// driver ([`StagedClassPlan::Infer`]: no class, a missing class, or a placeholder) and
/// no `spec.staging.storageClassName` override. **Pure** over the listed StorageClasses
/// (as [`ClassInfo`], `driver` = `provisioner`).
///
/// Without this the staged PVC would copy a class nothing provisions and could only
/// bind to a pre-existing PV — sit `Pending` until the bind deadline, or worse, bind
/// to an unrelated spare static PV of that class. Same precedence
/// as [`decide_class`]: the single class of `driver`, else the unique cluster-default one
/// among several, else a [`REASON_NO_STAGED_CLASS`] failure naming the fix.
pub(crate) fn infer_staged_class(
    classes: &[ClassInfo],
    driver: &str,
    ns: &str,
    source_name: &str,
) -> std::result::Result<String, (&'static str, String)> {
    match decide_class(classes, driver, None) {
        ClassDecision::Use(name) => Ok(name),
        ClassDecision::NoneForDriver(driver) => Err((
            REASON_NO_STAGED_CLASS,
            no_staged_class_for_driver_message(ns, source_name, &driver),
        )),
        ClassDecision::Ambiguous { driver, candidates } => Err((
            REASON_NO_STAGED_CLASS,
            ambiguous_staged_class_message(ns, source_name, &driver, &candidates),
        )),
        // `explicit` is `None`, so this arm is unreachable today; still map it rather
        // than `_ =>` so a new `ClassDecision` variant must be handled here.
        ClassDecision::ExplicitNotFound(_) => Err((
            REASON_NO_STAGED_CLASS,
            no_staged_class_for_driver_message(ns, source_name, driver),
        )),
    }
}

/// A staged class this run already committed to: the class an existing staged PVC was
/// written with (immutable from then on), or the one recorded on the Snapshot CR when
/// it was inferred. `inferred` carries whether Kopiur picked it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StagedClassPin {
    pub class: String,
    pub inferred: bool,
}

/// The pin an existing staged PVC holds, if it was written with a class. Empty counts
/// as none.
pub(super) fn staged_pvc_pin(staged: &PersistentVolumeClaim) -> Option<StagedClassPin> {
    staged_class_of(staged)
        .filter(|c| !c.is_empty())
        .map(|class| StagedClassPin {
            class,
            inferred: is_marked_inferred(&staged.metadata),
        })
}

/// The inferred class recorded on the run's Snapshot CR, if any.
pub(super) fn snapshot_cr_pin(meta: &ObjectMeta) -> Option<StagedClassPin> {
    meta.annotations
        .as_ref()
        .and_then(|a| a.get(STAGED_CLASS_ANNOTATION))
        .filter(|c| !c.is_empty())
        .map(|class| StagedClassPin {
            class: class.clone(),
            inferred: true,
        })
}

pub(super) fn is_marked_inferred(meta: &ObjectMeta) -> bool {
    meta.annotations
        .as_ref()
        .and_then(|a| a.get(STAGED_CLASS_INFERRED_ANNOTATION))
        .is_some_and(|v| v == "true")
}

/// What to do about the staged PVC's class this reconcile. **Pure.** A pin always wins
/// over the plan: `resolve_staging` re-runs on every reconcile while the stage waits,
/// and the StorageClass set (or the source's class) may change in between. Re-planning
/// could fail a stage already in flight, or pick a class the apply onto the existing,
/// immutable staged PVC would be rejected for (stranding the run). The staged PVC is
/// the truth once it exists; the Snapshot CR covers the capture wait before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StagedClassChoice<'a> {
    Pinned(StagedClassPin),
    Plan(StagedClassPlan<'a>),
}

pub(crate) fn choose_staged_class<'a>(
    staged_pvc_pin: Option<StagedClassPin>,
    snapshot_cr_pin: Option<StagedClassPin>,
    plan: StagedClassPlan<'a>,
) -> StagedClassChoice<'a> {
    match staged_pvc_pin.or(snapshot_cr_pin) {
        Some(pin) => StagedClassChoice::Pinned(pin),
        None => StagedClassChoice::Plan(plan),
    }
}

/// Mark a built staged PVC as carrying an inferred class (see
/// [`STAGED_CLASS_INFERRED_ANNOTATION`]). Applied on every build of the run so the
/// server-side apply never drops it.
pub(super) fn mark_staged_class_inferred(staged: &mut PersistentVolumeClaim, inferred: bool) {
    if inferred {
        staged
            .metadata
            .annotations
            .get_or_insert_with(BTreeMap::new)
            .insert(
                STAGED_CLASS_INFERRED_ANNOTATION.to_string(),
                "true".to_string(),
            );
    }
}

/// `staging` with `storageClassName` set to `class` — the inferred class then flows
/// through [`build_staged_pvc`](super::build_staged_pvc) exactly like a user override (other fields kept).
pub(super) fn with_staged_class(staging: Option<&StagingSpec>, class: String) -> StagingSpec {
    StagingSpec {
        storage_class_name: Some(class),
        ..staging.cloned().unwrap_or_default()
    }
}

/// Read what [`source_storage`] needs: the source's StorageClass provisioner (when it
/// names a class) and its bound PV (when bound). The PV is read for every bound source
/// because its `spec.csi.driver` is authoritative.
pub(crate) async fn read_source_storage(
    client: &kube::Client,
    source_pvc: &PersistentVolumeClaim,
) -> Result<SourceStorage> {
    let class_provisioner = match source_class_name(source_pvc) {
        Some(class) => {
            let api: Api<StorageClass> = Api::all(client.clone());
            api.get_opt(class).await?.map(|sc| sc.provisioner)
        }
        None => None,
    };
    let pv_name = source_pvc
        .spec
        .as_ref()
        .and_then(|s| s.volume_name.as_deref())
        .filter(|v| !v.is_empty());
    let bound_pv = match pv_name {
        Some(pv_name) => {
            let pv_api: Api<PersistentVolume> = Api::all(client.clone());
            pv_api.get_opt(pv_name).await?
        }
        None => None,
    };
    Ok(source_storage(
        class_provisioner.as_deref(),
        bound_pv.as_ref(),
        pv_name.is_some(),
    ))
}

/// The staged class this run resolved: `staging` = the `spec.staging` to build with
/// (`None` = as configured), `inferred` = Kopiur picked the class.
#[derive(Debug, Clone, Default)]
pub(super) struct ResolvedStagedClass {
    pub(super) staging: Option<StagingSpec>,
    pub(super) inferred: bool,
}

/// Resolve the staged PVC's StorageClass: a pin from earlier in the run wins (see
/// [`choose_staged_class`]), else `plan`. A freshly inferred class is recorded on the
/// Snapshot CR BEFORE anything is captured, so it pins the whole run. Pins are read
/// with direct GETs, never the informer cache — a stale cache would re-infer and could
/// overwrite the pin. `Ok(Err(..))` = fail staging with this reason/message.
#[allow(clippy::too_many_arguments)]
pub(super) async fn resolve_staged_class(
    client: &kube::Client,
    existing_stage: Option<&PersistentVolumeClaim>,
    plan: StagedClassPlan<'_>,
    staging: Option<&StagingSpec>,
    ns: &str,
    source_name: &str,
    snapshot_cr: &str,
) -> Result<std::result::Result<ResolvedStagedClass, (&'static str, String)>> {
    let snap_api: Api<kopiur_api::Snapshot> = Api::namespaced(client.clone(), ns);
    let staged_pin = existing_stage.and_then(staged_pvc_pin);
    let cr_pin = match staged_pin {
        Some(_) => None,
        None => snap_api
            .get_opt(snapshot_cr)
            .await?
            .and_then(|cr| snapshot_cr_pin(&cr.metadata)),
    };
    let driver = match choose_staged_class(staged_pin, cr_pin, plan) {
        StagedClassChoice::Pinned(pin) => {
            return Ok(Ok(ResolvedStagedClass {
                staging: Some(with_staged_class(staging, pin.class)),
                inferred: pin.inferred,
            }));
        }
        StagedClassChoice::Plan(StagedClassPlan::AsConfigured) => {
            return Ok(Ok(ResolvedStagedClass::default()));
        }
        StagedClassChoice::Plan(StagedClassPlan::CloneNeedsSourceClass(driver)) => {
            return Ok(Err((
                REASON_NO_STAGED_CLASS,
                clone_needs_source_class_message(ns, source_name, driver),
            )));
        }
        StagedClassChoice::Plan(StagedClassPlan::Infer(driver)) => driver,
    };
    let classes = list_storage_classes(client).await?;
    let class = match infer_staged_class(&classes, driver, ns, source_name) {
        Ok(class) => class,
        Err(failure) => return Ok(Err(failure)),
    };
    snap_api
        .patch(
            snapshot_cr,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({
                "metadata": { "annotations": { STAGED_CLASS_ANNOTATION: class } }
            })),
        )
        .await?;
    Ok(Ok(ResolvedStagedClass {
        staging: Some(with_staged_class(staging, class)),
        inferred: true,
    }))
}

/// List the cluster's `StorageClass`es as [`ClassInfo`] (`driver` = `provisioner`,
/// `is_default` = the cluster-default annotation, GA or beta spelling).
pub(super) async fn list_storage_classes(client: &kube::Client) -> Result<Vec<ClassInfo>> {
    let api: Api<StorageClass> = Api::all(client.clone());
    Ok(api
        .list(&ListParams::default())
        .await?
        .items
        .into_iter()
        .map(|sc| {
            let is_default = [
                DEFAULT_STORAGE_CLASS_ANNOTATION,
                DEFAULT_STORAGE_CLASS_ANNOTATION_BETA,
            ]
            .iter()
            .any(|a| sc.annotations().get(*a).is_some_and(|v| v == "true"));
            ClassInfo {
                name: sc.name_any(),
                driver: sc.provisioner,
                is_default,
            }
        })
        .collect())
}
