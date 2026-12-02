//! The actionable what/why/fix messages staging failures surface.

use kopiur_api::CopyMethod;

use super::DEFAULT_CLASS_ANNOTATION;

/// Appended to every `StagingOutcome::Failed` message whose fix is "set copyMethod:
/// Direct" — since `copyMethod` now *defaults* to `Snapshot` (as of this release), a user
/// who never touched the field can land here with no idea a default even applies. Spells
/// out both the fact and the fix so the message is actionable without reading the CRD.
const COPY_METHOD_DEFAULTED_NOTE: &str = "copyMethod defaulted to Snapshot as of this \
    release; set spec.copyMethod: Direct on the SnapshotPolicy to read the live PVC instead";

/// Message for [`REASON_STACK_MISSING`](super::REASON_STACK_MISSING): no `VolumeSnapshotClass` API at all — the CSI
/// external-snapshotter stack (snapshot-controller + CRDs) isn't installed. This is the
/// failure most likely to hit a user who never set `copyMethod` and has no CSI snapshot
/// support in their cluster, so it carries the full default-changed explanation.
pub(super) fn stack_missing_message(provisioner: &str) -> String {
    format!(
        "CSI snapshots are not installed (no VolumeSnapshotClass API), so copyMethod: Snapshot \
         cannot run. Fix: install the external-snapshotter and a VolumeSnapshotClass for driver \
         `{provisioner}`. {COPY_METHOD_DEFAULTED_NOTE}."
    )
}

/// Message for a namespaced install (Role-only RBAC), where the cluster-scoped
/// reads/deletes CSI staging needs (StorageClasses, VolumeSnapshotClasses,
/// VolumeSnapshotContents) can never be granted — and `copyMethod` defaults to
/// `Snapshot`, so an untouched policy lands here blindly.
/// The namespaced-install refusal for a GROUP capture.
pub(super) fn namespaced_install_cannot_group_stage_message() -> String {
    "a namespaced install (`installScope: namespaced`) cannot read the cluster-scoped objects \
     a `VolumeGroupSnapshot` capture needs. Fix: set `groupBy: None` with `copyMethod: Direct`, \
     or reinstall with installScope=cluster."
        .to_string()
}

pub(super) fn namespaced_install_cannot_stage_message() -> String {
    format!(
        "a namespaced install (installScope: namespaced) cannot read the cluster-scoped \
         StorageClass/VolumeSnapshotClass objects CSI staging needs. Fix: set copyMethod: \
         Direct, or reinstall with installScope=cluster. {COPY_METHOD_DEFAULTED_NOTE}."
    )
}

/// Message for [`REASON_SOURCE_NOT_CSI`](super::REASON_SOURCE_NOT_CSI) when no CSI driver can be found for the source
/// PVC: no `storageClassName` (or a missing class) AND a bound PV that is not a CSI volume
/// (hostPath, local, NFS, …) — the other common "no CSI available" failure a
/// default-`Snapshot` user can hit blindly.
pub(super) fn source_not_csi_message(ns: &str, source_name: &str) -> String {
    format!(
        "source PVC `{ns}/{source_name}` is not a CSI volume (no StorageClass provisioner, \
         and its bound PV has no spec.csi.driver), so it cannot be snapshotted. Fix: use a \
         CSI volume. {COPY_METHOD_DEFAULTED_NOTE}."
    )
}

/// Message for [`REASON_SOURCE_NOT_CSI`](super::REASON_SOURCE_NOT_CSI) when the source PVC is not bound yet, so its
/// PV (and with it the CSI driver of a statically-provisioned volume) is unknown.
pub(super) fn source_unbound_message(ns: &str, source_name: &str) -> String {
    format!(
        "source PVC `{ns}/{source_name}` is not bound to a PersistentVolume yet, so its CSI \
         driver is unknown. Fix: wait for the PVC to bind; the next scheduled run (or a new \
         Snapshot) retries"
    )
}

/// Message for [`REASON_NO_STAGED_CLASS`](super::REASON_NO_STAGED_CLASS) under `copyMethod: Clone`: CSI volume cloning
/// requires the clone in the source's own StorageClass, and that class can't provision
/// the driver (absent, missing, or a placeholder).
pub(super) fn clone_needs_source_class_message(
    ns: &str,
    source_name: &str,
    driver: &str,
) -> String {
    format!(
        "copyMethod Clone needs the staged PVC in the source's own StorageClass, but source \
         PVC `{ns}/{source_name}` has no StorageClass that provisions its CSI driver \
         `{driver}` (it is statically provisioned). Fix: set spec.copyMethod: Snapshot"
    )
}

/// Message for [`REASON_NO_STAGED_CLASS`](super::REASON_NO_STAGED_CLASS) when no StorageClass uses the driver.
pub(super) fn no_staged_class_for_driver_message(
    ns: &str,
    source_name: &str,
    driver: &str,
) -> String {
    format!(
        "source PVC `{ns}/{source_name}` has no StorageClass that provisions its CSI driver \
         `{driver}`, and no StorageClass uses that driver, so the staged PVC has nothing to \
         provision it. Fix: create a StorageClass with provisioner `{driver}`, or set \
         spec.staging.storageClassName to one"
    )
}

/// Message for [`REASON_NO_STAGED_CLASS`](super::REASON_NO_STAGED_CLASS) when several StorageClasses use the driver.
pub(super) fn ambiguous_staged_class_message(
    ns: &str,
    source_name: &str,
    driver: &str,
    candidates: &[String],
) -> String {
    format!(
        "source PVC `{ns}/{source_name}` has no StorageClass that provisions its CSI driver \
         `{driver}`, and several StorageClasses use that driver ({}) with none the cluster \
         default. Fix: set spec.staging.storageClassName to one of them",
        candidates.join(", ")
    )
}

/// Message for [`REASON_SOURCE_NOT_CSI`](super::REASON_SOURCE_NOT_CSI) when the source PVC itself doesn't exist yet.
/// Not strictly a "no CSI stack" failure, but `copyMethod: Direct` is still a valid
/// workaround while the PVC is created, so it carries the same pointer.
pub(super) fn source_pvc_not_found_message(
    ns: &str,
    source_name: &str,
    copy_method: CopyMethod,
) -> String {
    format!(
        "source PVC `{ns}/{source_name}` was not found; copyMethod {copy_method:?} needs an \
         existing CSI PVC. Fix: create the PVC. {COPY_METHOD_DEFAULTED_NOTE}."
    )
}

/// Message for [`REASON_NO_CLASS`](super::REASON_NO_CLASS) / [`ClassDecision::ExplicitNotFound`](super::ClassDecision::ExplicitNotFound): an explicit
/// `volumeSnapshotClassName` names a class that doesn't exist.
pub(super) fn explicit_class_not_found_message(name: &str, provisioner: &str) -> String {
    format!(
        "volumeSnapshotClassName `{name}` does not exist. Fix: create it (driver \
         `{provisioner}`) or pick an existing class. {COPY_METHOD_DEFAULTED_NOTE}."
    )
}

/// Message for [`REASON_NO_CLASS`](super::REASON_NO_CLASS) / [`ClassDecision::NoneForDriver`](super::ClassDecision::NoneForDriver): the CSI stack is
/// installed but no `VolumeSnapshotClass` matches the source's driver.
pub(super) fn no_class_for_driver_message(driver: &str) -> String {
    format!(
        "no VolumeSnapshotClass has driver `{driver}` (the source PVC's provisioner). Fix: \
         create one (optionally annotated {DEFAULT_CLASS_ANNOTATION}=true), or set \
         volumeSnapshotClassName. {COPY_METHOD_DEFAULTED_NOTE}."
    )
}
