#[test]
fn the_suffix_is_the_one_every_lookup_site_uses() {
    assert_eq!(super::discovery_job_name("nas"), "nas-discovery");
    assert_eq!(super::discovery_job_name("shared"), "shared-discovery");
    assert_eq!(super::legacy_discovery_job_name("nas"), None);
}

#[test]
fn a_long_repository_name_fits_the_pod_group_template_budget() {
    // 50 chars: `<repo>-discovery` was 60 (valid, but `-pgt-0` made 66).
    let repo = "r".repeat(50);
    let current = super::discovery_job_name(&repo);
    assert!(current.len() + "-pgt-0".len() <= 63, "{current}");
    assert_eq!(
        super::legacy_discovery_job_name(&repo),
        Some(format!("{repo}-discovery"))
    );
    // 47 chars is exactly 57: unchanged, no legacy lookup.
    let fits = "r".repeat(47);
    assert_eq!(
        super::discovery_job_name(&fits),
        format!("{fits}-discovery")
    );
    assert_eq!(super::legacy_discovery_job_name(&fits), None);
    // 60 chars: the old name (70) could never have been created.
    assert_eq!(super::legacy_discovery_job_name(&"r".repeat(60)), None);
}

#[test]
fn discovery_job_names_pairs_the_current_and_legacy_names() {
    for len in [3usize, 47, 48, 53, 54, 60] {
        let repo = "r".repeat(len);
        assert_eq!(
            super::discovery_job_names(&repo),
            (
                super::discovery_job_name(&repo),
                super::legacy_discovery_job_name(&repo)
            ),
            "len {len}"
        );
    }
}
