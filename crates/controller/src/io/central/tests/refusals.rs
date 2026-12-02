use super::*;

/// A central mover takes Secrets and volumes from the operator namespace by
/// name. A tenant-authored namespaced Repository must never supply those
/// names, also after the run was pinned central against a ClusterRepository.
#[test]
fn a_central_run_refuses_a_namespaced_repository() {
    use kopiur_api::common::RepositoryKind;
    let central = RestoreSite::Central {
        namespace: "kopiur-system".into(),
    };
    assert_eq!(
        central_repository_refusal(
            &central,
            RepositoryKind::ClusterRepository,
            "Restore",
            "restore-pg"
        ),
        None
    );
    let msg = central_repository_refusal(
        &central,
        RepositoryKind::Repository,
        "Restore",
        "restore-pg",
    )
    .expect("a namespaced Repository must be refused centrally");
    assert!(msg.contains("Restore `restore-pg`"), "{msg}");
    assert!(msg.contains("kopiur-system"), "{msg}");
    assert!(msg.contains("ClusterRepository"), "{msg}");
    assert!(msg.contains("Fix:"), "{msg}");
    // In its own namespace a run uses whatever repository it resolves.
    for kind in [
        RepositoryKind::Repository,
        RepositoryKind::ClusterRepository,
    ] {
        assert_eq!(
            central_repository_refusal(&RestoreSite::InNamespace, kind, "Restore", "r"),
            None
        );
    }
}

/// One namespace cannot opt another into privileged pods: a central mover
/// runs in the operator namespace, so both must consent.
#[test]
fn an_elevated_central_mover_needs_consent_from_both_namespaces() {
    assert_eq!(
        privileged_consent_namespaces("billing", "billing"),
        vec!["billing"]
    );
    assert_eq!(
        privileged_consent_namespaces("billing", "kopiur-system"),
        vec!["billing", "kopiur-system"]
    );
}
