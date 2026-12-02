use super::*;

#[test]
fn build_backup_run_maps_nfs_source_to_inline_nfs_mount() {
    use crate::jobs::MountSource;
    use kopiur_api::backend::NfsVolume;
    use kopiur_api::snapshot_policy::Source;
    let cfg = config_with_source(
        "media",
        Source {
            pvc: None,
            pvc_selector: None,
            nfs: Some(NfsVolume {
                server: "expanse.internal".into(),
                path: "/mnt/eros/Media".into(),
            }),
            source_path_override: None,
            source_path_strategy: None,
            ..Default::default()
        },
    );
    let repo = resolved_s3_repo();
    let (ws, source_volume, repo_volume, _creds) =
        build_backup_run(&dummy_backup(), &cfg, &repo, "media-ns", "media").unwrap();

    // The NFS export becomes an inline-NFS source mount (read-only), mounted at
    // and snapshotted under the export path (no override → defaults to it).
    let src = source_volume.expect("an NFS source mount");
    assert_eq!(
        src.source,
        MountSource::Nfs {
            server: "expanse.internal".into(),
            path: "/mnt/eros/Media".into(),
        }
    );
    assert_eq!(src.mount_path, "/mnt/eros/Media");
    assert!(
        src.read_only,
        "a backup source is mounted read-only unless the recipe opts out"
    );
    // kopia records the export path as the snapshot source path.
    match ws.operation {
        Operation::Snapshot(op) => assert_eq!(op.source_path, "/mnt/eros/Media"),
        other => panic!("expected a Snapshot operation, got {other:?}"),
    }
    // Object-store repo → no repo volume to mount.
    assert!(repo_volume.is_none());
}

#[test]
fn build_backup_run_honors_source_path_override_for_nfs() {
    use kopiur_api::backend::NfsVolume;
    use kopiur_api::snapshot_policy::Source;
    let cfg = config_with_source(
        "media",
        Source {
            pvc: None,
            pvc_selector: None,
            nfs: Some(NfsVolume {
                server: "nas.lan".into(),
                path: "/export/media".into(),
            }),
            source_path_override: Some("/data".into()),
            source_path_strategy: None,
            ..Default::default()
        },
    );
    let repo = resolved_s3_repo();
    let (ws, source_volume, _repo, _creds) =
        build_backup_run(&dummy_backup(), &cfg, &repo, "ns", "media").unwrap();
    // The override drives both the mount path and the recorded source path.
    assert_eq!(source_volume.unwrap().mount_path, "/data");
    match ws.operation {
        Operation::Snapshot(op) => assert_eq!(op.source_path, "/data"),
        other => panic!("expected a Snapshot operation, got {other:?}"),
    }
}

/// A central mover pod holds the shared repository credentials, so a tenant's
/// `sourcePathOverride` must not choose where the volume is mounted in it. It
/// still chooses what kopia RECORDS: that travels in the identity, which a
/// central run leaves untouched.
#[test]
fn a_central_run_mounts_at_a_fixed_path_and_records_the_same_path_as_in_namespace() {
    use kopiur_api::snapshot_policy::{PvcSource, Source};
    let overridden = Source {
        pvc: Some(PvcSource {
            name: "app-data".into(),
        }),
        // Mounted here, the volume would cover the mover's own binaries.
        source_path_override: Some("/usr/local/bin".into()),
        ..Default::default()
    };
    let plain = Source {
        pvc: Some(PvcSource {
            name: "app-data".into(),
        }),
        ..Default::default()
    };
    for (source, recorded) in [(overridden, "/usr/local/bin"), (plain, "/pvc/app-data")] {
        let cfg = config_with_source("media", source);
        let repo = resolved_s3_repo();
        let (in_ns, in_ns_volume, ..) =
            build_backup_run(&dummy_backup(), &cfg, &repo, "ns", "media").unwrap();
        assert_eq!(in_ns_volume.unwrap().mount_path, recorded);
        assert_eq!(in_ns.identity.source_path, recorded);

        let (mut central, mut volume, ..) =
            build_backup_run(&dummy_backup(), &cfg, &repo, "ns", "media").unwrap();
        mount_source_centrally(&mut central, volume.as_mut());
        assert_eq!(volume.unwrap().mount_path, io::CENTRAL_SOURCE_MOUNT_PATH);
        match &central.operation {
            // kopia walks the directory the volume is mounted at...
            Operation::Snapshot(op) => assert_eq!(op.source_path, io::CENTRAL_SOURCE_MOUNT_PATH),
            other => panic!("expected a Snapshot operation, got {other:?}"),
        }
        // ...and records the snapshot under the same identity as in-namespace.
        assert_eq!(central.identity, in_ns.identity);
        assert_eq!(central.identity.source_path, recorded);
    }
}

#[test]
fn build_backup_run_honors_source_read_only_false() {
    // #254: kopia only reads the source, so read-only is the default — but the kubelet
    // skips its recursive fsGroup chgrp on a read-only mount, which makes a mover's
    // fsGroup/fsGroupChangePolicy silently inert. `readOnly: false` re-enables it.
    use crate::jobs::MountSource;
    use kopiur_api::snapshot_policy::{PvcSource, Source};
    let cfg = config_with_source(
        "data",
        Source {
            pvc: Some(PvcSource {
                name: "app-data".into(),
            }),
            read_only: Some(false),
            ..Default::default()
        },
    );
    let repo = resolved_s3_repo();
    let (_ws, source_volume, _repo, _creds) =
        build_backup_run(&dummy_backup(), &cfg, &repo, "ns", "data").unwrap();
    let src = source_volume.expect("a PVC source mount");
    assert_eq!(
        src.source,
        MountSource::Pvc {
            claim_name: "app-data".into()
        }
    );
    assert!(
        !src.read_only,
        "readOnly: false must reach the mount — one VolumeMountSpec.read_only drives BOTH \
         the PVC volume source's readOnly and the container volumeMount's readOnly, and \
         fsGroup needs both"
    );
}

#[test]
fn build_backup_run_defaults_an_unset_source_read_only_to_true() {
    // The CRD advertises `default: true` for sources[].readOnly. That schema default is
    // only honest because this resolver maps absent to exactly the same value — the
    // apiserver does not default a field whose parent object the user omitted.
    use kopiur_api::snapshot_policy::{PvcSource, Source};
    let cfg = config_with_source(
        "data",
        Source {
            pvc: Some(PvcSource {
                name: "app-data".into(),
            }),
            read_only: None,
            ..Default::default()
        },
    );
    let repo = resolved_s3_repo();
    let (_ws, source_volume, _repo, _creds) =
        build_backup_run(&dummy_backup(), &cfg, &repo, "ns", "data").unwrap();
    assert!(source_volume.expect("a PVC source mount").read_only);
}

#[test]
fn build_backup_run_remaps_nfs_pseudo_root_source_off_container_rootfs() {
    // Regression: an NFSv4 pseudo-root export (`path: "/"`) was mounted at
    // the container "/" — the mover pod then failed to start with
    // `error mounting ... to rootfs at "/": mountpoint ... is on the top of
    // rootfs`. The server-side export path stays "/", but the in-container
    // mount path (and kopia source path) must be a safe non-root path.
    use crate::jobs::MountSource;
    use kopiur_api::backend::NfsVolume;
    use kopiur_api::snapshot_policy::Source;
    let cfg = config_with_source(
        "media",
        Source {
            pvc: None,
            pvc_selector: None,
            nfs: Some(NfsVolume {
                server: "10.0.0.5".into(),
                path: "/".into(),
            }),
            source_path_override: None,
            source_path_strategy: None,
            ..Default::default()
        },
    );
    let repo = resolved_s3_repo();
    let (ws, source_volume, _repo, _creds) =
        build_backup_run(&dummy_backup(), &cfg, &repo, "ns", "media").unwrap();
    let src = source_volume.expect("an NFS source mount");
    // The NFS volume still exports the server-side pseudo-root.
    assert_eq!(
        src.source,
        MountSource::Nfs {
            server: "10.0.0.5".into(),
            path: "/".into(),
        }
    );
    // ...but it is NOT mounted at the container rootfs.
    assert_ne!(
        src.mount_path, "/",
        "must not mount over the container rootfs"
    );
    assert_eq!(src.mount_path, crate::consts::NFS_SOURCE_MOUNT_PATH);
    match ws.operation {
        Operation::Snapshot(op) => {
            assert_eq!(op.source_path, crate::consts::NFS_SOURCE_MOUNT_PATH)
        }
        other => panic!("expected a Snapshot operation, got {other:?}"),
    }
}

#[test]
fn build_backup_run_maps_pvc_source_to_pvc_mount() {
    use crate::jobs::MountSource;
    use kopiur_api::snapshot_policy::{PvcSource, Source};
    let cfg = config_with_source(
        "pg",
        Source {
            pvc: Some(PvcSource {
                name: "pg-data".into(),
            }),
            pvc_selector: None,
            nfs: None,
            source_path_override: None,
            source_path_strategy: None,
            ..Default::default()
        },
    );
    let repo = resolved_s3_repo();
    let (_ws, source_volume, _repo, _creds) =
        build_backup_run(&dummy_backup(), &cfg, &repo, "ns", "pg").unwrap();
    let src = source_volume.expect("a PVC source mount");
    assert_eq!(
        src.source,
        MountSource::Pvc {
            claim_name: "pg-data".into()
        }
    );
    assert_eq!(src.mount_path, "/pvc/pg-data");
}

#[test]
fn build_backup_run_renders_ns_dot_cluster_hostname_for_a_namespaced_repo_with_cluster_identity() {
    // M5: a namespaced Repository's `identityDefaults.cluster` now flows through
    // `io::ResolvedRepository` (previously always `None`) with ZERO further glue
    // changes — `resolve_identity_for`/`build_backup_run` were already kind-agnostic.
    use kopiur_api::common::IdentityDefaults;
    use kopiur_api::snapshot_policy::{PvcSource, Source};
    let mut repo = resolved_s3_repo();
    repo.identity_defaults = Some(IdentityDefaults {
        cluster: Some("east".into()),
        hostname_expr: None,
        username_expr: None,
    });
    let cfg = config_with_source(
        "pg",
        Source {
            pvc: Some(PvcSource {
                name: "pg-data".into(),
            }),
            pvc_selector: None,
            nfs: None,
            source_path_override: None,
            source_path_strategy: None,
            ..Default::default()
        },
    );
    let (ws, ..) = build_backup_run(&dummy_backup(), &cfg, &repo, "billing", "pg").unwrap();
    assert_eq!(ws.identity.hostname, "billing.east");
}

#[test]
fn build_backup_run_rejects_a_source_with_neither_pvc_nor_nfs() {
    use kopiur_api::snapshot_policy::Source;
    // A genuinely empty source: admission rejects this, and the controller
    // defends against it rather than building a bogus Job.
    let cfg = config_with_source(
        "x",
        Source {
            pvc: None,
            pvc_selector: None,
            nfs: None,
            source_path_override: None,
            source_path_strategy: None,
            ..Default::default()
        },
    );
    let repo = resolved_s3_repo();
    assert!(build_backup_run(&dummy_backup(), &cfg, &repo, "ns", "x").is_err());
}
