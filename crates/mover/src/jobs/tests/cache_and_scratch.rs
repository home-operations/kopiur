//! The writable kopia cache volume (incl. the sized cache, #760) and the
//! deep-verify scratch volume.

use super::*;

// --- regression: the mover used to inherit no writable kopia cache, so on a
// distroless:nonroot pod ($HOME=/nonexistent) every kopia call failed with
// `mkdir /nonexistent: read-only file system`. The Job must mount a writable
// emptyDir and point kopia's cache/log/config env at it. ---
#[test]
fn job_mounts_writable_kopia_cache_volume_and_env() {
    let ws = sample_work_spec();
    let job = build_job(&inputs(&ws, JobLimits::default())).unwrap();
    let pod = job.spec.unwrap().template.spec.unwrap();

    // emptyDir volume present.
    let vol = pod
        .volumes
        .as_ref()
        .unwrap()
        .iter()
        .find(|v| v.name == "kopia-cache")
        .expect("kopia-cache volume missing");
    assert!(vol.empty_dir.is_some(), "kopia-cache must be an emptyDir");

    // Mounted at the shared default base.
    let container = &pod.containers[0];
    let mount = container
        .volume_mounts
        .as_ref()
        .unwrap()
        .iter()
        .find(|m| m.name == "kopia-cache")
        .expect("kopia-cache mount missing");
    assert_eq!(mount.mount_path, kopiur_kopia::env::DEFAULT_CACHE_DIR);

    // kopia env redirected under that base.
    let env = container.env.as_ref().unwrap();
    let get = |name: &str| {
        env.iter()
            .find(|e| e.name == name)
            .and_then(|e| e.value.clone())
            .unwrap_or_else(|| panic!("env {name} missing"))
    };
    let base = kopiur_kopia::env::DEFAULT_CACHE_DIR;
    assert_eq!(
        get(kopiur_kopia::env::CACHE_DIRECTORY_ENV),
        format!("{base}/cache")
    );
    assert_eq!(get(kopiur_kopia::env::LOG_DIR_ENV), format!("{base}/logs"));
    assert_eq!(
        get(kopiur_kopia::env::CONFIG_PATH_ENV),
        format!("{base}/repository.config")
    );
}

/// #760: kopia writes the backend credentials in plain text into its config
/// file, and the mover stages credential files beside it. A sized cache
/// volume (a persistent PVC outlives every pod, on a StorageClass a tenant
/// may have chosen) must hold the kopia cache and nothing else. So the
/// config, the credentials and the logs stay on a pod-local emptyDir, and
/// the sized volume is a second mount that only the cache directory is on.
#[test]
fn a_sized_cache_volume_holds_the_cache_only() {
    let ws = sample_work_spec();
    for cache_volume in [
        CacheVolume::Pvc {
            claim_name: "kopiur-cache-pg".into(),
        },
        CacheVolume::Ephemeral {
            capacity: "8Gi".into(),
            storage_class: None,
        },
    ] {
        let mut i = inputs(&ws, JobLimits::default());
        i.cache_volume = cache_volume.clone();
        let pod = build_job(&i).unwrap().spec.unwrap().template.spec.unwrap();
        let volumes = pod.volumes.as_ref().unwrap();
        let volume = |name: &str| volumes.iter().find(|v| v.name == name);
        let container = &pod.containers[0];
        let mount_of = |name: &str| {
            container
                .volume_mounts
                .as_ref()
                .unwrap()
                .iter()
                .find(|m| m.name == name)
                .map(|m| m.mount_path.clone())
        };
        let env = |name: &str| {
            container
                .env
                .as_ref()
                .unwrap()
                .iter()
                .find(|e| e.name == name)
                .and_then(|e| e.value.clone())
                .unwrap_or_else(|| panic!("env {name} missing"))
        };
        let base = kopiur_kopia::env::DEFAULT_CACHE_DIR;
        let sized = kopiur_kopia::env::CACHE_VOLUME_DIR;

        // The sized volume keeps its name, on a mount of its own.
        assert!(
            volume("kopia-cache").is_some_and(|v| v.empty_dir.is_none()),
            "{cache_volume:?}"
        );
        assert_eq!(mount_of("kopia-cache").as_deref(), Some(sized));
        // The pod-local emptyDir is at the base path.
        assert!(volume("kopia-state").is_some_and(|v| v.empty_dir.is_some()));
        assert_eq!(mount_of("kopia-state").as_deref(), Some(base));
        // Only the cache directory is on the sized volume.
        assert_eq!(
            env(kopiur_kopia::env::CACHE_DIRECTORY_ENV),
            format!("{sized}/cache")
        );
        for secret_bearing in [
            env(kopiur_kopia::env::CONFIG_PATH_ENV),
            env(kopiur_kopia::env::LOG_DIR_ENV),
        ] {
            assert!(
                secret_bearing.starts_with(&format!("{base}/")),
                "{secret_bearing} must stay on the pod-local emptyDir"
            );
        }
    }
    // The two mounts are siblings: neither path is inside the other.
    assert!(
        !kopiur_kopia::env::CACHE_VOLUME_DIR
            .starts_with(&format!("{}/", kopiur_kopia::env::DEFAULT_CACHE_DIR))
    );
}

/// An emptyDir cache is deleted with the pod, so it keeps the single
/// volume it always had.
#[test]
fn an_emptydir_cache_keeps_its_single_volume() {
    let ws = sample_work_spec();
    let pod = build_job(&inputs(&ws, JobLimits::default()))
        .unwrap()
        .spec
        .unwrap()
        .template
        .spec
        .unwrap();
    assert!(
        !pod.volumes
            .as_ref()
            .unwrap()
            .iter()
            .any(|v| v.name == "kopia-state")
    );
}

// --- regression (#deep-verify scratch): the deep-verify scratch-restore writes
// into DEEP_SCRATCH_PATH, but the controller mounted nothing there, so kopia's
// restore died with `mkdir /scratch: permission denied` (the non-root mover
// cannot create a dir under root-owned `/`). The Job must mount a *writable*
// volume at DEEP_SCRATCH_PATH whenever scratch_volume is set. ---
#[test]
fn job_without_scratch_volume_mounts_no_scratch() {
    // Default inputs (every non-deep-verify run): no scratch volume/mount.
    let ws = sample_work_spec();
    let job = build_job(&inputs(&ws, JobLimits::default())).unwrap();
    let pod = job.spec.unwrap().template.spec.unwrap();
    assert!(
        !pod.volumes
            .as_ref()
            .unwrap()
            .iter()
            .any(|v| v.name == "scratch"),
        "no scratch volume unless scratch_volume is set"
    );
    assert!(
        !pod.containers[0]
            .volume_mounts
            .as_ref()
            .unwrap()
            .iter()
            .any(|m| m.name == "scratch"),
        "no scratch mount unless scratch_volume is set"
    );
}

#[test]
fn job_mounts_writable_scratch_volume_at_deep_scratch_path() {
    let ws = sample_work_spec();
    let mut i = inputs(&ws, JobLimits::default());
    i.scratch_volume = Some(CacheVolume::EmptyDir);
    let job = build_job(&i).unwrap();
    let pod = job.spec.unwrap().template.spec.unwrap();

    // An emptyDir scratch volume is present...
    let vol = pod
        .volumes
        .as_ref()
        .unwrap()
        .iter()
        .find(|v| v.name == "scratch")
        .expect("scratch volume missing");
    assert!(
        vol.empty_dir.is_some(),
        "default scratch must be an emptyDir"
    );

    // ...mounted READ-WRITE at the shared scratch-path constant (keyed on the
    // const, not a literal, so the mount can never drift from the work-spec /
    // mover restore target).
    let mount = pod.containers[0]
        .volume_mounts
        .as_ref()
        .unwrap()
        .iter()
        .find(|m| m.name == "scratch")
        .expect("scratch mount missing");
    assert_eq!(mount.mount_path, DEEP_SCRATCH_PATH);
    assert_eq!(
        mount.read_only,
        Some(false),
        "scratch must be writable — the whole point of the fix"
    );
}

#[test]
fn job_scratch_ephemeral_carries_capacity_and_storage_class() {
    let ws = sample_work_spec();
    let mut i = inputs(&ws, JobLimits::default());
    i.scratch_volume = Some(CacheVolume::Ephemeral {
        capacity: "50Gi".into(),
        storage_class: Some("fast-ssd".into()),
    });
    let job = build_job(&i).unwrap();
    let pod = job.spec.unwrap().template.spec.unwrap();
    let vol = pod
        .volumes
        .as_ref()
        .unwrap()
        .iter()
        .find(|v| v.name == "scratch")
        .expect("scratch volume missing");
    let spec = vol
        .ephemeral
        .as_ref()
        .and_then(|e| e.volume_claim_template.as_ref())
        .map(|t| &t.spec)
        .expect("scratch must be a generic ephemeral volume when sized");
    assert_eq!(
        spec.access_modes.as_deref(),
        Some(["ReadWriteOnce".to_string()].as_slice())
    );
    assert_eq!(spec.storage_class_name.as_deref(), Some("fast-ssd"));
    let request = spec
        .resources
        .as_ref()
        .and_then(|r| r.requests.as_ref())
        .and_then(|r| r.get("storage"))
        .expect("storage request missing");
    assert_eq!(request.0, "50Gi");
}

#[test]
fn cache_volume_source_renders_each_variant() {
    // EmptyDir (default): an emptyDir, no PVC.
    let v = cache_volume_source(&CacheVolume::EmptyDir);
    assert!(v.empty_dir.is_some());
    assert!(v.ephemeral.is_none() && v.persistent_volume_claim.is_none());

    // Ephemeral: a sized generic ephemeral volume (volumeClaimTemplate) honoring
    // capacity + storageClass, ReadWriteOnce.
    let v = cache_volume_source(&CacheVolume::Ephemeral {
        capacity: "20Gi".into(),
        storage_class: Some("fast-ssd".into()),
    });
    let tmpl = v
        .ephemeral
        .expect("ephemeral")
        .volume_claim_template
        .expect("claim template");
    assert_eq!(tmpl.spec.storage_class_name.as_deref(), Some("fast-ssd"));
    assert_eq!(
        tmpl.spec.access_modes.as_deref(),
        Some(&["ReadWriteOnce".to_string()][..])
    );
    let req = tmpl.spec.resources.unwrap().requests.unwrap();
    assert_eq!(req.get("storage").unwrap().0, "20Gi");

    // Persistent: mount the named controller-owned PVC, read-write.
    let v = cache_volume_source(&CacheVolume::Pvc {
        claim_name: "kopiur-cache-pg".into(),
    });
    let pvc = v.persistent_volume_claim.expect("pvc source");
    assert_eq!(pvc.claim_name, "kopiur-cache-pg");
    assert_eq!(pvc.read_only, Some(false));
}

#[test]
fn job_needs_no_work_spec_volume() {
    // The run is exactly ONE Kubernetes object: no sidecar ConfigMap, no
    // work-spec mount — the spec rides the pod env (#224).
    let ws = sample_work_spec();
    let job = build_job(&inputs(&ws, JobLimits::default())).unwrap();
    let pod = job.spec.unwrap().template.spec.unwrap();
    let names: Vec<_> = pod
        .volumes
        .as_ref()
        .unwrap()
        .iter()
        .map(|v| v.name.as_str())
        .collect();
    assert!(!names.contains(&"work-spec"), "volumes: {names:?}");
}
