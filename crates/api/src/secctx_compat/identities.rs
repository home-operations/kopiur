//! Building the identities the verdicts compare: the mover's (from its resolved
//! security contexts) and each workload writer's (from the pods mounting the PVC).

use std::collections::BTreeSet;

use k8s_openapi::api::core::v1::{Pod, PodSecurityContext, SecurityContext};

use super::{
    MoverIdentity, MoverWriteIdentity, WorkloadIdentity, is_managed_by_kopiur, pod_mounts_claim,
};
use crate::common::effective_run_as_user;

/// Build the mover's read identity from its resolved container + pod security contexts.
pub fn mover_identity(sc: &SecurityContext, psc: Option<&PodSecurityContext>) -> MoverIdentity {
    let mut groups = BTreeSet::new();
    if let Some(g) = sc.run_as_group.or_else(|| psc.and_then(|p| p.run_as_group)) {
        groups.insert(g);
    }
    if let Some(p) = psc {
        if let Some(fsg) = p.fs_group {
            groups.insert(fsg);
        }
        if let Some(sup) = p.supplemental_groups.as_ref() {
            groups.extend(sup.iter().copied());
        }
    }
    let uid = effective_run_as_user(Some(sc), psc);
    MoverIdentity {
        uid,
        groups,
        fs_group: psc.and_then(|p| p.fs_group),
        reads_any_file: uid == Some(0) && crate::common::bypasses_read_permission_checks(sc),
    }
}

/// Build the mover's *write* identity (restore) from its resolved contexts.
pub fn mover_write_identity(
    sc: &SecurityContext,
    psc: Option<&PodSecurityContext>,
) -> MoverWriteIdentity {
    MoverWriteIdentity {
        uid: effective_run_as_user(Some(sc), psc),
        fs_group: psc.and_then(|p| p.fs_group),
    }
}

/// Extract a [`WorkloadIdentity`] from a live pod: the union of init + main container
/// effective UIDs (pod fallback) as writers, and the file-group candidates.
pub fn workload_identity(pod: &Pod) -> WorkloadIdentity {
    let spec = pod.spec.as_ref();
    let pod_sc = spec.and_then(|s| s.security_context.as_ref());
    let pod_uid = pod_sc.and_then(|p| p.run_as_user);
    let pod_gid = pod_sc.and_then(|p| p.run_as_group);

    let init = spec
        .and_then(|s| s.init_containers.as_deref())
        .unwrap_or(&[]);
    let main = spec.map(|s| s.containers.as_slice()).unwrap_or(&[]);

    let mut writer_uids = BTreeSet::new();
    let mut has_unpinned_writer = false;
    let mut file_groups = BTreeSet::new();
    if let Some(g) = pod_gid {
        file_groups.insert(g);
    }
    if let Some(fsg) = pod_sc.and_then(|p| p.fs_group) {
        file_groups.insert(fsg);
    }
    if let Some(sup) = pod_sc.and_then(|p| p.supplemental_groups.as_ref()) {
        file_groups.extend(sup.iter().copied());
    }
    for c in init.iter().chain(main.iter()) {
        let csc = c.security_context.as_ref();
        match csc.and_then(|s| s.run_as_user).or(pod_uid) {
            Some(u) => {
                writer_uids.insert(u);
            }
            None => has_unpinned_writer = true,
        }
        if let Some(g) = csc.and_then(|s| s.run_as_group) {
            file_groups.insert(g);
        }
    }
    // No containers at all → the writer set is unknowable.
    if init.is_empty() && main.is_empty() {
        has_unpinned_writer = true;
    }
    // The "primary" container is the first non-init container (the long-running app).
    let primary_uid = main
        .first()
        .and_then(|c| c.security_context.as_ref())
        .and_then(|s| s.run_as_user)
        .or(pod_uid);

    WorkloadIdentity {
        namespace: pod.metadata.namespace.clone().unwrap_or_default(),
        name: pod.metadata.name.clone().unwrap_or_default(),
        writer_uids,
        has_unpinned_writer,
        file_groups,
        primary_uid,
        fs_group: pod_sc.and_then(|p| p.fs_group),
    }
}

/// Pods (in stable input order) that mount `claim_name`.
pub fn pods_mounting_pvc<'a>(pods: &'a [Pod], claim_name: &str) -> Vec<&'a Pod> {
    pods.iter()
        .filter(|p| pod_mounts_claim(p, claim_name))
        .collect()
}

/// The **container** within `pod` that mounts `claim_name`: resolve the pod volume(s) backed
/// by the claim, then find the container whose `volumeMounts` reference one.
///
/// [`pod_mounts_claim`] is pod-level and cannot answer "which container is the app?" — a
/// question that matters because `inheritSecurityContextFrom` copies ONE container's
/// `securityContext`. Falling back to the pod's first container picks whatever the manifest or
/// a sidecar injector listed first, which on an istio-injected pod is `istio-proxy` (uid 1337),
/// not the app. The container actually mounting the data is a far better guess at whose
/// identity wrote it.
///
/// Returns `None` when nothing mounts the claim or when **several** containers do — ambiguous
/// is not a guess worth making, and the caller falls back to the first container as before.
/// Init containers are excluded: they are not the long-running writer.
pub fn container_mounting_claim<'a>(
    pod: &'a Pod,
    claim_name: &str,
) -> Option<&'a k8s_openapi::api::core::v1::Container> {
    let spec = pod.spec.as_ref()?;
    // Pod volume names backed by this claim (usually exactly one).
    let volume_names: BTreeSet<&str> = spec
        .volumes
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter(|v| {
            v.persistent_volume_claim
                .as_ref()
                .is_some_and(|pvc| pvc.claim_name == claim_name)
        })
        .map(|v| v.name.as_str())
        .collect();
    if volume_names.is_empty() {
        return None;
    }
    let mut mounters = spec.containers.iter().filter(|c| {
        c.volume_mounts
            .as_deref()
            .unwrap_or_default()
            .iter()
            .any(|m| volume_names.contains(m.name.as_str()))
    });
    let first = mounters.next()?;
    // More than one container mounts it → ambiguous; let the caller decide.
    if mounters.next().is_some() {
        return None;
    }
    Some(first)
}

/// Build [`WorkloadIdentity`] for every **workload** pod mounting `claim_name` — i.e. those
/// mounting the claim, minus kopiur-managed (mover) pods. The shared core for backup,
/// restore, and webhook compatibility checks (one definition, no per-caller duplication).
pub fn workload_identities(pods: &[Pod], claim_name: &str) -> Vec<WorkloadIdentity> {
    pods_mounting_pvc(pods, claim_name)
        .into_iter()
        .filter(|p| !is_managed_by_kopiur(p))
        .map(workload_identity)
        .collect()
}
