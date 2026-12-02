use super::*;

#[test]
fn a_repository_path_that_overlaps_the_central_source_mount_is_refused() {
    // Same directory, either one inside the other, trailing slashes.
    for overlapping in [
        "/source",
        "/source/",
        "/source/repo",
        "/",
        "//source//repo",
        // Spelled around the comparison: still the same directory.
        "/./source/repo",
        "/source/./repo",
        // Not resolved, so refused.
        "/repo/../source",
        "/data/..",
    ] {
        assert!(
            mount_paths_overlap(overlapping, CENTRAL_SOURCE_MOUNT_PATH),
            "{overlapping}"
        );
        let (reason, message) = central_repo_mount_refusal(Some(overlapping), "shared").unwrap();
        assert_eq!(reason, REASON_CENTRAL_UNSUPPORTED);
        assert!(message.contains("Fix:"), "{message}");
    }
    // A shared name prefix is not a shared directory.
    for apart in [
        "/sources",
        "/repo",
        "/data/source",
        "/source-repo",
        "/./repo",
    ] {
        assert!(
            !mount_paths_overlap(apart, CENTRAL_SOURCE_MOUNT_PATH),
            "{apart}"
        );
        assert_eq!(central_repo_mount_refusal(Some(apart), "shared"), None);
    }
    // An object-store repository mounts nothing.
    assert_eq!(central_repo_mount_refusal(None, "shared"), None);
}

#[test]
fn a_source_is_classified_by_what_it_mounts() {
    use kopiur_api::expand::EffectiveSource;
    let source = |pvc: bool, nfs: bool, stream: bool| EffectiveSource {
        index: 0,
        pvc: pvc.then(|| kopiur_api::PvcTargetRef {
            namespace: "billing".into(),
            name: "data".into(),
        }),
        nfs_path: nfs.then(|| "/exports/data".to_string()),
        stream: stream.then(|| kopiur_api::snapshot_policy::StreamSource {
            file_name: "dump.sql".into(),
            workload_exec: kopiur_api::StreamExec {
                pod_selector: Default::default(),
                container: None,
                command: vec!["pg_dump".into()],
                timeout: None,
            },
        }),
        // An override changes the path kopia records, never the mount path
        // of a central run, so it does not change the class.
        source_path_override: Some("/usr/local/bin".into()),
        read_only: true,
    };
    assert_eq!(
        CentralSource::of(&source(true, false, false), false),
        CentralSource::Pvc
    );
    assert_eq!(
        CentralSource::of(&source(true, false, false), true),
        CentralSource::GroupMember
    );
    assert_eq!(
        CentralSource::of(&source(false, true, false), false),
        CentralSource::Nfs
    );
    assert_eq!(
        CentralSource::of(&source(false, false, true), false),
        CentralSource::Stream
    );
    assert_eq!(
        CentralSource::of(&source(false, false, false), false),
        CentralSource::Nothing
    );
}
