//! Source and repository volume mounts (PVC and inline NFS) and the
//! read-only flag.

use super::*;

#[test]
fn job_mounts_source_and_repo_pvcs_and_secret_env() {
    let ws = sample_work_spec();
    let mut i = inputs(&ws, JobLimits::default());
    i.source_volume = Some(VolumeMountSpec::pvc("data-pvc", "/data", true));
    i.repo_volume = Some(VolumeMountSpec::pvc("repo-pvc", "/repo", false));
    i.creds_secrets = vec![CredsEnvFrom::plain("kopia-creds")];
    i.image_pull_policy = Some("IfNotPresent");

    let job = build_job(&i).unwrap();
    let pod = job.spec.unwrap().template.spec.unwrap();
    let vols = pod.volumes.as_ref().unwrap();

    // Source PVC: read-only at /data.
    let src = vols
        .iter()
        .find(|v| v.name == "source")
        .expect("source vol");
    let src_claim = src.persistent_volume_claim.as_ref().unwrap();
    assert_eq!(src_claim.claim_name, "data-pvc");
    assert_eq!(src_claim.read_only, Some(true));

    // Repo PVC: read-write at /repo.
    let repo = vols.iter().find(|v| v.name == "repo").expect("repo vol");
    let repo_claim = repo.persistent_volume_claim.as_ref().unwrap();
    assert_eq!(repo_claim.claim_name, "repo-pvc");
    assert_eq!(repo_claim.read_only, Some(false));

    let container = &pod.containers[0];
    let mounts = container.volume_mounts.as_ref().unwrap();
    let src_mount = mounts.iter().find(|m| m.name == "source").unwrap();
    assert_eq!(src_mount.mount_path, "/data");
    assert_eq!(src_mount.read_only, Some(true));
    let repo_mount = mounts.iter().find(|m| m.name == "repo").unwrap();
    assert_eq!(repo_mount.mount_path, "/repo");
    assert_eq!(repo_mount.read_only, Some(false));

    // Credentials come from the Secret via envFrom (not the ConfigMap).
    let env_from = container.env_from.as_ref().expect("envFrom present");
    let secret_ref = env_from[0].secret_ref.as_ref().unwrap();
    assert_eq!(secret_ref.name, "kopia-creds");
    assert_eq!(secret_ref.optional, Some(false));

    // Image pull policy applied.
    assert_eq!(container.image_pull_policy.as_deref(), Some("IfNotPresent"));
}

/// #254: one `VolumeMountSpec.read_only` must drive BOTH Kubernetes fields. They are
/// separate knobs — `PersistentVolumeClaimVolumeSource.readOnly` on the volume and
/// `VolumeMount.readOnly` on the container — and the kubelet declines to apply
/// `fsGroup` if either says read-only. Setting one and missing the other yields a
/// mount that looks writable and still silently skips the chgrp.
#[test]
fn a_writable_source_is_writable_on_both_the_volume_and_the_mount() {
    let ws = sample_work_spec();
    let mut i = inputs(&ws, JobLimits::default());
    i.source_volume = Some(VolumeMountSpec::pvc("data-pvc", "/data", false));

    let job = build_job(&i).unwrap();
    let pod = job.spec.unwrap().template.spec.unwrap();
    let src = pod
        .volumes
        .as_ref()
        .unwrap()
        .iter()
        .find(|v| v.name == "source")
        .expect("source vol");
    assert_eq!(
        src.persistent_volume_claim.as_ref().unwrap().read_only,
        Some(false),
        "the PVC volume source must be writable"
    );
    let src_mount = pod.containers[0]
        .volume_mounts
        .as_ref()
        .unwrap()
        .iter()
        .find(|m| m.name == "source")
        .unwrap()
        .clone();
    assert_eq!(
        src_mount.read_only,
        Some(false),
        "the container volumeMount must be writable too — fsGroup needs both"
    );
}

#[test]
fn job_mounts_inline_nfs_source_and_repo_volumes() {
    // An NFS source (read-only) and an NFS repo (read-write) both become inline
    // `nfs` Volume sources — no PVC ref — mounted at their respective paths.
    let ws = sample_work_spec();
    let mut i = inputs(&ws, JobLimits::default());
    i.source_volume = Some(VolumeMountSpec::nfs(
        "expanse.internal",
        "/mnt/eros/Media",
        "/mnt/eros/Media",
        true,
    ));
    i.repo_volume = Some(VolumeMountSpec::nfs(
        "nas.lan",
        "/export/kopia",
        "/repo",
        false,
    ));

    let job = build_job(&i).unwrap();
    let pod = job.spec.unwrap().template.spec.unwrap();
    let vols = pod.volumes.as_ref().unwrap();

    // Source NFS: read-only, no PVC ref.
    let src = vols
        .iter()
        .find(|v| v.name == "source")
        .expect("source vol");
    assert!(src.persistent_volume_claim.is_none());
    let src_nfs = src.nfs.as_ref().expect("source is an nfs volume");
    assert_eq!(src_nfs.server, "expanse.internal");
    assert_eq!(src_nfs.path, "/mnt/eros/Media");
    assert_eq!(src_nfs.read_only, Some(true));

    // Repo NFS: read-write.
    let repo = vols.iter().find(|v| v.name == "repo").expect("repo vol");
    let repo_nfs = repo.nfs.as_ref().expect("repo is an nfs volume");
    assert_eq!(repo_nfs.server, "nas.lan");
    assert_eq!(repo_nfs.path, "/export/kopia");
    assert_eq!(repo_nfs.read_only, Some(false));

    // Mounts land at the requested in-pod paths.
    let mounts = pod.containers[0].volume_mounts.as_ref().unwrap();
    let src_mount = mounts.iter().find(|m| m.name == "source").unwrap();
    assert_eq!(src_mount.mount_path, "/mnt/eros/Media");
    assert_eq!(src_mount.read_only, Some(true));
    let repo_mount = mounts.iter().find(|m| m.name == "repo").unwrap();
    assert_eq!(repo_mount.mount_path, "/repo");
    assert_eq!(repo_mount.read_only, Some(false));
}

#[test]
fn job_without_pvcs_or_secret_has_only_the_cache_volume() {
    let ws = sample_work_spec();
    let job = build_job(&inputs(&ws, JobLimits::default())).unwrap();
    let pod = job.spec.unwrap().template.spec.unwrap();
    let vols = pod.volumes.as_ref().unwrap();
    // Only the always-present writable kopia cache emptyDir — the work
    // spec rides the pod env, not a mounted ConfigMap (#224).
    let names: Vec<&str> = vols.iter().map(|v| v.name.as_str()).collect();
    assert_eq!(names, vec!["kopia-cache"]);
    assert!(pod.containers[0].env_from.is_none());
}
