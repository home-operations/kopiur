use super::*;

#[test]
fn central_job_names_differ_across_namespaces_and_fit_a_job_name() {
    let a = central_job_name("billing", "nightly");
    let b = central_job_name("payments", "nightly");
    assert_ne!(
        a, b,
        "same Snapshot name in two namespaces must not collide"
    );
    assert!(a.starts_with("nightly-"), "{a}");
    assert_eq!(a, central_job_name("billing", "nightly"), "must be stable");
    // The namespace/name split is part of the hash input, not just the
    // concatenation: `a-b` + `c` and `a` + `b-c` are different Snapshots.
    assert_ne!(central_job_name("a-b", "c"), central_job_name("a", "b-c"));
    let long = central_job_name("ns", &"x".repeat(200));
    assert!(long.len() <= kopiur_api::consts::JOB_NAME_MAX, "{long}");
    // A truncation that lands on a separator must not leave `--`.
    let dashed = central_job_name("ns", &format!("{}-{}", "y".repeat(39), "z".repeat(20)));
    assert!(!dashed.contains("--"), "{dashed}");
}

#[test]
fn central_cache_pvc_names_are_per_policy_uid_and_repository_and_fit_a_label() {
    let repo = "ClusterRepository/shared";
    let a = central_cache_pvc_name("postgres", "uid-a", repo);
    assert!(a.starts_with("kopiur-cache-postgres-"), "{a}");
    assert_eq!(
        a,
        central_cache_pvc_name("postgres", "uid-a", repo),
        "stable"
    );
    // The same policy name in two namespaces, or a re-created policy.
    assert_ne!(a, central_cache_pvc_name("postgres", "uid-b", repo));
    // Two repositories of one policy never share a kopia cache.
    assert_ne!(
        a,
        central_cache_pvc_name("postgres", "uid-a", "ClusterRepository/offsite")
    );
    for name in [
        "x".repeat(253),
        format!("{}-{}", "y".repeat(33), "z".repeat(40)),
    ] {
        let n = central_cache_pvc_name(&name, "uid-a", repo);
        assert!(n.len() <= 63, "{n}");
        assert!(!n.contains("--"), "{n}");
    }
    // The claim is looked up by name on every run: pin a literal.
    assert_eq!(a, "kopiur-cache-postgres-94c57734fbfe76da");
}

#[test]
fn pinned_site_comes_from_status_job_namespace_only() {
    assert_eq!(
        MoverSite::pinned(None, "billing", "nightly"),
        MoverSite::InNamespace
    );
    // A name without a namespace is not a pin (an in-namespace Job).
    let named = JobStatus {
        name: Some("nightly".into()),
        ..Default::default()
    };
    assert_eq!(
        MoverSite::pinned(Some(&named), "billing", "nightly"),
        MoverSite::InNamespace
    );
    let central = JobStatus {
        name: Some("nightly-abc".into()),
        namespace: Some("kopiur-system".into()),
        ..Default::default()
    };
    let site = MoverSite::pinned(Some(&central), "billing", "nightly");
    assert_eq!(site.namespace("billing"), "kopiur-system");
    assert_eq!(site.job_name("nightly"), "nightly-abc");
    assert_eq!(site.staged_pvc_name("nightly"), "nightly-abc-src");
    // The pin round-trips through what `status_pin` writes.
    let pin: JobStatus = serde_json::from_value(site.status_pin().unwrap()).unwrap();
    assert_eq!(MoverSite::pinned(Some(&pin), "billing", "nightly"), site);
}

#[test]
fn in_namespace_site_keeps_the_historical_names_and_writes_no_pin() {
    let site = MoverSite::InNamespace;
    assert_eq!(site.namespace("billing"), "billing");
    assert_eq!(site.job_name("nightly"), "nightly");
    assert_eq!(site.staged_pvc_name("nightly"), "nightly-src");
    assert_eq!(site.status_pin(), None);
}

#[test]
fn central_is_chosen_only_for_an_unstaged_run_or_a_pinned_one() {
    let pinned = MoverSite::Central(CentralSite {
        namespace: "kopiur-system".into(),
        job_name: "j".into(),
    });
    use ExecutionMode::{Central, InNamespace};
    assert!(wants_central(&MoverSite::InNamespace, Central, false));
    // Already staged beside the source: the repository was switched mid-run.
    assert!(!wants_central(&MoverSite::InNamespace, Central, true));
    assert!(!wants_central(&MoverSite::InNamespace, InNamespace, false));
    // A pinned run stays central even after the repository drops `execution`.
    assert!(wants_central(&pinned, InNamespace, false));
    assert!(wants_central(&pinned, Central, true));
}

#[test]
fn a_source_runs_centrally_only_when_it_can_leave_the_workload_namespace() {
    use CentralSource::{GroupMember, Nfs, Nothing, Pvc, Stream};
    // A PVC crosses as a CSI snapshot or a CSI clone, alone or as a member
    // of a consistency group.
    for (method, source) in [
        (CopyMethod::Snapshot, Pvc),
        (CopyMethod::Clone, Pvc),
        (CopyMethod::Snapshot, GroupMember),
        (CopyMethod::Clone, GroupMember),
    ] {
        assert_eq!(
            central_source_refusal(method, source, "shared"),
            None,
            "{method:?}/{source:?} must run centrally"
        );
    }
    for (method, source, needle) in [
        (CopyMethod::Direct, Pvc, "copyMethod: Direct"),
        (CopyMethod::Direct, GroupMember, "copyMethod: Direct"),
        // A central pod would mount the export outside the reach of the
        // workload namespace's Pod Security rules, under every copy method.
        (CopyMethod::Snapshot, Nfs, "Pod Security"),
        (CopyMethod::Clone, Nfs, "Pod Security"),
        (CopyMethod::Direct, Nfs, "Pod Security"),
        (CopyMethod::Snapshot, Stream, "stream"),
        // The source shape wins over the copy method in the explanation.
        (CopyMethod::Direct, Stream, "stream"),
        (CopyMethod::Snapshot, Nothing, "no PVC and no NFS export"),
    ] {
        let (reason, message) = central_source_refusal(method, source, "shared")
            .unwrap_or_else(|| panic!("{method:?}/{source:?} must be refused"));
        assert_eq!(reason, REASON_CENTRAL_UNSUPPORTED);
        assert!(message.contains(needle), "{message}");
        assert!(message.contains("ClusterRepository `shared`"), "{message}");
        assert!(message.contains("Fix:"), "{message}");
    }
}

#[test]
fn central_site_needs_a_cluster_install_and_a_known_operator_namespace() {
    let site = central_site_for(Some("kopiur-system"), false, "billing", "nightly").unwrap();
    assert_eq!(site.namespace, "kopiur-system");
    assert_eq!(site.job_name, central_job_name("billing", "nightly"));

    let (reason, message) =
        central_site_for(Some("kopiur-system"), true, "billing", "nightly").unwrap_err();
    assert_eq!(reason, REASON_CENTRAL_UNAVAILABLE);
    assert!(message.contains("namespaced install"), "{message}");

    for unset in [None, Some("")] {
        let (reason, message) = central_site_for(unset, false, "billing", "nightly").unwrap_err();
        assert_eq!(reason, REASON_CENTRAL_UNAVAILABLE);
        assert!(message.contains("KOPIUR_NAMESPACE"), "{message}");
    }
}
